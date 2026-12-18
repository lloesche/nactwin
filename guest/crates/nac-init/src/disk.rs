//! The machine's virtio disks, found by the serial the host gave them.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A virtio disk, identified by the serial the host gave it (`/sys/block/vd*/serial`), waiting
/// up to `timeout` for it to appear.
pub fn find_disk(serial: &str, timeout: Duration) -> io::Result<PathBuf> {
    let found = poll(timeout, || {
        for entry in fs::read_dir("/sys/block")? {
            let entry = entry?;
            let found = fs::read_to_string(entry.path().join("serial")).unwrap_or_default();
            if found.trim() == serial {
                return Ok(Some(Path::new("/dev").join(entry.file_name())));
            }
        }
        Ok(None)
    })?;
    found.ok_or_else(|| not_found(format!("no disk with serial {serial:?}")))
}

/// A virtio disk the machine may have, by its serial. The kernel has probed every disk before
/// it runs init: no need to wait for one.
pub fn find_optional(serial: &str) -> io::Result<Option<PathBuf>> {
    match find_disk(serial, Duration::ZERO) {
        Ok(disk) => Ok(Some(disk)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Calls `check` every 100 ms until it finds something or `timeout` has passed.
fn poll<T>(
    timeout: Duration,
    mut check: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = check()? {
            return Ok(Some(found));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn not_found(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, message)
}
