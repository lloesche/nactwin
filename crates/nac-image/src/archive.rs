//! Layouts as tar archives.
//!
//! Tar carries ownership, modes and symlinks portably, whatever the host's own filesystem
//! supports, and tools such as `mkfs.ext4 -d <tarball>` (e2fsprogs ≥ 1.47.1) turn an archive
//! straight into a disk image.

use std::io::{self, Write};
use std::path::Path;

use crate::accounts::Accounts;
use crate::layout::{Layout, LayoutError, Node};

/// Fixed modification time of every entry, for reproducible archives (the firmware build date).
const MTIME: u64 = 1_664_755_200; // 2022-10-03

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error("writing the archive failed")]
    Io(#[from] io::Error),
}

impl Layout {
    /// Writes the tree as a tar archive, resolving names through `accounts`.
    pub fn write_tar<W: Write>(&self, accounts: &Accounts, out: W) -> Result<W, ArchiveError> {
        let mut tar = tar::Builder::new(out);
        tar.mode(tar::HeaderMode::Deterministic);

        for entry in self.resolve(accounts)? {
            let mut header = tar::Header::new_gnu();
            header.set_uid(entry.uid.into());
            header.set_gid(entry.gid.into());
            header.set_mode(entry.mode);
            header.set_mtime(MTIME);

            let mut name = member_name(&entry.path);
            let data: &[u8] = match &entry.node {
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
}

/// `a/b` for entries and `.` for the root; tar member names use `/` whatever the host separator.
fn member_name(path: &Path) -> String {
    let parts: Vec<_> = path.components().map(|c| c.as_os_str().to_string_lossy()).collect();
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Attr;
    use crate::layout::tests::accounts;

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
    fn reports_layout_errors() {
        let ghost = Layout::new().dir("x", Attr::new("ghost", "root", 0o755));
        assert!(matches!(ghost.write_tar(&accounts(), Vec::new()), Err(ArchiveError::Layout(_))));
    }
}
