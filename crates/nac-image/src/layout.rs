//! Filesystem trees described in code, rendered as tar archives.
//!
//! Tar carries ownership, modes and symlinks portably — the host may well be Windows — and
//! `mkfs.ext4 -d <tarball>` (e2fsprogs ≥ 1.47.1) turns an archive straight into a disk image.
//!
//! ```
//! use nac_image::layout::{Attr, Layout};
//!
//! let var = Layout::new()
//!     .dir("lib/bluetooth", Attr::new("conbt", "conbt", 0o770))
//!     .symlink("run", "/run")
//!     .file("local/readme", "hello\n", Attr::root(0o644));
//! # let _ = var;
//! ```

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use crate::accounts::{Accounts, UnknownAccount};

/// Fixed modification time of every entry, for reproducible images (the firmware build date).
const MTIME: u64 = 1_664_755_200; // 2022-10-03

/// Owner, group and permission bits of an entry, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub user: String,
    pub group: String,
    pub mode: u32,
}

impl Attr {
    pub fn new(user: impl Into<String>, group: impl Into<String>, mode: u32) -> Self {
        Self { user: user.into(), group: group.into(), mode }
    }

    /// Owned by `root:root`.
    pub fn root(mode: u32) -> Self {
        Self::new("root", "root", mode)
    }
}

/// What lives at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Dir,
    File(Vec<u8>),
    Symlink(PathBuf),
}

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error(transparent)]
    Account(#[from] UnknownAccount),
    #[error("{0:?} is not a plain relative path")]
    Path(PathBuf),
    #[error("writing the archive failed")]
    Io(#[from] io::Error),
}

/// A directory tree, rooted at the partition root.
///
/// Paths are relative (`var/lib`). Adding a path twice replaces the earlier entry, and parent
/// directories that aren't declared explicitly are created as `root:root 0755`.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    // Path ordering is per component, so a parent always sorts before its children.
    nodes: BTreeMap<PathBuf, (Node, Attr)>,
}

impl Layout {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn dir(self, path: impl Into<PathBuf>, attr: Attr) -> Self {
        self.with(path, Node::Dir, attr)
    }

    pub fn file(self, path: impl Into<PathBuf>, content: impl Into<Vec<u8>>, attr: Attr) -> Self {
        self.with(path, Node::File(content.into()), attr)
    }

    /// Symlinks are `root:root 0777`, as the kernel ignores their own permission bits.
    pub fn symlink(self, path: impl Into<PathBuf>, target: impl Into<PathBuf>) -> Self {
        self.with(path, Node::Symlink(target.into()), Attr::root(0o777))
    }

    /// Adds every entry of `other` below `prefix`.
    pub fn nest(mut self, prefix: impl AsRef<Path>, other: Layout) -> Self {
        for (path, entry) in other.nodes {
            self.nodes.insert(prefix.as_ref().join(path), entry);
        }
        self
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Path, &Node, &Attr)> {
        self.nodes.iter().map(|(path, (node, attr))| (path.as_path(), node, attr))
    }

    /// Writes the tree as a tar archive, resolving names through `accounts`.
    pub fn write_tar<W: Write>(&self, accounts: &Accounts, out: W) -> Result<W, LayoutError> {
        let mut tar = tar::Builder::new(out);
        tar.mode(tar::HeaderMode::Deterministic);

        for (path, (node, attr)) in &self.with_parents()? {
            let mut header = tar::Header::new_gnu();
            header.set_uid(accounts.uid(&attr.user)?.into());
            header.set_gid(accounts.gid(&attr.group)?.into());
            header.set_mode(attr.mode);
            header.set_mtime(MTIME);

            let mut name = member_name(path);
            let data: &[u8] = match node {
                Node::Dir => {
                    header.set_entry_type(tar::EntryType::Directory);
                    name.push('/');
                    &[]
                }
                Node::File(data) => {
                    header.set_entry_type(tar::EntryType::Regular);
                    data
                }
                Node::Symlink(target) => {
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_link_name(target)?;
                    &[]
                }
            };
            header.set_size(data.len() as u64);
            tar.append_data(&mut header, name, data)?;
        }
        Ok(tar.into_inner()?)
    }

    /// The tree including the root (`""`) and every implied parent directory.
    fn with_parents(&self) -> Result<BTreeMap<PathBuf, (Node, Attr)>, LayoutError> {
        let implied = (Node::Dir, Attr::root(0o755));
        let mut all = BTreeMap::from([(PathBuf::new(), implied.clone())]);
        for (path, entry) in &self.nodes {
            if !is_plain_relative(path) {
                return Err(LayoutError::Path(path.clone()));
            }
            for parent in path.ancestors().skip(1) {
                all.entry(parent.to_path_buf()).or_insert_with(|| implied.clone());
            }
            all.insert(path.clone(), entry.clone());
        }
        Ok(all)
    }

    fn with(mut self, path: impl Into<PathBuf>, node: Node, attr: Attr) -> Self {
        self.nodes.insert(path.into(), (node, attr));
        self
    }
}

fn is_plain_relative(path: &Path) -> bool {
    path.components().next().is_some()
        && path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// `a/b` for entries and `.` for the root; tar member names use `/` whatever the host separator.
fn member_name(path: &Path) -> String {
    let parts: Vec<_> = path.components().map(|c| c.as_os_str().to_string_lossy()).collect();
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts() -> Accounts {
        Accounts::parse(
            "root::0:0::/:/bin/sh\nconbt:x:1007:1007::/:/bin/false\n",
            "root:x:0:\nconbt:x:1007:\n",
        )
    }

    struct Member {
        name: String,
        kind: tar::EntryType,
        uid: u64,
        gid: u64,
        mode: u32,
        link: Option<String>,
        data: Vec<u8>,
    }

    fn members(layout: &Layout) -> Vec<Member> {
        let bytes = layout.write_tar(&accounts(), Vec::new()).unwrap();
        tar::Archive::new(bytes.as_slice())
            .entries()
            .unwrap()
            .map(|entry| {
                let mut entry = entry.unwrap();
                let header = entry.header().clone();
                let mut data = Vec::new();
                io::Read::read_to_end(&mut entry, &mut data).unwrap();
                Member {
                    name: entry.path().unwrap().to_string_lossy().into_owned(),
                    kind: header.entry_type(),
                    uid: header.uid().unwrap(),
                    gid: header.gid().unwrap(),
                    mode: header.mode().unwrap(),
                    link: header.link_name().unwrap().map(|l| l.to_string_lossy().into_owned()),
                    data,
                }
            })
            .collect()
    }

    #[test]
    fn renders_parents_first_with_ownership_and_links() {
        let layout = Layout::new()
            .file("version.txt", "1\n", Attr::root(0o644))
            .symlink("var/run", "/run")
            .dir("var/lib/bluetooth", Attr::new("conbt", "conbt", 0o770));

        let got = members(&layout);
        let names: Vec<&str> = got.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            ["./", "var/", "var/lib/", "var/lib/bluetooth/", "var/run", "version.txt"]
        );

        let bluetooth = &got[3];
        assert_eq!(
            (bluetooth.kind, bluetooth.uid, bluetooth.gid, bluetooth.mode),
            (tar::EntryType::Directory, 1007, 1007, 0o770)
        );
        assert_eq!(got[4].link.as_deref(), Some("/run"));
        assert_eq!(got[5].data, b"1\n");
    }

    #[test]
    fn explicit_parents_and_later_entries_win() {
        let layout = Layout::new()
            .dir("opt/app", Attr::root(0o755))
            .dir("opt", Attr::root(0o700))
            .dir("opt", Attr::root(0o1777));
        let opt = members(&layout).into_iter().find(|m| m.name == "opt/").unwrap();
        assert_eq!(opt.mode, 0o1777);
    }

    #[test]
    fn nests_layouts_under_a_prefix() {
        let var = Layout::new().symlink("run", "/run");
        let names: Vec<String> =
            members(&Layout::new().nest("var", var)).into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["./", "var/", "var/run"]);
    }

    #[test]
    fn rejects_unknown_accounts_and_escaping_paths() {
        let ghost = Layout::new().dir("x", Attr::new("ghost", "root", 0o755));
        assert!(matches!(ghost.write_tar(&accounts(), Vec::new()), Err(LayoutError::Account(_))));
        let escape = Layout::new().dir("../etc", Attr::root(0o755));
        assert!(matches!(escape.write_tar(&accounts(), Vec::new()), Err(LayoutError::Path(_))));
    }
}
