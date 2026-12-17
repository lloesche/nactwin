//! The firmware's root filesystem image, kept in a UBI volume.
//!
//! The host hands the image over as a read-only disk at every boot. Copying it into the NAND
//! happens only when the volume is missing, incomplete or holds a different image; the check
//! compares a [stamp](stamp) of the image with the one recorded after the last copy.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use crate::log;
use crate::ubi::{Ubi, Volume};

pub const VOLUME_ID: u32 = 0;
pub const VOLUME_NAME: &str = "rootfs";

/// Makes the rootfs volume hold the image on `disk`. `stamp_file` records which image it holds.
pub fn sync(ubi: &Ubi, disk: &Path, stamp_file: &Path) -> io::Result<Volume> {
    let mut image = File::open(disk)?;
    let size = image.seek(SeekFrom::End(0))?;
    let stamp = stamp(&mut image, size)?;

    if let Some(volume) = ubi.volume(VOLUME_ID)? {
        let recorded = fs::read_to_string(stamp_file).unwrap_or_default();
        if recorded == stamp && volume.bytes >= size && !volume.interrupted_update()? {
            log!("rootfs: up to date ({})", stamp.trim_end());
            return Ok(volume);
        }
        log!("rootfs: image changed or copy incomplete, replacing the volume");
        remove_stamp(stamp_file)?;
        ubi.remove_volume(VOLUME_ID)?;
    }

    let volume = ubi.create_volume(VOLUME_ID, VOLUME_NAME, size)?;
    log!("rootfs: copying {} MiB into ubi0_{VOLUME_ID}", size >> 20);
    image.seek(SeekFrom::Start(0))?;
    let mut reported = 0;
    volume.write_image(&mut image, size, |done| {
        let percent = done * 100 / size;
        if percent >= reported + 10 {
            reported = percent - percent % 10;
            log!("rootfs: {reported}%");
        }
    })?;
    fs::write(stamp_file, &stamp)?;
    File::open(stamp_file)?.sync_all()?;
    Ok(volume)
}

fn remove_stamp(stamp_file: &Path) -> io::Result<()> {
    match fs::remove_file(stamp_file) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Identifies an image cheaply: its size and a hash of its first and last MiB. The head holds
/// the UBIFS superblock (with the filesystem's UUID) and master nodes, which differ between any
/// two images; hashing all of it would cost seconds of emulated CPU at every boot.
fn stamp(image: &mut File, size: u64) -> io::Result<String> {
    const SPAN: u64 = 1 << 20;
    let mut hash = Fnv1a::default();
    for start in [0, size.saturating_sub(SPAN)] {
        let mut buffer = vec![0; SPAN.min(size) as usize];
        image.seek(SeekFrom::Start(start))?;
        image.read_exact(&mut buffer)?;
        hash.update(&buffer);
    }
    Ok(format!("size={size} fnv1a64={:016x}\n", hash.0))
}

/// 64-bit FNV-1a: an identity check, not a security measure.
struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv1a {
    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}
