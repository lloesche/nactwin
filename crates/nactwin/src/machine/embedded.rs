//! The runtime folder packed into the executable at build time (see `build.rs`).
//!
//! It is unpacked once into `<data_dir>/runtime/<id>`, under a name that identifies the embedded
//! copy, and reused by every later start of the same program. Several programs, of the same or
//! of other versions, may share the data folder, so:
//!
//! - a folder counts as unpacked only once it holds its [completion marker](COMPLETE), written
//!   before the folder is renamed into place: one without it (an interrupted removal by an older
//!   version) is unpacked afresh;
//! - every program using a runtime holds a shared lock on `runtime/.lock` for as long as it runs;
//!   what isn't its own (other versions' runtimes, unpacking and trash folders left by
//!   interrupted starts) is cleared away only by a start that gets the lock to itself, i.e. when
//!   no other program uses any runtime;
//! - a runtime is removed by renaming it aside first, so it is never seen half-deleted.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

/// The file in an unpacked runtime that says it is complete.
const COMPLETE: &str = ".complete";
/// The lock file next to the runtimes.
const LOCK: &str = ".lock";

/// A runtime folder in use. Other programs leave it alone as long as this exists.
#[derive(Debug)]
pub struct Unpacked {
    pub dir: PathBuf,
    /// Shared lock on the runtimes' lock file.
    pub lock: File,
}

/// Unpacks the embedded runtime into `<data_dir>/runtime/<id>`, unless that is already there,
/// and returns the folder. `None` when this program was built without one.
#[cfg(embedded_runtime)]
pub fn unpack(data_dir: &Path) -> Option<io::Result<Unpacked>> {
    const ARCHIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/runtime.tgz"));
    const ID: &str = env!("NACTWIN_RUNTIME_ID");
    Some(unpack_archive(ARCHIVE, &data_dir.join("runtime").join(ID)))
}

#[cfg(not(embedded_runtime))]
pub fn unpack(_data_dir: &Path) -> Option<io::Result<Unpacked>> {
    None
}

/// Unpacks the gzip-compressed tar `archive` as `dir` unless it is there complete, and clears
/// away what else is next to it if no other program uses it.
#[cfg_attr(not(embedded_runtime), allow(dead_code))]
fn unpack_archive(archive: &[u8], dir: &Path) -> io::Result<Unpacked> {
    let parent = dir.parent().expect("below the data folder");
    fs::create_dir_all(parent)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => {
            remove_siblings(dir);
            lock.unlock()?;
        }
        Err(TryLockError::WouldBlock) => {
            log::info!("another nactwin is running: keeping old runtimes")
        }
        Err(TryLockError::Error(error)) => return Err(error),
    }
    // Between the unlock and here, another start may have cleared this runtime away: it is
    // checked only now, under the lock.
    lock.lock_shared()?;
    if !is_complete(dir) {
        install(archive, dir)?;
    }
    Ok(Unpacked { dir: dir.to_owned(), lock })
}

fn is_complete(dir: &Path) -> bool {
    dir.join(COMPLETE).is_file()
}

/// Unpacks `archive` into a private folder, marks it complete and renames it into place, so
/// `dir` is never seen half-written and concurrent starts of the same program don't collide.
fn install(archive: &[u8], dir: &Path) -> io::Result<()> {
    let staging = sibling(dir, "unpacking");
    let _ = fs::remove_dir_all(&staging);
    log::info!("unpacking the emulator runtime into {}", dir.display());
    let unpacked = tar::Archive::new(flate2::read::GzDecoder::new(archive))
        .unpack(&staging)
        .and_then(|()| fs::write(staging.join(COMPLETE), b""))
        .and_then(|()| {
            if dir.exists() && !is_complete(dir) {
                // Incomplete, so no program uses it. But a concurrent start of this program may
                // put its complete copy here right after the check. Renamed aside rather than
                // deleted in place, that copy is replaced whole by this identical one (or stays,
                // where it can't be moved while in use), never left half-deleted.
                let trash = sibling(dir, "trash");
                fs::rename(dir, &trash)?;
                let _ = fs::remove_dir_all(trash);
            }
            fs::rename(&staging, dir)
        });
    if let Err(error) = unpacked {
        let _ = fs::remove_dir_all(&staging);
        // Another start may have put the same runtime in place meanwhile.
        if !is_complete(dir) {
            return Err(error);
        }
    }
    Ok(())
}

/// A private working folder next to `dir`: `.<name>-<dir name>-<pid>`.
fn sibling(dir: &Path, name: &str) -> PathBuf {
    let id = dir.file_name().expect("a runtime folder").to_string_lossy();
    dir.with_file_name(format!(".{name}-{id}-{}", std::process::id()))
}

/// Removes everything next to `dir` but the lock file, best effort: the runtimes of other
/// versions of the program, and the unpacking and trash folders of interrupted starts. Called
/// only while no other program uses a runtime.
#[cfg_attr(not(embedded_runtime), allow(dead_code))]
fn remove_siblings(dir: &Path) {
    let Some(entries) = dir.parent().and_then(|parent| fs::read_dir(parent).ok()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path == dir || name == LOCK {
            continue;
        }
        log::info!("removing the old emulator runtime {}", path.display());
        let removed = if name.to_string_lossy().starts_with('.') {
            fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path))
        } else {
            // Out of the way in one step, then deleted at leisure.
            let trash = sibling(&path, "trash");
            fs::rename(&path, &trash).and_then(|()| fs::remove_dir_all(&trash))
        };
        if let Err(error) = removed {
            log::warn!("removing {}: {error}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    fn archive() -> Vec<u8> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (path, contents) in [("bzImage", &b"kernel"[..]), ("payload/usr/lib/a.so", b"lib")] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, path, contents).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("nactwin-embedded-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn unpacks_once_and_reuses_the_folder() {
        let root = temp_root("reuse");
        let dir = root.join("runtime").join("0123");
        let archive = archive();

        assert_eq!(unpack_archive(&archive, &dir).unwrap().dir, dir);
        assert_eq!(fs::read(dir.join("payload/usr/lib/a.so")).unwrap(), b"lib");
        // A second start finds it in place and leaves it alone; no staging folder is left.
        fs::write(dir.join("bzImage"), "changed").unwrap();
        unpack_archive(&archive, &dir).unwrap();
        assert_eq!(fs::read(dir.join("bzImage")).unwrap(), b"changed");
        assert_eq!(names(&root.join("runtime")), [".lock", "0123"]);

        // Another version's runtime and an interrupted start's folder are cleared away.
        fs::create_dir_all(root.join("runtime/.unpacking-4567-99/payload")).unwrap();
        let newer = root.join("runtime").join("4567");
        drop(unpack_archive(&archive, &newer).unwrap());
        assert_eq!(names(&root.join("runtime")), [".lock", "4567"]);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_folder_without_its_marker_is_unpacked_afresh() {
        let root = temp_root("incomplete");
        let dir = root.join("runtime").join("0123");
        // What a half-done removal leaves: some files, no marker.
        fs::create_dir_all(dir.join("payload")).unwrap();

        drop(unpack_archive(&archive(), &dir).unwrap());
        assert_eq!(fs::read(dir.join("bzImage")).unwrap(), b"kernel");
        assert!(is_complete(&dir));
        assert_eq!(names(&root.join("runtime")), [".lock", "0123"]);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_runtime_in_use_by_another_program_stays() {
        let root = temp_root("in-use");
        let runtimes = root.join("runtime");
        let archive = archive();
        // Another program runs on the old version and is still unpacking something.
        let other = unpack_archive(&archive, &runtimes.join("0123")).unwrap();
        fs::create_dir_all(runtimes.join(".unpacking-0123-99")).unwrap();

        let newer = unpack_archive(&archive, &runtimes.join("4567")).unwrap();
        assert_eq!(names(&runtimes), [".lock", ".unpacking-0123-99", "0123", "4567"]);

        // Once it has ended, the next start clears its runtime away.
        drop((other, newer));
        drop(unpack_archive(&archive, &runtimes.join("4567")).unwrap());
        assert_eq!(names(&runtimes), [".lock", "4567"]);

        fs::remove_dir_all(root).unwrap();
    }
}
