//! The firmware's root filesystem images, each kept in its UBI volume (see
//! [`nac_image::volumes`]).
//!
//! The host hands each image over as a read-only disk at every boot. It is copied into its
//! volume only when the volume is missing, incomplete or holds a different image: a [`Stamp`]
//! of the image is recorded after a complete copy and compared at every boot. A copy is what the
//! update does on the unit, so the volume holds the image as it was installed, and what the
//! update's package stage then makes of it.

use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use nac_image::stamp::Stamp;
use nac_image::volumes;

use crate::log;
use crate::sys;
use crate::ubi::{Ubi, Volume};

/// A root filesystem image on its disk, for its volume.
pub struct Image {
    file: File,
    stamp: Stamp,
    volume: volumes::Volume,
}

impl Image {
    pub fn open(disk: &Path, volume: volumes::Volume) -> io::Result<Self> {
        let mut file = File::open(disk)?;
        let stamp = Stamp::of(&mut file)?;
        Ok(Self { file, stamp, volume })
    }

    /// Where the stamp of the image in the volume is recorded, in the folder `records`.
    fn stamp_file(&self, records: &Path) -> PathBuf {
        records.join(format!("ubi0_{}.stamp", self.volume.id))
    }

    /// The volume, if it holds this image completely: the stamp recorded in `records`
    /// matches, and the volume is large enough and not half-updated.
    pub fn installed(&self, ubi: &Ubi, records: &Path) -> io::Result<Option<Volume>> {
        let Some(volume) = ubi.volume(self.volume.id)? else { return Ok(None) };
        // No stamp means no complete install; any other error is reported, as treating it like
        // another image would install it again.
        let recorded = match fs::read_to_string(self.stamp_file(records)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            recorded => recorded?,
        };
        let complete = self.stamp.matches(&recorded)
            && volume.bytes >= self.stamp.size
            && !volume.interrupted_update()?;
        Ok(complete.then_some(volume))
    }

    /// Copies the image into a new volume, replacing any there, and records its stamp in
    /// `records`. Each step is on the NAND before the next starts, so an interrupted install
    /// leaves no stamp and is redone at the next update start.
    pub fn install(&mut self, ubi: &Ubi, records: &Path) -> io::Result<Volume> {
        let stamp_file = self.stamp_file(records);
        remove_file(&stamp_file)?;
        sys::sync();
        let (id, name) = (self.volume.id, self.volume.name);
        if ubi.volume(id)?.is_some() {
            ubi.remove_volume(id)?;
        }

        let size = self.stamp.size;
        let volume = ubi.create_volume(id, name, size)?;
        log!("{name}: copying {} MiB into ubi0_{id}", size >> 20);
        self.file.seek(SeekFrom::Start(0))?;
        let mut reported = 0;
        volume.write_image(&mut self.file, size, |done| {
            let percent = done * 100 / size;
            if percent >= reported + 10 {
                reported = percent - percent % 10;
                log!("{name}: {reported}%");
            }
        })?;
        sys::sync();

        fs::write(&stamp_file, format!("{}\n", self.stamp))?;
        sys::sync();
        log!("{name}: installed ({})", self.stamp);
        Ok(volume)
    }

    pub fn stamp(&self) -> Stamp {
        self.stamp
    }
}

/// Removes the file `path`, if it is there.
fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}
