//! Files that are whole or not there, and secrets only their owner may read.
//!
//! Everything the host keeps for good is written through this crate: a crash or a full disk while
//! writing leaves the earlier file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes `path` atomically via a unique temporary file in the same directory: runs `write`,
/// syncs, closes the handle (required before renaming on Windows), and renames into place.
/// Removes the temporary file on any error.
pub fn write_atomically(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    write_with(OpenOptions::new(), path, write)
}

/// The same for a secret: the file is its owner's alone from the start, where the platform has
/// such permissions.
pub fn write_private_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    restrict_to_owner(&mut options);
    write_with(options, path, |file| file.write_all(bytes))
}

/// Restricts a file `options` creates to its owner, where the platform has such permissions.
#[cfg(unix)]
fn restrict_to_owner(options: &mut OpenOptions) {
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
}

/// Restricts a file `options` creates to its owner, where the platform has such permissions.
#[cfg(not(unix))]
fn restrict_to_owner(_options: &mut OpenOptions) {}

/// Writes `bytes` to a new file at `path`, which is its owner's alone as with
/// [`write_private_atomically`]. Fails if there is a file.
pub fn create_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    restrict_to_owner(&mut options);
    let mut file = options.write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// [`write_atomically`], creating the temporary file with `options`.
fn write_with(
    mut options: OpenOptions,
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    options.write(true).create_new(true);
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{pid}-{seq}.tmp"));
        let candidate = PathBuf::from(name);
        match options.open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let written = write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn write_atomically_cleans_up_temp_file_and_keeps_original_on_write_error() {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "nac-files-atomic-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target = dir.join("data.json");
        fs::write(&target, "original").unwrap();

        let err = write_atomically(&target, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated failure"))
        });
        assert!(err.is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "temporary file was removed after failure");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_may_read_a_secret() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("nac-files-private-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secret");
        fs::write(&path, "an earlier one, readable by all").unwrap();
        write_private_atomically(&path, b"secret").unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }
}
