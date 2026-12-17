//! The emulated NAND: a virtual disk, exposed as an MTD device by block2mtd.
//!
//! The firmware's UBIFS images are made for a particular flash geometry (page and eraseblock
//! size), which UBI and UBIFS check at mount time. [`Geometry`] is read from the root
//! filesystem image itself, and block2mtd (with the kernel patch in
//! `emu/kernel/block2mtd-writesize.patch`) emulates exactly that geometry.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::sys;

/// Flash geometry: the NAND page (UBI's minimum I/O unit) and the physical eraseblock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub page: u32,
    pub eraseblock: u32,
}

impl Geometry {
    /// The geometry a UBIFS image was made for, from its superblock (the image's first node).
    ///
    /// UBI keeps its two headers in the first two pages of each eraseblock, so a logical
    /// eraseblock of `leb_size` bytes lives in a physical one of `leb_size + 2 pages`.
    pub fn of_ubifs_image(superblock: &[u8]) -> io::Result<Self> {
        const MAGIC: u32 = 0x0610_1831;
        const SUPERBLOCK_NODE: u8 = 6;
        let le32 = |at: usize| -> u32 {
            superblock
                .get(at..at + 4)
                .map_or(0, |b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
        };
        if le32(0) != MAGIC || superblock.get(20) != Some(&SUPERBLOCK_NODE) {
            return Err(invalid("the root filesystem image is not a UBIFS image"));
        }
        // ubifs_sb_node: 24-byte common header, 2 padding, key hash, key format, flags, then
        // min_io_size and leb_size.
        let (page, leb) = (le32(32), le32(36));
        if !page.is_power_of_two() || leb == 0 || leb % page != 0 {
            return Err(invalid("implausible UBIFS geometry"));
        }
        Ok(Self { page, eraseblock: leb + 2 * page })
    }
}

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

/// Whether a disk has never been written: a freshly created, sparse image reads as zeros, which
/// UBI would take for corrupted flash. Erased flash reads as 0xFF instead.
pub fn is_blank(disk: &Path) -> io::Result<bool> {
    let mut head = [0u8; 4096];
    File::open(disk)?.read_exact(&mut head)?;
    Ok(head.iter().all(|&b| b == 0))
}

/// An MTD device backed by a disk.
#[derive(Debug, Clone)]
pub struct Mtd {
    pub index: u32,
    pub size: u64,
    pub eraseblock: u32,
}

impl Mtd {
    /// Presents `disk` as an MTD device named `label` with the given geometry.
    pub fn attach(disk: &Path, label: &str, geometry: Geometry) -> io::Result<Self> {
        if let Some(mtd) = Self::find(label)? {
            return Ok(mtd);
        }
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
                return Ok(Some(Self {
                    index,
                    size: read_number(&dir.join("size"))?,
                    eraseblock: read_number(&dir.join("erasesize"))? as u32,
                }));
            }
        }
        Ok(None)
    }

    /// Erases the whole device to 0xFF. The first eraseblock goes last, so an interrupted erase
    /// leaves the disk looking [blank](is_blank) and is redone at the next boot.
    pub fn erase_all(&self) -> io::Result<()> {
        #[repr(C)]
        struct EraseInfo64 {
            start: u64,
            length: u64,
        }
        const MEMERASE64: u32 = sys::iow::<EraseInfo64>(b'M', 20);

        let device = File::options().read(true).write(true).open(self.device())?;
        let first = u64::from(self.eraseblock);
        for (start, length) in [(first, self.size - first), (0, first)] {
            sys::ioctl_write(&device, MEMERASE64, &EraseInfo64 { start, length })?;
        }
        Ok(())
    }

    pub fn device(&self) -> PathBuf {
        PathBuf::from(format!("/dev/mtd{}", self.index))
    }
}

pub(crate) fn read_trimmed(path: &Path) -> io::Result<String> {
    Ok(fs::read_to_string(path)?.trim().to_owned())
}

pub(crate) fn read_number(path: &Path) -> io::Result<u64> {
    read_trimmed(path)?.parse().map_err(|_| invalid(format!("{} is not a number", path.display())))
}

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
