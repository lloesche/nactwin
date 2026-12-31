//! The emulated eMMC: a disk image of the machine's, and the map image the datastore's
//! navigation folder comes from.
//!
//! The eMMC is an MMC device, as on the unit: QEMU's eMMC on the second of two SD host
//! controllers, so the guest's kernel names it `mmcblk1` (see [`nac_image::emmc`]). Its image is
//! created blank, of the unit's size, and kept: the update system partitions and fills it, and
//! the read-write datastore on it keeps the unit's state from then on. The map image is a map
//! update's (`nac-firmware`'s `extract_maps`, see [`nac_image::maps`]), a virtio disk told
//! apart by its serial ([`nac_image::boot`]), attached read-only.
//!
//! An image of the emulator's earlier layout, which the update system would partition anew
//! over its contents, is found before QEMU starts ([`Emmc::unusable`]).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use nac_image::boot::MAPS_DISK_SERIAL;
use nac_image::emmc::{self, EmmcError};

use crate::machine::{escape_path, read_only_disk};

/// A machine's eMMC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emmc {
    /// The disk image, created blank of the unit's size ([`emmc::UNIT_SIZE`]) if missing (or
    /// created as a QCOW2 overlay when [`base`](Self::base) is set).
    pub image: PathBuf,
    /// When set, `image` is a QCOW2 copy-on-write overlay backed read-only by this raw eMMC image.
    pub base: Option<PathBuf>,
    /// The map image, if the unit has maps: its navigation folder with a map update installed.
    pub maps: Option<PathBuf>,
}

impl Emmc {
    /// An eMMC of the unit's size ([`emmc::UNIT_SIZE`]), without maps.
    pub fn new(image: impl Into<PathBuf>) -> Self {
        Self { image: image.into(), base: None, maps: None }
    }

    /// Why the existing image can't be used, if it can't. `None` for an image of the unit's
    /// size (or an overlay whose [`base`](Self::base) is of the unit's size), and where there is
    /// no image yet.
    pub fn unusable(&self) -> io::Result<Option<EmmcError>> {
        let target = self.base.as_deref().unwrap_or(&self.image);
        match fs::metadata(target) {
            Ok(image) => Ok(emmc::check_size(image.len()).err()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Deletes the image, so that the machine's next start gives it a blank one: everything on
    /// the unit's eMMC is lost (the update installs the datastore again).
    pub fn reset(&self) -> io::Result<()> {
        match fs::remove_file(&self.image) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }

    /// The QEMU arguments attaching the eMMC image and the map image. The eMMC goes on the second
    /// SD host controller; the first is the unit's SD card slot, empty.
    ///
    /// What the guest was told is written has to survive a power cut, which here is QEMU being
    /// killed. QEMU's eMMC has no cache the guest could flush, so each write has to be with the
    /// host's system when it ends. In a raw image it is. Of an overlay, QEMU keeps the tables of
    /// newly written clusters to itself until a flush; `writethrough` makes it flush after each
    /// write. Waiting for the host's disk as well would stop the machine for tenths of a second
    /// and only help if the host lost power, so the file under the overlay ignores flushes. (On
    /// the overlay itself, `no-flush` would undo `writethrough`.)
    pub(crate) fn qemu_args(&self) -> Vec<String> {
        let drive = if self.base.is_some() {
            format!(
                "if=none,id=emmc,format=qcow2,cache=writethrough,file.cache.no-flush=on,file={}",
                escape_path(&self.image)
            )
        } else {
            format!("if=none,id=emmc,format=raw,file={}", escape_path(&self.image))
        };
        let mut args: Vec<String> = [
            "-device",
            "sdhci-pci,id=mmc0",
            "-device",
            "sdhci-pci,id=mmc1",
            "-drive",
            &drive,
            "-device",
            "emmc,drive=emmc,bus=pcie.0/mmc1/sd-bus",
        ]
        .map(str::to_owned)
        .into();
        if let Some(maps) = &self.maps {
            args.extend(read_only_disk("maps", maps, MAPS_DISK_SERIAL));
        }
        args
    }
}

/// Creates the eMMC image at `path` unless one exists: the unit's size, reading as zero, as a new
/// eMMC does, in a sparse file, as the unit's 16 GB are mostly never written.
pub(crate) fn create_image(path: &Path) -> io::Result<()> {
    crate::image::create(path, |image| {
        crate::os::make_sparse(image)?;
        image.set_len(emmc::UNIT_SIZE)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_a_blank_image_once() {
        let dir = std::env::temp_dir().join(format!("nac-emu-emmc-{}", std::process::id()));
        let path = dir.join("machine/emmc.img");
        create_image(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), emmc::UNIT_SIZE);
        let mut head = vec![1; 1 << 20];
        io::Read::read_exact(&mut fs::File::open(&path).unwrap(), &mut head).unwrap();
        assert!(head.iter().all(|&byte| byte == 0));
        assert!(!dir.join("machine/emmc.img.partial").exists());

        // An existing image is the unit's state: it is never touched.
        fs::write(&path, b"state").unwrap();
        create_image(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"state");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_images_of_the_earlier_layout() {
        let dir = std::env::temp_dir().join(format!("nac-emu-emmc-check-{}", std::process::id()));
        let emmc = Emmc::new(dir.join("emmc.img"));
        assert_eq!(emmc.unusable().unwrap(), None, "no image yet");

        create_image(&emmc.image).unwrap();
        assert_eq!(emmc.unusable().unwrap(), None, "the unit's size");

        // An earlier emulator's image: 3 GiB, partitioned by the emulator.
        emmc.reset().unwrap();
        fs::File::create(&emmc.image).unwrap().set_len(3 << 30).unwrap();
        assert_eq!(emmc.unusable().unwrap(), Some(EmmcError::OtherSize(3 << 30)));

        emmc.reset().unwrap();
        assert!(!emmc.image.exists());
        emmc.reset().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn attaches_the_emmc_as_an_mmc_device_and_the_maps_by_serial() {
        let mut emmc = Emmc::new("/m/emmc,1.img");
        let args = emmc.qemu_args();
        assert_eq!(
            args,
            [
                "-device",
                "sdhci-pci,id=mmc0",
                "-device",
                "sdhci-pci,id=mmc1",
                "-drive",
                "if=none,id=emmc,format=raw,file=/m/emmc,,1.img",
                "-device",
                "emmc,drive=emmc,bus=pcie.0/mmc1/sd-bus"
            ]
        );
        emmc.maps = Some("/maps/maps,1.img".into());
        let args = emmc.qemu_args();
        assert_eq!(args[9], "if=none,id=maps,format=raw,readonly=on,file=/maps/maps,,1.img");
        assert_eq!(args[11], "virtio-blk-pci,drive=maps,serial=nac-maps");

        emmc.base = Some("/base/emmc.img".into());
        assert_eq!(
            emmc.qemu_args()[5],
            "if=none,id=emmc,format=qcow2,cache=writethrough,file.cache.no-flush=on,\
             file=/m/emmc,,1.img"
        );
    }
}
