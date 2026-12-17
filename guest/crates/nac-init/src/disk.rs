//! The machine's virtio disks: found by the serial the host gave them, and their partitions.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::sys::{self, Io};

/// `BLKRRPART`: has the kernel read a disk's partition table again.
const BLKRRPART: Io = Io::new(0x12, 95);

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

/// Has the kernel read the partition table of `disk` (an open whole disk, none of whose
/// partitions is in use) again, after it was written.
pub fn reread_partitions(disk: &File) -> io::Result<()> {
    sys::ioctl(disk, BLKRRPART)?;
    Ok(())
}

/// The device of partition `number` of `disk` (e.g. `/dev/vdc2`), waiting up to `timeout` for
/// the kernel to present it.
pub fn partition(disk: &Path, number: u32, timeout: Duration) -> io::Result<PathBuf> {
    let name = disk.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let sysfs = Path::new("/sys/block").join(name);
    let found = poll(timeout, || {
        for entry in fs::read_dir(&sysfs)? {
            let entry = entry?;
            let partition = fs::read_to_string(entry.path().join("partition")).unwrap_or_default();
            if partition.trim().parse() == Ok(number) {
                let device = Path::new("/dev").join(entry.file_name());
                return Ok(device.exists().then_some(device));
            }
        }
        Ok(None)
    })?;
    found.ok_or_else(|| not_found(format!("{} has no partition {number}", disk.display())))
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
