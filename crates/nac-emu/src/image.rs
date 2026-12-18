//! Creating a machine's disk images.

use std::fs::{self, File};
use std::io;
use std::path::Path;

/// Creates the disk image at `path` unless one exists, its content written by `fill` into the
/// new, empty file, open for reading and writing. The image is written under a temporary name
/// and renamed into place once complete, so an interrupted creation leaves nothing that looks
/// like an image: an existing image is the unit's state and is never touched.
pub(crate) fn create(
    path: &Path,
    fill: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = Path::new(&partial);
    // Not `File::create_new`: Windows' share into WSL (`\\wsl.localhost\…`) rejects it.
    let mut image =
        File::options().read(true).write(true).create(true).truncate(true).open(partial)?;
    fill(&mut image)?;
    image.sync_all()?;
    fs::rename(partial, path)
}
