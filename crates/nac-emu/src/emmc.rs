//! The emulated eMMC: a disk image of the machine's, and the datastore seed it is filled from.
//!
//! Both are virtio disks told apart by serial ([`nac_image::boot`]). The eMMC image is created
//! blank and kept: the guest's init partitions and fills it at the first boot, and the
//! read-write datastore on it keeps the unit's state from then on. The seed is the firmware's
//! (`nac-firmware`'s `extract_datastore`), attached read-only.

use std::io;
use std::path::{Path, PathBuf};

use nac_image::boot::{DATASTORE_DISK_SERIAL, EMMC_DISK_SERIAL};

/// A machine's eMMC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emmc {
    /// The disk image, created blank of [`size`](Self::size) bytes if missing.
    pub image: PathBuf,
    pub size: u64,
    /// The datastore seed of the firmware the machine boots.
    pub datastore: PathBuf,
}

impl Emmc {
    /// The size of a new eMMC image: room for the datastore and a few hundred MiB of state
    /// (see `nac_image::emmc`).
    pub const DEFAULT_SIZE: u64 = 1 << 30;

    /// An eMMC of the default size.
    pub fn new(image: impl Into<PathBuf>, datastore: impl Into<PathBuf>) -> Self {
        Self { image: image.into(), size: Self::DEFAULT_SIZE, datastore: datastore.into() }
    }

    /// Its files as the QEMU process sees them, translated by `qemu_path`.
    pub(crate) fn qemu_paths<E>(
        &self,
        qemu_path: impl Fn(&Path) -> Result<String, E>,
    ) -> Result<EmmcPaths, E> {
        Ok(EmmcPaths { image: qemu_path(&self.image)?, datastore: qemu_path(&self.datastore)? })
    }
}

/// Creates the eMMC image at `path` unless one exists: `size` bytes that read as zero, as a new
/// eMMC does. Extending an empty file writes nothing, so this is quick even where the host's
/// filesystem doesn't make the file sparse.
pub(crate) fn create_image(path: &Path, size: u64) -> io::Result<()> {
    crate::image::create(path, |image| image.set_len(size))
}

/// The eMMC's files as the QEMU process sees them (see [`crate::QemuBackend::qemu_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EmmcPaths {
    pub image: String,
    pub datastore: String,
}

/// The QEMU arguments attaching the eMMC image and the seed, given by their paths as QEMU sees
/// them (option values escaped).
pub(crate) fn qemu_args(image: &str, datastore: &str) -> [String; 8] {
    [
        "-drive".into(),
        format!("if=none,id=emmc,format=raw,file={image}"),
        "-device".into(),
        format!("virtio-blk-pci,drive=emmc,serial={EMMC_DISK_SERIAL}"),
        "-drive".into(),
        format!("if=none,id=datastore,format=raw,readonly=on,file={datastore}"),
        "-device".into(),
        format!("virtio-blk-pci,drive=datastore,serial={DATASTORE_DISK_SERIAL}"),
    ]
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn creates_a_blank_image_once() {
        let dir = std::env::temp_dir().join(format!("nac-emu-emmc-{}", std::process::id()));
        let path = dir.join("machine/emmc.img");
        create_image(&path, 1 << 20).unwrap();
        let image = fs::read(&path).unwrap();
        assert_eq!(image.len(), 1 << 20);
        assert!(image.iter().all(|&byte| byte == 0));
        assert!(!dir.join("machine/emmc.img.partial").exists());

        // An existing image is the unit's state: it is never touched.
        fs::write(&path, b"state").unwrap();
        create_image(&path, 1 << 20).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"state");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn attaches_the_image_and_the_seed_read_only_by_serial() {
        let args = qemu_args("/m/emmc.img", "/fw/datastore.tar");
        assert_eq!(args[1], "if=none,id=emmc,format=raw,file=/m/emmc.img");
        assert_eq!(args[3], "virtio-blk-pci,drive=emmc,serial=nac-emmc");
        assert_eq!(args[5], "if=none,id=datastore,format=raw,readonly=on,file=/fw/datastore.tar");
        assert_eq!(args[7], "virtio-blk-pci,drive=datastore,serial=nac-datastore");
    }
}
