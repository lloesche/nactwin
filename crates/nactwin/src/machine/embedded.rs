//! The runtime folder packed into the executable at build time (see `build.rs`).
//!
//! It is unpacked once into the data folder, under a name that identifies the embedded copy, and
//! reused by every later start of the same program. Runtimes of other versions of the program
//! are removed then.

use std::io;
use std::path::{Path, PathBuf};

/// Unpacks the embedded runtime into `<data_dir>/runtime/<id>`, unless that is already there,
/// and returns the folder. `None` when this program was built without one.
#[cfg(embedded_runtime)]
pub fn unpack(data_dir: &Path) -> Option<io::Result<PathBuf>> {
    const ARCHIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/runtime.tgz"));
    const ID: &str = env!("NACTWIN_RUNTIME_ID");
    Some(unpack_archive(ARCHIVE, &data_dir.join("runtime").join(ID)))
}

#[cfg(not(embedded_runtime))]
pub fn unpack(_data_dir: &Path) -> Option<io::Result<PathBuf>> {
    None
}

/// Unpacks the gzip-compressed tar `archive` as `dir`: into a private folder first, renamed into
/// place when complete, so `dir` is never seen half-written and concurrent starts don't collide.
#[cfg_attr(not(embedded_runtime), allow(dead_code))]
fn unpack_archive(archive: &[u8], dir: &Path) -> io::Result<PathBuf> {
    if dir.is_dir() {
        remove_siblings(dir);
        return Ok(dir.to_owned());
    }
    let parent = dir.parent().expect("below the data folder");
    std::fs::create_dir_all(parent)?;
    let staging = parent.join(format!(".unpacking-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    log::info!("unpacking the emulator runtime into {}", dir.display());
    let unpacked = tar::Archive::new(flate2::read::GzDecoder::new(archive))
        .unpack(&staging)
        .and_then(|()| std::fs::rename(&staging, dir));
    if let Err(error) = unpacked {
        let _ = std::fs::remove_dir_all(&staging);
        // Another start may have put the same runtime in place meanwhile.
        if !dir.is_dir() {
            return Err(error);
        }
    }
    remove_siblings(dir);
    Ok(dir.to_owned())
}

/// Removes what else is next to `dir`, best effort: the runtimes of other versions of the
/// program, and unpacking folders left by interrupted starts. A folder still in use by another
/// running nactwin (whose files Windows keeps open) stays until a later start.
#[cfg_attr(not(embedded_runtime), allow(dead_code))]
fn remove_siblings(dir: &Path) {
    let Some(entries) = dir.parent().and_then(|parent| std::fs::read_dir(parent).ok()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path != dir {
            log::info!("removing the old emulator runtime {}", path.display());
            let _ = std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path));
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
        for (path, contents) in [("zImage", &b"kernel"[..]), ("payload/usr/lib/a.so", b"lib")] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, path, contents).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn unpacks_once_and_reuses_the_folder() {
        let root = std::env::temp_dir().join(format!("nactwin-embedded-{}", std::process::id()));
        let dir = root.join("runtime").join("0123");
        let archive = archive();

        assert_eq!(unpack_archive(&archive, &dir).unwrap(), dir);
        assert_eq!(std::fs::read(dir.join("payload/usr/lib/a.so")).unwrap(), b"lib");
        // A second start finds it in place and leaves it alone.
        std::fs::write(dir.join("zImage"), "changed").unwrap();
        unpack_archive(&archive, &dir).unwrap();
        assert_eq!(std::fs::read(dir.join("zImage")).unwrap(), b"changed");
        // No staging folder is left behind.
        let names: Vec<_> = std::fs::read_dir(root.join("runtime")).unwrap().collect();
        assert_eq!(names.len(), 1);

        // Another version's runtime and an interrupted start's folder are cleared away.
        let newer = root.join("runtime").join("4567");
        std::fs::create_dir_all(root.join("runtime/.unpacking-99/payload")).unwrap();
        unpack_archive(&archive, &newer).unwrap();
        let names: Vec<_> = std::fs::read_dir(root.join("runtime"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["4567"]);

        std::fs::remove_dir_all(root).unwrap();
    }
}
