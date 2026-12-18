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

use crate::machine::read_only_disk;

/// A machine's eMMC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emmc {
    /// The disk image, created blank of the unit's size ([`emmc::UNIT_SIZE`]) if missing.
    pub image: PathBuf,
    /// The map image, if the unit has maps: its navigation folder with a map update installed.
    pub maps: Option<PathBuf>,
}

impl Emmc {
    /// An eMMC of the unit's size ([`emmc::UNIT_SIZE`]), without maps.
    pub fn new(image: impl Into<PathBuf>) -> Self {
        Self { image: image.into(), maps: None }
    }

    /// Why the existing image can't be used, if it can't. `None` for an image of the unit's
    /// size, and where there is no image yet.
    pub fn unusable(&self) -> io::Result<Option<EmmcError>> {
        match fs::metadata(&self.image) {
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

    /// Its files as the QEMU process sees them, translated by `qemu_path`.
    pub(crate) fn qemu_paths<E>(
        &self,
        qemu_path: impl Fn(&Path) -> Result<String, E>,
    ) -> Result<EmmcPaths, E> {
        Ok(EmmcPaths {
            image: qemu_path(&self.image)?,
            maps: self.maps.as_deref().map(qemu_path).transpose()?,
        })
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

/// The eMMC's files as the QEMU process sees them (see [`crate::QemuBackend::qemu_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EmmcPaths {
    pub image: String,
    pub maps: Option<String>,
}

impl EmmcPaths {
    /// The QEMU arguments attaching the eMMC image and the map image, each value passed through
    /// `escape` (QEMU's option syntax). The eMMC goes on the second SD host controller, the
    /// first is the unit's SD card slot, empty.
    pub(crate) fn qemu_args(&self, escape: impl Fn(&str) -> String) -> Vec<String> {
        let mut args: Vec<String> = [
            "-device",
            "sdhci-pci,id=mmc0",
            "-device",
            "sdhci-pci,id=mmc1",
            "-drive",
            &format!("if=none,id=emmc,format=raw,file={}", escape(&self.image)),
            "-device",
            "emmc,drive=emmc,bus=/gpex-pcihost/pcie.0/mmc1/sd-bus",
        ]
        .map(str::to_owned)
        .into();
        if let Some(maps) = &self.maps {
            args.extend(read_only_disk("maps", &escape(maps), MAPS_DISK_SERIAL));
        }
        args
    }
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
        let paths = EmmcPaths { image: "/m/emmc,1.img".into(), maps: None };
        let args = paths.qemu_args(|value| value.replace(',', ",,"));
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
                "emmc,drive=emmc,bus=/gpex-pcihost/pcie.0/mmc1/sd-bus"
            ]
        );
        let paths = EmmcPaths { maps: Some("/maps/maps.img".into()), ..paths };
        let args = paths.qemu_args(str::to_owned);
        assert_eq!(args[9], "if=none,id=maps,format=raw,readonly=on,file=/maps/maps.img");
        assert_eq!(args[11], "virtio-blk-pci,drive=maps,serial=nac-maps");
    }
}
