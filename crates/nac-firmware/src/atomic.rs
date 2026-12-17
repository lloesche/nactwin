//! Writing files so that they appear complete or not at all.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::path::Path;

use crate::error::Result;

/// Writes `path` through `write`: into `<path>.partial` first, renamed over `path` once `write`
/// succeeded and the data is on disk. On failure the partial file is removed.
pub(crate) fn write_atomically<T>(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<T>,
) -> Result<T> {
    let mut partial_name = path.file_name().map(OsString::from).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a file path", path.display()),
        )
    })?;
    partial_name.push(".partial");
    let partial = path.with_file_name(partial_name);

    let written = File::create(&partial).map_err(Into::into).and_then(|file| {
        let mut writer = BufWriter::with_capacity(1 << 20, file);
        let value = write(&mut writer)?;
        writer.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;
        Ok(value)
    });
    match written {
        Ok(value) => {
            fs::rename(&partial, path)?;
            Ok(value)
        }
        Err(err) => {
            let _ = fs::remove_file(&partial);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::testutil::TempDir;
    use std::io::Write;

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
}
