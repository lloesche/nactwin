//! Writing files so that they appear complete or not at all.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::Result;

/// Writes `path` through `write`: into a temporary file next to it first, renamed over `path`
/// once `write` succeeded and the data is on disk. On failure the temporary file is removed.
///
/// Every call writes its own temporary file (`<name>.<pid>-<n>.partial`), so concurrent writers
/// of the same path — in this process or others — never share one: each renames a complete file
/// of its own, and the last rename wins.
pub(crate) fn write_atomically<T>(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<T>,
) -> Result<T> {
    let (partial, file) = create_partial(path)?;
    let result = (|| -> Result<T> {
        let mut writer = BufWriter::with_capacity(1 << 20, file);
        let value = write(&mut writer)?;
        writer.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;
        fs::rename(&partial, path)?;
        Ok(value)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// Creates a temporary file for `path` that no other writer uses.
fn create_partial(path: &Path) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a file path", path.display()),
        )
    })?;
    loop {
        let mut partial_name = OsString::from(name);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        partial_name.push(format!(".{}-{n}.partial", std::process::id()));
        let partial = path.with_file_name(partial_name);
        // `create_new` fails rather than reuse a file, e.g. one left by a crashed process
        // that had the same process ID.
        match OpenOptions::new().write(true).create_new(true).open(&partial) {
            Ok(file) => return Ok((partial, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::testutil::TempDir;
    use std::io::Write;
    use std::sync::Barrier;

    #[test]
    fn replaces_the_file_on_success() {
        let dir = TempDir::new("atomic-ok");
        let path = dir.path().join("out.bin");
        fs::write(&path, b"old").unwrap();
        write_atomically(&path, |file| Ok(file.write_all(b"new")?)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn leaves_nothing_behind_on_failure() {
        let dir = TempDir::new("atomic-fail");
        let path = dir.path().join("out.bin");
        let result: Result<()> = write_atomically(&path, |file| {
            file.write_all(b"partial")?;
            Err(Error::Padding)
        });
        assert!(matches!(result, Err(Error::Padding)));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn concurrent_writers_do_not_mix() {
        let dir = TempDir::new("atomic-concurrent");
        let path = dir.path().join("out.bin");
        let contents: Vec<Vec<u8>> = (0..2u8).map(|i| vec![b'a' + i; 1 << 21]).collect();
        // Both writers have their file open and half written before either goes on.
        let barrier = Barrier::new(contents.len());
        std::thread::scope(|scope| {
            for content in &contents {
                let (path, barrier) = (&path, &barrier);
                scope.spawn(move || {
                    write_atomically(path, |file| {
                        let (first, second) = content.split_at(content.len() / 2);
                        file.write_all(first)?;
                        file.flush()?;
                        barrier.wait();
                        file.write_all(second)?;
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
        let written = fs::read(&path).unwrap();
        assert!(contents.contains(&written), "the file mixes both writers' data");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
