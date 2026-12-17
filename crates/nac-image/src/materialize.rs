//! Layouts applied onto a live directory tree.
//!
//! Materialising is idempotent: an entry that is already as declared is left alone, so applying
//! a layout at every boot changes nothing (and writes nothing to the emulated NAND) once it is in
//! place. Under [`Policy::Enforce`] declared entries are enforced — content, symlink target,
//! owner and mode; under [`Policy::CreateMissing`] only missing ones are created. Implied parent
//! directories are only created where missing; existing ones keep their owner and mode.
//!
//! The decisions live in [`Layout::materialize`], which works on any [`Tree`]; [`Directory`] is
//! the real tree below a path on a Unix host (the guest).

use std::io;
use std::path::{Path, PathBuf};

use crate::accounts::Accounts;
use crate::layout::{Entry, Layout, LayoutError, Node};

/// What is found at a path of a [`Tree`] (symlinks are not followed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Dir,
    File(Vec<u8>),
    Symlink(PathBuf),
    /// A device node, FIFO or socket.
    Special,
}

/// An existing entry with its ownership and permission bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Existing {
    pub found: Found,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

/// A writable directory tree with Unix ownership. Paths are relative to its root; the empty
/// path is the root itself.
pub trait Tree {
    /// What is at `path`, without following a final symlink; `None` if nothing is.
    fn inspect(&self, path: &Path) -> io::Result<Option<Existing>>;
    /// Removes a file, symlink or special file (never a directory).
    fn remove(&mut self, path: &Path) -> io::Result<()>;
    /// Removes an empty directory; fails with [`io::ErrorKind::DirectoryNotEmpty`] otherwise.
    fn remove_dir(&mut self, path: &Path) -> io::Result<()>;
    /// Creates `node` at `path`, whose parent exists.
    fn create(&mut self, path: &Path, node: &Node) -> io::Result<()>;
    /// Sets the owner of `path` itself (not a symlink's target).
    fn set_owner(&mut self, path: &Path, uid: u32, gid: u32) -> io::Result<()>;
    /// Sets the permission bits of `path` (never called for symlinks).
    fn set_mode(&mut self, path: &Path, mode: u32) -> io::Result<()>;
}

/// What materialising did to one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Unchanged,
    Created,
    /// Same node, new owner or mode.
    Updated,
    /// A different node was in the way and has been replaced.
    Replaced,
}

/// Per-entry outcome of [`Layout::materialize`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub changes: Vec<(PathBuf, Change)>,
}

impl Report {
    pub fn count(&self, change: Change) -> usize {
        self.changes.iter().filter(|(_, c)| *c == change).count()
    }

    /// The entries that were touched.
    pub fn modified(&self) -> impl Iterator<Item = (&Path, Change)> {
        self.changes.iter().filter(|(_, c)| *c != Change::Unchanged).map(|(p, c)| (p.as_path(), *c))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MaterializeError {
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error("{path:?}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{0:?} is a directory where the layout declares something else")]
    DirectoryInTheWay(PathBuf),
}

/// What [`Layout::materialize`] does with entries that exist already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Declared entries are brought in line: content, symlink target, owner and mode. For trees
    /// the emulator owns, such as the emulation overlay.
    Enforce,
    /// Only missing entries are created; whatever exists stays as it is. For trees that are
    /// only seeded, such as a partition's initial contents, which the firmware owns once they
    /// are there: applied at every boot, it completes an interrupted first fill.
    CreateMissing,
}

impl Layout {
    /// Makes `tree` contain this layout under `policy`, resolving names through `accounts`.
    pub fn materialize(
        &self,
        accounts: &Accounts,
        tree: &mut impl Tree,
        policy: Policy,
    ) -> Result<Report, MaterializeError> {
        let mut report = Report::default();
        for entry in self.resolve(accounts)? {
            let change = apply(&entry, tree, policy)?;
            report.changes.push((entry.path, change));
        }
        Ok(report)
    }
}

/// Brings one entry in line.
fn apply(entry: &Entry, tree: &mut impl Tree, policy: Policy) -> Result<Change, MaterializeError> {
    let io = |source| MaterializeError::Io { path: entry.path.clone(), source };

    let Some(existing) = tree.inspect(&entry.path).map_err(io)? else {
        create(entry, tree).map_err(io)?;
        return Ok(Change::Created);
    };
    if !entry.declared || policy == Policy::CreateMissing {
        // An implied parent (a directory, a symlink to one), or a tree that is only seeded:
        // whatever is there stays.
        return Ok(Change::Unchanged);
    }
    if !same_node(&existing.found, &entry.node) {
        if existing.found == Found::Dir {
            return Err(MaterializeError::DirectoryInTheWay(entry.path.clone()));
        }
        tree.remove(&entry.path).map_err(io)?;
        create(entry, tree).map_err(io)?;
        return Ok(Change::Replaced);
    }
    let is_link = matches!(entry.node, Node::Symlink(_));
    let attributes_match = (existing.uid, existing.gid) == (entry.uid, entry.gid)
        && (is_link || existing.mode == entry.mode);
    if attributes_match {
        return Ok(Change::Unchanged);
    }
    set_attributes(entry, tree).map_err(io)?;
    Ok(Change::Updated)
}

fn create(entry: &Entry, tree: &mut impl Tree) -> io::Result<()> {
    tree.create(&entry.path, &entry.node)?;
    set_attributes(entry, tree)
}

/// Owner first: changing it clears setuid/setgid bits, which the mode then restores.
fn set_attributes(entry: &Entry, tree: &mut impl Tree) -> io::Result<()> {
    tree.set_owner(&entry.path, entry.uid, entry.gid)?;
    if !matches!(entry.node, Node::Symlink(_)) {
        tree.set_mode(&entry.path, entry.mode)?;
    }
    Ok(())
}

fn same_node(found: &Found, node: &Node) -> bool {
    match (found, node) {
        (Found::Dir, Node::Dir) => true,
        (Found::File(have), Node::File(want)) => have == want,
        (Found::Symlink(have), Node::Symlink(want)) => have == want,
        _ => false,
    }
}

/// The directory tree below `root` on this (Unix) host.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct Directory {
    root: PathBuf,
}

#[cfg(unix)]
impl Directory {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn full(&self, path: &Path) -> PathBuf {
        self.root.join(path)
    }
}

#[cfg(unix)]
impl Tree for Directory {
    fn inspect(&self, path: &Path) -> io::Result<Option<Existing>> {
        use std::os::unix::fs::MetadataExt;

        let full = self.full(path);
        let meta = match std::fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let kind = meta.file_type();
        let found = if kind.is_dir() {
            Found::Dir
        } else if kind.is_symlink() {
            Found::Symlink(std::fs::read_link(&full)?)
        } else if kind.is_file() {
            Found::File(std::fs::read(&full)?)
        } else {
            Found::Special
        };
        Ok(Some(Existing { found, uid: meta.uid(), gid: meta.gid(), mode: meta.mode() & 0o7777 }))
    }

    fn remove(&mut self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(self.full(path))
    }

    fn remove_dir(&mut self, path: &Path) -> io::Result<()> {
        std::fs::remove_dir(self.full(path))
    }

    fn create(&mut self, path: &Path, node: &Node) -> io::Result<()> {
        let full = self.full(path);
        match node {
            Node::Dir => std::fs::create_dir(full),
            Node::File(data) => std::fs::write(full, data),
            Node::Symlink(target) => std::os::unix::fs::symlink(target, full),
        }
    }

    fn set_owner(&mut self, path: &Path, uid: u32, gid: u32) -> io::Result<()> {
        std::os::unix::fs::lchown(self.full(path), Some(uid), Some(gid))
    }

    fn set_mode(&mut self, path: &Path, mode: u32) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(self.full(path), std::fs::Permissions::from_mode(mode))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::layout::Attr;
    use crate::layout::tests::accounts;

    /// An in-memory tree that records every operation.
    #[derive(Default)]
    pub(crate) struct Fake {
        pub(crate) entries: BTreeMap<PathBuf, Existing>,
        pub(crate) log: Vec<String>,
    }

    impl Fake {
        pub(crate) fn with(mut self, path: &str, found: Found, mode: u32) -> Self {
            self.entries.insert(path.into(), Existing { found, uid: 0, gid: 0, mode });
            self
        }

        pub(crate) fn get(&self, path: &str) -> &Existing {
            &self.entries[Path::new(path)]
        }
    }

    impl Tree for Fake {
        fn inspect(&self, path: &Path) -> io::Result<Option<Existing>> {
            Ok(self.entries.get(path).cloned())
        }

        fn remove(&mut self, path: &Path) -> io::Result<()> {
            self.log.push(format!("remove {}", path.display()));
            self.entries.remove(path);
            Ok(())
        }

        fn remove_dir(&mut self, path: &Path) -> io::Result<()> {
            if self.entries.keys().any(|other| other != path && other.starts_with(path)) {
                return Err(io::ErrorKind::DirectoryNotEmpty.into());
            }
            self.log.push(format!("rmdir {}", path.display()));
            self.entries.remove(path);
            Ok(())
        }

        fn create(&mut self, path: &Path, node: &Node) -> io::Result<()> {
            assert!(self.entries.contains_key(path.parent().unwrap()), "parent of {path:?}");
            self.log.push(format!("create {}", path.display()));
            let found = match node {
                Node::Dir => Found::Dir,
                Node::File(data) => Found::File(data.clone()),
                Node::Symlink(target) => Found::Symlink(target.clone()),
            };
            self.entries.insert(path.into(), Existing { found, uid: 0, gid: 0, mode: 0o644 });
            Ok(())
        }

        fn set_owner(&mut self, path: &Path, uid: u32, gid: u32) -> io::Result<()> {
            self.log.push(format!("chown {}", path.display()));
            let entry = self.entries.get_mut(path).unwrap();
            (entry.uid, entry.gid) = (uid, gid);
            Ok(())
        }

        fn set_mode(&mut self, path: &Path, mode: u32) -> io::Result<()> {
            self.log.push(format!("chmod {}", path.display()));
            self.entries.get_mut(path).unwrap().mode = mode;
            Ok(())
        }
    }

    fn layout() -> Layout {
        Layout::new()
            .dir("var/lib/bluetooth", Attr::new("conbt", "conbt", 0o770))
            .file("etc/marker", "emu\n", Attr::root(0o644))
            .symlink("etc/passwd", "/etc/passwd-open")
    }

    #[test]
    fn creates_missing_entries_with_ownership() {
        let mut tree = Fake::default().with("", Found::Dir, 0o755);
        let report = layout().materialize(&accounts(), &mut tree, Policy::Enforce).unwrap();

        let bluetooth = tree.get("var/lib/bluetooth");
        assert_eq!((bluetooth.uid, bluetooth.gid, bluetooth.mode), (1007, 1007, 0o770));
        assert_eq!(tree.get("etc/marker").found, Found::File(b"emu\n".to_vec()));
        assert_eq!(tree.get("var").mode, 0o755, "implied parents are root 0755");
        assert_eq!(report.count(Change::Created), 6);
        assert!(!tree.log.contains(&"chmod etc/passwd".to_string()), "no chmod on symlinks");
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let mut tree = Fake::default().with("", Found::Dir, 0o755);
        layout().materialize(&accounts(), &mut tree, Policy::Enforce).unwrap();
        tree.log.clear();

        let report = layout().materialize(&accounts(), &mut tree, Policy::Enforce).unwrap();
        assert_eq!(report.modified().count(), 0);
        assert!(tree.log.is_empty(), "{:?}", tree.log);
    }

    #[test]
    fn existing_parents_are_left_alone_and_declared_entries_enforced() {
        let mut tree = Fake::default()
            .with("", Found::Dir, 0o700)
            .with("etc", Found::Dir, 0o700)
            .with("etc/passwd", Found::File(b"root::0:0".to_vec()), 0o644)
            .with("etc/marker", Found::File(b"emu\n".to_vec()), 0o600);
        let report = layout().materialize(&accounts(), &mut tree, Policy::Enforce).unwrap();

        assert_eq!(tree.get("etc").mode, 0o700);
        assert_eq!(tree.get("").mode, 0o700);
        assert_eq!(tree.get("etc/passwd").found, Found::Symlink("/etc/passwd-open".into()));
        assert_eq!(tree.get("etc/marker").mode, 0o644);
        let modified: Vec<_> = report.modified().collect();
        assert!(modified.contains(&(Path::new("etc/passwd"), Change::Replaced)));
        assert!(modified.contains(&(Path::new("etc/marker"), Change::Updated)));
    }

    #[test]
    fn create_missing_completes_a_tree_and_leaves_what_exists() {
        let mut tree = Fake::default()
            .with("", Found::Dir, 0o755)
            .with("etc", Found::Dir, 0o700)
            .with("etc/passwd", Found::File(b"root::0:0".to_vec()), 0o600)
            .with("etc/marker", Found::Dir, 0o755);
        let report = layout().materialize(&accounts(), &mut tree, Policy::CreateMissing).unwrap();

        assert_eq!(tree.get("etc/passwd").found, Found::File(b"root::0:0".to_vec()));
        assert_eq!(tree.get("etc/passwd").mode, 0o600);
        assert_eq!(tree.get("etc/marker").found, Found::Dir);
        assert_eq!(tree.get("var/lib/bluetooth").mode, 0o770);
        let created: Vec<_> = report.modified().collect();
        assert_eq!(
            created,
            [
                (Path::new("var"), Change::Created),
                (Path::new("var/lib"), Change::Created),
                (Path::new("var/lib/bluetooth"), Change::Created),
            ]
        );
    }

    #[test]
    fn never_replaces_a_directory() {
        let mut tree = Fake::default()
            .with("", Found::Dir, 0o755)
            .with("etc", Found::Dir, 0o755)
            .with("etc/marker", Found::Dir, 0o755);
        let err = layout().materialize(&accounts(), &mut tree, Policy::Enforce).unwrap_err();
        assert!(
            matches!(err, MaterializeError::DirectoryInTheWay(p) if p == Path::new("etc/marker"))
        );
    }
}
