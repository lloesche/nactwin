//! The emulated NAND: a virtual disk, exposed as an MTD device by block2mtd.
//!
//! The host creates the disk as erased flash (all 0xFF). block2mtd, with the kernel patches in
//! `emu/kernel/`, presents it in the root filesystem image's flash geometry and makes every
//! erase and write reach the disk before it completes, as on real flash.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nac_image::flash::{EC_HEADER_SIZE, Eraseblock, Geometry};

/// A virtio disk, identified by the serial the host gave it (`/sys/block/vd*/serial`).
pub fn find_disk(serial: &str, timeout: Duration) -> io::Result<PathBuf> {
    let deadline = Instant::now() + timeout;
    loop {
        for entry in fs::read_dir("/sys/block")? {
            let entry = entry?;
            let found = fs::read_to_string(entry.path().join("serial")).unwrap_or_default();
            if found.trim() == serial {
                return Ok(Path::new("/dev").join(entry.file_name()));
            }
        }
        if Instant::now() > deadline {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no disk with serial {serial:?}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What the NAND disk holds, judged by its first eraseblock that isn't erased (UBI writes its
/// header to every eraseblock it uses): erased flash or UBI for `geometry`. Anything else is an
/// error, so UBI is never attached to a disk it would misread or reformat.
pub fn survey(disk: &Path, geometry: Geometry) -> io::Result<Eraseblock> {
    let mut device = File::open(disk)?;
    let size = device.seek(SeekFrom::End(0))?;
    let mut head = [0; EC_HEADER_SIZE];
    for start in (0..size).step_by(geometry.eraseblock as usize) {
        device.seek(SeekFrom::Start(start))?;
        device.read_exact(&mut head)?;
        match geometry.inspect(&head).map_err(invalid)? {
            Eraseblock::Erased => continue,
            ubi => return Ok(ubi),
        }
    }
    Ok(Eraseblock::Erased)
}

/// An MTD device backed by a disk.
#[derive(Debug, Clone)]
pub struct Mtd {
    pub index: u32,
    pub size: u64,
}

impl Mtd {
    /// Presents `disk` as an MTD device named `label` with the given geometry.
    pub fn attach(disk: &Path, label: &str, geometry: Geometry) -> io::Result<Self> {
        let param = format!("{},{},{label},{}", disk.display(), geometry.eraseblock, geometry.page);
        fs::write("/sys/module/block2mtd/parameters/block2mtd", param)?;
        Self::find(label)?.ok_or_else(|| {
            io::Error::other(format!(
                "block2mtd didn't take {} (see the kernel log)",
                disk.display()
            ))
        })
    }

    fn find(label: &str) -> io::Result<Option<Self>> {
        for entry in fs::read_dir("/sys/class/mtd")? {
            let dir = entry?.path();
            let Some(index) = dir
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("mtd"))
                .and_then(|n| n.parse().ok())
            else {
                continue; // mtdNro, the read-only twins
            };
            if read_trimmed(&dir.join("name"))? == label {
                return Ok(Some(Self { index, size: read_number(&dir.join("size"))? }));
            }
        }
        Ok(None)
    }
}

pub(crate) fn read_trimmed(path: &Path) -> io::Result<String> {
    Ok(fs::read_to_string(path)?.trim().to_owned())
}

pub(crate) fn read_number(path: &Path) -> io::Result<u64> {
    read_trimmed(path)?.parse().map_err(|_| invalid(format!("{} is not a number", path.display())))
}

pub(crate) fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}
