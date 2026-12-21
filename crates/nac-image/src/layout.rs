//! Filesystem trees described in code.
//!
//! A [`Layout`] names owners symbolically; [`Layout::resolve`] turns it into concrete
//! [`Entry`]s with the firmware's numeric ids, which [`crate::materialize`] applies onto a
//! directory.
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
use std::path::{Component, Path, PathBuf};

use crate::accounts::{Accounts, UnknownAccount};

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
}

/// A directory tree, relative to the root it is applied to (a partition, a root filesystem).
///
/// Paths are relative (`var/lib`). Adding a path twice replaces the earlier entry. Parent
/// directories that aren't declared are *implied*: they are created as `root:root 0755` where
/// missing, and left as they are where they exist.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    // Path ordering is per component, so a parent always sorts before its children.
    nodes: BTreeMap<PathBuf, (Node, Attr)>,
}

/// One resolved entry of a layout: numeric ownership, parents before children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Relative path; empty for the root of the tree.
    pub path: PathBuf,
    pub node: Node,
    pub uid: u32,
    pub gid: u32,
    /// Permission bits (including setuid/setgid/sticky). Meaningless for symlinks.
    pub mode: u32,
    /// Whether the layout declares this entry, or it is only a parent of declared entries.
    pub declared: bool,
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

    /// Adds every entry of `other` at its declared path, replacing any earlier entry at the same
    /// path.
    pub fn merge(mut self, other: Layout) -> Self {
        self.nodes.extend(other.nodes);
        self
    }

    /// Adds every entry of `other` below `prefix`.
    pub fn nest(mut self, prefix: impl AsRef<Path>, other: Layout) -> Self {
        for (path, entry) in other.nodes {
            self.nodes.insert(prefix.as_ref().join(path), entry);
        }
        self
    }

    /// The declared entries, in path order.
    pub fn iter(&self) -> impl Iterator<Item = (&Path, &Node, &Attr)> {
        self.nodes.iter().map(|(path, (node, attr))| (path.as_path(), node, attr))
    }

    /// The whole tree with numeric ownership: the root (`""`), every implied parent and every
    /// declared entry, parents first.
    pub fn resolve(&self, accounts: &Accounts) -> Result<Vec<Entry>, LayoutError> {
        let implied = |path: PathBuf| Entry {
            path,
            node: Node::Dir,
            uid: 0,
            gid: 0,
            mode: 0o755,
            declared: false,
        };
        let mut all = BTreeMap::from([(PathBuf::new(), implied(PathBuf::new()))]);
        for (path, (node, attr)) in &self.nodes {
            if !is_plain_relative(path) {
                return Err(LayoutError::Path(path.clone()));
            }
            for parent in path.ancestors().skip(1) {
                all.entry(parent.to_path_buf()).or_insert_with(|| implied(parent.to_path_buf()));
            }
            let entry = Entry {
                path: path.clone(),
                node: node.clone(),
                uid: accounts.uid(&attr.user)?,
                gid: accounts.gid(&attr.group)?,
                mode: attr.mode,
                declared: true,
            };
            all.insert(path.clone(), entry);
        }
        Ok(all.into_values().collect())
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn accounts() -> Accounts {
        Accounts::parse(
            "root::0:0::/:/bin/sh\nconbt:x:1007:1007::/:/bin/false\n",
            "root:x:0:\nconbt:x:1007:\n",
        )
    }

    fn paths(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|e| e.path.to_string_lossy().replace('\\', "/")).collect()
    }

    #[test]
    fn resolves_parents_first_with_numeric_ownership() {
        let layout = Layout::new()
            .file("version.txt", "1\n", Attr::root(0o644))
            .symlink("var/run", "/run")
            .dir("var/lib/bluetooth", Attr::new("conbt", "conbt", 0o770));

        let entries = layout.resolve(&accounts()).unwrap();
        assert_eq!(
            paths(&entries),
            ["", "var", "var/lib", "var/lib/bluetooth", "var/run", "version.txt"]
        );
        let bluetooth = &entries[3];
        assert_eq!((bluetooth.uid, bluetooth.gid, bluetooth.mode), (1007, 1007, 0o770));
        assert!(bluetooth.declared);
        assert!(!entries[1].declared, "var is only implied");
        assert_eq!(entries[4].node, Node::Symlink("/run".into()));
    }

    #[test]
    fn explicit_parents_and_later_entries_win() {
        let layout = Layout::new()
            .dir("opt/app", Attr::root(0o755))
            .dir("opt", Attr::root(0o700))
            .dir("opt", Attr::root(0o1777));
        let entries = layout.resolve(&accounts()).unwrap();
        let opt = entries.iter().find(|e| e.path == Path::new("opt")).unwrap();
        assert_eq!((opt.mode, opt.declared), (0o1777, true));
    }

    #[test]
    fn nests_layouts_under_a_prefix() {
        let var = Layout::new().symlink("run", "/run");
        let entries = Layout::new().nest("var", var).resolve(&accounts()).unwrap();
        assert_eq!(paths(&entries), ["", "var", "var/run"]);
    }

    #[test]
    fn rejects_unknown_accounts_and_escaping_paths() {
        let ghost = Layout::new().dir("x", Attr::new("ghost", "root", 0o755));
        assert!(matches!(ghost.resolve(&accounts()), Err(LayoutError::Account(_))));
        let escape = Layout::new().dir("../etc", Attr::root(0o755));
        assert!(matches!(escape.resolve(&accounts()), Err(LayoutError::Path(_))));
    }
}
