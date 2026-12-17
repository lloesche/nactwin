//! A record of what the emulator installed into a tree, so that what it no longer installs is
//! taken back.
//!
//! At every boot, `nac-init` applies the emulation overlay and the host's payload onto the
//! overlayfs root ([`Policy::Enforce`](crate::materialize::Policy)). Their entries land in the
//! overlay's writable layer and stay there: an entry the emulator stops declaring (a mask the
//! emulation no longer needs, a payload file the host no longer sends) would outlive it for
//! good, until a new root filesystem image clears the layer.
//!
//! A [`Manifest`] lists the entries the layouts declare: each path with what was put there (a
//! directory, a file's content hash, a symlink's target). A [`Record`] keeps the last one in a
//! file beside the writable layer. At the next boot, [`Record::reconcile`] removes from the
//! writable layer each recorded entry the new manifest lacks, where it is still as installed:
//! a file whose content has the recorded hash, a symlink with the recorded target, a directory
//! once it is empty. Anything else stays: an entry changed since belongs to whoever changed it
//! (the firmware, a user), and an entry never recorded was never the emulator's. It works on
//! the writable layer itself, before the overlayfs is mounted: removing through the overlayfs
//! would leave a whiteout that hides the firmware's own file instead of bringing it back.
//!
//! A writable layer from before records were kept has none; its record is then the
//! [legacy](Manifest::legacy) one, what the overlay of that time installed.
//!
//! The manifest is text, one entry per line after a header: `dir`, `file <hash>` or
//! `link <target>`, a tab, and the path relative to the tree's root with `/` separators.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use crate::layout::{Layout, Node};
use crate::materialize::{Found, Tree};
use crate::stamp::Fnv1a;

/// The first line of a manifest's text: the format and its version.
const HEADER: &str = "nac-emu manifest 1";

/// What the emulation overlay installed before records were kept: the overlay of the last
/// version without them (the masks of every part the emulator lacked then, the retired console
/// unit's mask, the emulator's own units, rules and edits of firmware files, the latter by their
/// hash for firmware 21.08.90.52), plus the enabling link of the console unit an even earlier
/// overlay added. Generated once from that version's overlay; it never changes.
const LEGACY: &str = include_str!("manifest/legacy.txt");

/// What the emulator put at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Recorded {
    Dir,
    /// A file, by the FNV-1a hash of its content.
    File(u64),
    Symlink(String),
}

impl Recorded {
    fn of(node: &Node) -> Option<Self> {
        Some(match node {
            Node::Dir => Self::Dir,
            Node::File(content) => Self::File(hash(content)),
            Node::Symlink(target) => Self::Symlink(text_of(target)?),
        })
    }

    /// Whether `found` is still what was recorded.
    fn matches(&self, found: &Found) -> bool {
        match (self, found) {
            (Self::Dir, Found::Dir) => true,
            (Self::File(recorded), Found::File(content)) => *recorded == hash(content),
            (Self::Symlink(recorded), Found::Symlink(target)) => {
                text_of(target).as_deref() == Some(recorded.as_str())
            }
            _ => false,
        }
    }
}

/// The entries some layouts install into a tree; see the [module documentation](self).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    // Path ordering is per component: a directory sorts before its entries.
    entries: BTreeMap<PathBuf, Recorded>,
}

/// A manifest's text that can't be read.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {reason}")]
pub struct Malformed {
    pub line: usize,
    pub reason: &'static str,
}

impl Manifest {
    /// The entries `layouts` declare, applied in this order onto the same tree (a later
    /// layout's entry replaces an earlier one's), and the paths that can't be recorded: a path
    /// or symlink target that isn't UTF-8, or holds a tab or line break. Implied parents aren't
    /// the layouts' own: they may be the firmware's.
    pub fn of<'a>(layouts: impl IntoIterator<Item = &'a Layout>) -> (Self, Vec<PathBuf>) {
        let (mut entries, mut unrecordable) = (BTreeMap::new(), Vec::new());
        for (path, node, _) in layouts.into_iter().flat_map(Layout::iter) {
            match (text_of(path), Recorded::of(node)) {
                (Some(_), Some(recorded)) => {
                    entries.insert(path.to_owned(), recorded);
                }
                _ => unrecordable.push(path.to_owned()),
            }
        }
        (Self { entries }, unrecordable)
    }

    /// The record of a writable layer from before records were kept (see [`LEGACY`]).
    pub fn legacy() -> Self {
        Self::parse(LEGACY).expect("the legacy record is well-formed")
    }

    /// Reads a manifest written by [`Display`](fmt::Display).
    pub fn parse(text: &str) -> Result<Self, Malformed> {
        let mut lines = text.lines().enumerate().map(|(i, line)| (i + 1, line));
        if lines.next().map(|(_, line)| line) != Some(HEADER) {
            return Err(Malformed { line: 1, reason: "not a manifest of this format" });
        }
        let mut entries = BTreeMap::new();
        for (line, text) in lines {
            let malformed = |reason| Malformed { line, reason };
            let (what, path) = text.split_once('\t').ok_or(malformed("no tab before the path"))?;
            let recorded = match what.split_once(' ') {
                None if what == "dir" => Recorded::Dir,
                Some(("file", hash)) => Recorded::File(
                    u64::from_str_radix(hash, 16).map_err(|_| malformed("a bad content hash"))?,
                ),
                Some(("link", target)) => Recorded::Symlink(target.to_owned()),
                _ => return Err(malformed("an unknown kind of entry")),
            };
            let names: Vec<&str> = path.split('/').collect();
            if names.iter().any(|name| matches!(*name, "" | "." | "..")) {
                return Err(malformed("not a plain relative path"));
            }
            entries.insert(PathBuf::from_iter(names), recorded);
        }
        Ok(Self { entries })
    }

    /// Removes from `tree` every entry recorded here that `current` doesn't record, where it is
    /// still as recorded (see the [module documentation](self)). Entries go before their
    /// directory. Returns the paths removed.
    fn retract(&self, current: &Manifest, tree: &mut impl Tree) -> io::Result<Vec<PathBuf>> {
        let mut removed = Vec::new();
        for (path, recorded) in self.entries.iter().rev() {
            if current.entries.contains_key(path) {
                continue;
            }
            let Some(existing) = tree.inspect(path)? else { continue };
            if !recorded.matches(&existing.found) {
                continue;
            }
            match recorded {
                Recorded::Dir => match tree.remove_dir(path) {
                    Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => continue,
                    result => result?,
                },
                Recorded::File(_) | Recorded::Symlink(_) => tree.remove(path)?,
            }
            removed.push(path.clone());
        }
        Ok(removed)
    }

    /// The paths recorded in both manifests, but recorded differently.
    #[cfg(test)]
    pub(crate) fn disagreements<'a>(&'a self, other: &'a Manifest) -> Vec<&'a Path> {
        let differs = |(path, recorded)| other.entries.get(path).is_some_and(|o| o != recorded);
        self.entries.iter().filter(|e| differs(*e)).map(|(path, _)| path.as_path()).collect()
    }
}

/// The text [`Manifest::parse`] reads.
impl fmt::Display for Manifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{HEADER}")?;
        for (path, recorded) in &self.entries {
            let path = text_of(path).expect("recorded paths are checked");
            match recorded {
                Recorded::Dir => writeln!(f, "dir\t{path}")?,
                Recorded::File(hash) => writeln!(f, "file {hash:016x}\t{path}")?,
                Recorded::Symlink(target) => writeln!(f, "link {target}\t{path}")?,
            }
        }
        Ok(())
    }
}

/// Where the record a [`Record`] was loaded with came from.
#[derive(Debug, PartialEq, Eq)]
pub enum Origin {
    /// The record file.
    Recorded,
    /// There is no record file: the writable layer is from before records were kept, or new.
    Legacy,
    /// The record file can't be read as a manifest; taken for the legacy record.
    Unreadable(Malformed),
}

/// The manifest of what was last installed into a writable layer, kept in a file beside it.
#[derive(Debug)]
pub struct Record {
    path: PathBuf,
    installed: Manifest,
    origin: Origin,
}

impl Record {
    /// Reads the record file at `path`. Without one, or with one that can't be read, the record
    /// is the [legacy](Manifest::legacy) one: retracting only removes entries still exactly as
    /// that overlay installed them, which on a new writable layer are none.
    pub fn load(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let (installed, origin) = match fs::read_to_string(&path) {
            Ok(text) => match Manifest::parse(&text) {
                Ok(manifest) => (manifest, Origin::Recorded),
                Err(malformed) => (Manifest::legacy(), Origin::Unreadable(malformed)),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                (Manifest::legacy(), Origin::Legacy)
            }
            Err(err) => return Err(err),
        };
        Ok(Self { path, installed, origin })
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// Takes back from `tree`, the writable layer, what the record holds and `current` doesn't
    /// (see the [module documentation](self)), then records `current`, before it is installed:
    /// an interrupted boot leaves a record of no less than what is installed. The record file
    /// is replaced whole (written beside it, synced, renamed), and only when it changes.
    /// Returns the paths removed.
    pub fn reconcile(self, current: &Manifest, tree: &mut impl Tree) -> io::Result<Vec<PathBuf>> {
        if self.origin == Origin::Recorded && self.installed == *current {
            return Ok(Vec::new());
        }
        let removed = self.installed.retract(current, tree)?;
        let mut partial = self.path.clone().into_os_string();
        partial.push(".partial");
        let mut file = File::create(&partial)?;
        file.write_all(current.to_string().as_bytes())?;
        file.sync_all()?;
        fs::rename(&partial, &self.path)?;
        Ok(removed)
    }
}

fn hash(content: &[u8]) -> u64 {
    let mut hash = Fnv1a::default();
    hash.update(content);
    hash.0
}

/// A path as the manifest writes it: UTF-8, `/` between components, no tabs or line breaks.
fn text_of(path: &Path) -> Option<String> {
    let mut names = Vec::new();
    for component in path.components() {
        names.push(match component {
            Component::RootDir => "",
            Component::CurDir => ".",
            Component::ParentDir => "..",
            Component::Normal(name) => name.to_str()?,
            Component::Prefix(_) => return None,
        });
    }
    let text = names.join("/");
    (!text.contains(['\t', '\n', '\r'])).then_some(text)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::layout::Attr;
    use crate::materialize::tests::Fake;

    const UNIT: &str = "etc/systemd/system/keyprovider.service";

    fn before() -> Layout {
        Layout::new()
            .symlink(UNIT, "/dev/null")
            .symlink("etc/systemd/system/usbmgr.service", "/dev/null")
            .file("etc/nac-emu/marker", "emu\n", Attr::root(0o644))
            .dir("usr/lib/nac-emu", Attr::root(0o755))
    }

    /// `before` with the USB manager's mask and the folder gone.
    fn after() -> Layout {
        Layout::new().symlink(UNIT, "/dev/null").file(
            "etc/nac-emu/marker",
            "emu\n",
            Attr::root(0o644),
        )
    }

    /// The writable layer after `before` was installed.
    fn upper() -> Fake {
        Fake::default()
            .with("", Found::Dir, 0o755)
            .with("etc", Found::Dir, 0o755)
            .with("etc/systemd", Found::Dir, 0o755)
            .with("etc/systemd/system", Found::Dir, 0o755)
            .with(UNIT, Found::Symlink("/dev/null".into()), 0o777)
            .with("etc/systemd/system/usbmgr.service", Found::Symlink("/dev/null".into()), 0o777)
            .with("etc/nac-emu", Found::Dir, 0o755)
            .with("etc/nac-emu/marker", Found::File(b"emu\n".to_vec()), 0o644)
            .with("usr", Found::Dir, 0o755)
            .with("usr/lib", Found::Dir, 0o755)
            .with("usr/lib/nac-emu", Found::Dir, 0o755)
    }

    fn manifest(layout: &Layout) -> Manifest {
        let (manifest, unrecordable) = Manifest::of([layout]);
        assert!(unrecordable.is_empty());
        manifest
    }

    /// A folder of its own for a test's record file.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static CALLS: AtomicUsize = AtomicUsize::new(0);
            let call = CALLS.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("nac-image-record-{}-{call}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn record(&self) -> PathBuf {
            self.0.join("installed.manifest")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn records_what_the_layouts_declare_and_reads_it_back() {
        let text = manifest(&before()).to_string();
        assert_eq!(
            text,
            format!(
                "{HEADER}\n\
                 file {:016x}\tetc/nac-emu/marker\n\
                 link /dev/null\t{UNIT}\n\
                 link /dev/null\tetc/systemd/system/usbmgr.service\n\
                 dir\tusr/lib/nac-emu\n",
                hash(b"emu\n")
            )
        );
        assert_eq!(Manifest::parse(&text).unwrap(), manifest(&before()));
    }

    #[test]
    fn a_later_layout_wins() {
        let payload = Layout::new().file("etc/nac-emu/marker", "host\n", Attr::root(0o644));
        let (both, _) = Manifest::of([&before(), &payload]);
        assert_eq!(both.entries[Path::new("etc/nac-emu/marker")], Recorded::File(hash(b"host\n")));
    }

    #[test]
    fn retracts_what_is_no_longer_declared() {
        let mut upper = upper();
        let removed = manifest(&before()).retract(&manifest(&after()), &mut upper).unwrap();
        assert_eq!(
            removed,
            [PathBuf::from("usr/lib/nac-emu"), PathBuf::from("etc/systemd/system/usbmgr.service")]
        );
        assert!(upper.entries.contains_key(Path::new(UNIT)));
        assert!(upper.entries.contains_key(Path::new("usr/lib")), "implied parents stay");
    }

    #[test]
    fn keeps_what_was_changed_since_or_is_in_use() {
        let mut upper = upper()
            .with("etc/systemd/system/usbmgr.service", Found::File(b"[Unit]\n".to_vec()), 0o644)
            .with("usr/lib/nac-emu/state", Found::File(vec![]), 0o644);
        let removed = manifest(&before()).retract(&Manifest::default(), &mut upper).unwrap();
        assert_eq!(removed, [PathBuf::from(UNIT), PathBuf::from("etc/nac-emu/marker")]);
        assert!(upper.log.iter().all(|op| !op.contains("usbmgr")), "a user's unit stays");
        assert!(upper.entries.contains_key(Path::new("usr/lib/nac-emu")), "not empty");
        assert!(upper.entries.contains_key(Path::new("etc/nac-emu")), "never recorded");
    }

    #[test]
    fn an_unchanged_declaration_removes_nothing() {
        let mut upper = upper();
        assert!(manifest(&before()).retract(&manifest(&before()), &mut upper).unwrap().is_empty());
        assert!(upper.log.is_empty());
    }

    #[test]
    fn skips_what_it_cannot_record() {
        let layout = before().symlink("etc/a\tb", "/dev/null").symlink("etc/c", "/a\nb");
        let (manifest, unrecordable) = Manifest::of([&layout]);
        assert_eq!(unrecordable, [PathBuf::from("etc/a\tb"), PathBuf::from("etc/c")]);
        assert_eq!(manifest, self::manifest(&before()));
    }

    #[test]
    fn refuses_malformed_text() {
        for (text, line) in [
            ("", 1),
            ("nac-emu manifest 0\n", 1),
            ("nac-emu manifest 1\ndir etc\n", 2),
            ("nac-emu manifest 1\nfile xyz\tetc/a\n", 2),
            ("nac-emu manifest 1\nfifo\tetc/a\n", 2),
            ("nac-emu manifest 1\ndir\t../etc\n", 2),
            ("nac-emu manifest 1\ndir\t\n", 2),
            ("nac-emu manifest 1\ndir\tetc\nlink /dev/null\t/etc/x\n", 3),
            ("nac-emu manifest 1\ndir\ta//b\n", 2),
            ("nac-emu manifest 1\ndir\ta/./b\n", 2),
        ] {
            assert_eq!(Manifest::parse(text).err().map(|m| m.line), Some(line), "{text:?}");
        }
    }

    #[test]
    fn the_legacy_record_is_well_formed() {
        let legacy = Manifest::legacy();
        let mask = |unit: &str| legacy.entries.get(&Path::new(UNITS).join(unit));
        const UNITS: &str = "etc/systemd/system";
        let null = Some(&Recorded::Symlink("/dev/null".into()));
        assert_eq!(mask("usbmgr.service"), null);
        assert_eq!(mask("opt-oip-speech.automount"), null);
        assert_eq!(mask("nac-emu-console.service"), null);
        assert_eq!(Manifest::parse(&legacy.to_string()).unwrap(), legacy);
    }

    #[test]
    fn a_missing_record_is_the_legacy_one() {
        let dir = TempDir::new();
        let mut upper = Fake::default()
            .with("", Found::Dir, 0o755)
            .with("etc/systemd/system/usbmgr.service", Found::Symlink("/dev/null".into()), 0o777)
            .with("etc/systemd/system/wifi.service", Found::File(b"mine".to_vec()), 0o644);
        let record = Record::load(dir.record()).unwrap();
        assert_eq!(record.origin(), &Origin::Legacy);

        let removed = record.reconcile(&manifest(&after()), &mut upper).unwrap();
        assert_eq!(removed, [PathBuf::from("etc/systemd/system/usbmgr.service")]);
        assert!(upper.entries.contains_key(Path::new("etc/systemd/system/wifi.service")));
        let recorded = fs::read_to_string(dir.record()).unwrap();
        assert_eq!(Manifest::parse(&recorded).unwrap(), manifest(&after()));
        assert!(!dir.0.join("installed.manifest.partial").exists());
    }

    #[test]
    fn a_changed_declaration_is_taken_back_and_recorded() {
        let dir = TempDir::new();
        fs::write(dir.record(), manifest(&before()).to_string()).unwrap();
        let mut upper = upper();
        let record = Record::load(dir.record()).unwrap();
        assert_eq!(record.origin(), &Origin::Recorded);
        let removed = record.reconcile(&manifest(&after()), &mut upper).unwrap();
        assert_eq!(removed.len(), 2);
        assert_eq!(fs::read_to_string(dir.record()).unwrap(), manifest(&after()).to_string());

        // Unchanged: the record file isn't rewritten.
        let mtime = || fs::metadata(dir.record()).unwrap().modified().unwrap();
        let written = mtime();
        let record = Record::load(dir.record()).unwrap();
        assert!(record.reconcile(&manifest(&after()), &mut upper).unwrap().is_empty());
        assert_eq!(mtime(), written);
    }

    #[test]
    fn a_corrupt_record_is_taken_for_the_legacy_one() {
        let dir = TempDir::new();
        fs::write(dir.record(), "nac-emu manifest 1\ngarbage\n").unwrap();
        let record = Record::load(dir.record()).unwrap();
        assert_eq!(
            record.origin(),
            &Origin::Unreadable(Malformed { line: 2, reason: "no tab before the path" })
        );
        let mut upper = upper();
        record.reconcile(&manifest(&before()), &mut upper).unwrap();
        assert_eq!(fs::read_to_string(dir.record()).unwrap(), manifest(&before()).to_string());
    }
}
