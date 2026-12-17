//! The firmware's root filesystem image, kept in a UBI volume.
//!
//! The host hands the image over as a read-only disk at every boot. It is copied into the NAND
//! only when the volume is missing, incomplete or holds a different image: a [`Stamp`] of the
//! image is recorded after a complete copy and compared at every boot.

use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom};
use std::path::Path;

use nac_image::stamp::Stamp;

use crate::log;
use crate::sys;
use crate::ubi::{Ubi, Volume};

pub const VOLUME_ID: u32 = 0;
pub const VOLUME_NAME: &str = "rootfs";

/// The root filesystem image on its disk.
pub struct Image {
    file: File,
    stamp: Stamp,
}

impl Image {
    pub fn open(disk: &Path) -> io::Result<Self> {
        let mut file = File::open(disk)?;
        let stamp = Stamp::of(&mut file)?;
        Ok(Self { file, stamp })
    }

    /// The rootfs volume, if it holds this image completely: the stamp recorded in
    /// `stamp_file` matches, and the volume is large enough and not half-updated.
    pub fn installed(&self, ubi: &Ubi, stamp_file: &Path) -> io::Result<Option<Volume>> {
        let Some(volume) = ubi.volume(VOLUME_ID)? else { return Ok(None) };
        // No stamp means no complete install; any other error is reported, as treating it like
        // another image would clear the writable layer.
        let recorded = match fs::read_to_string(stamp_file) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            recorded => recorded?,
        };
        let complete = self.stamp.matches(&recorded)
            && volume.bytes >= self.stamp.size
            && !volume.interrupted_update()?;
        Ok(complete.then_some(volume))
    }

    /// Copies the image into a new rootfs volume, replacing any there, and records its stamp in
    /// `stamp_file`. Each step is on the NAND before the next starts, so an interrupted
    /// install leaves no stamp and is redone at the next boot.
    pub fn install(&mut self, ubi: &Ubi, stamp_file: &Path) -> io::Result<Volume> {
        remove_file(stamp_file)?;
        sys::sync();
        if ubi.volume(VOLUME_ID)?.is_some() {
            ubi.remove_volume(VOLUME_ID)?;
        }

        let size = self.stamp.size;
        let volume = ubi.create_volume(VOLUME_ID, VOLUME_NAME, size)?;
        log!("rootfs: copying {} MiB into ubi0_{VOLUME_ID}", size >> 20);
        self.file.seek(SeekFrom::Start(0))?;
        let mut reported = 0;
        volume.write_image(&mut self.file, size, |done| {
            let percent = done * 100 / size;
            if percent >= reported + 10 {
                reported = percent - percent % 10;
                log!("rootfs: {reported}%");
            }
        })?;
        sys::sync();

        fs::write(stamp_file, format!("{}\n", self.stamp))?;
        sys::sync();
        log!("rootfs: installed ({})", self.stamp);
        Ok(volume)
    }

    pub fn stamp(&self) -> Stamp {
        self.stamp
    }
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}
