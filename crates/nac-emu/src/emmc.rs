//! The emulated eMMC: a disk image of the machine's, and the datastore seed it is filled from.
//!
//! Both are virtio disks told apart by serial ([`nac_image::boot`]). The eMMC image is created
//! blank and kept: the guest's init partitions and fills it at the first boot, and the
//! read-write datastore on it keeps the unit's state from then on. The seed is the firmware's
//! (`nac-firmware`'s `extract_datastore`), attached read-only.
//!
//! An image the guest's init would refuse (too small for the partitions, or partitioned
//! otherwise, as by an earlier version of the emulator) is found before QEMU starts:
//! [`Emmc::unusable`] runs the guest's own check ([`nac_image::emmc::Table`]) on the host.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use nac_image::boot::{DATASTORE_DISK_SERIAL, EMMC_DISK_SERIAL};
use nac_image::emmc::{EmmcError, SECTOR, Table};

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
    /// The size of a new eMMC image: room for the datastore and about a GiB of state (see
    /// `nac_image::emmc`).
    pub const DEFAULT_SIZE: u64 = 3 << 30;

    /// An eMMC of the default size.
    pub fn new(image: impl Into<PathBuf>, datastore: impl Into<PathBuf>) -> Self {
        Self { image: image.into(), size: Self::DEFAULT_SIZE, datastore: datastore.into() }
    }

    /// Why the guest would refuse the existing image, if it would: the partition table it
    /// would give a disk of the image's size, checked against the image's first sector. `None`
    /// for an image it takes, and where there is no image yet.
    pub fn unusable(&self) -> io::Result<Option<EmmcError>> {
        let mut image = match File::open(&self.image) {
            Ok(image) => image,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let table = match Table::for_disk(image.metadata()?.len()) {
            Ok(table) => table,
            Err(err) => return Ok(Some(err)),
        };
        let mut first_sector = Vec::with_capacity(SECTOR as usize);
        image.by_ref().take(SECTOR).read_to_end(&mut first_sector)?;
        Ok(table.inspect(&first_sector).err())
    }

    /// Deletes the image, so that the machine's next start gives it a blank one: everything on
    /// the unit's eMMC is lost (the read-only datastore is filled again from the seed).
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

    fn write_first_sector(image: &Path, sector: &[u8]) {
        use std::io::Write;
        File::options().write(true).open(image).unwrap().write_all(sector).unwrap();
    }

    #[test]
    fn finds_images_the_guest_would_refuse() {
        let dir = std::env::temp_dir().join(format!("nac-emu-emmc-check-{}", std::process::id()));
        let emmc = Emmc::new(dir.join("emmc.img"), "datastore.tar");
        assert_eq!(emmc.unusable().unwrap(), None, "no image yet");

        create_image(&emmc.image, Emmc::DEFAULT_SIZE).unwrap();
        assert_eq!(emmc.unusable().unwrap(), None, "blank");
        let table = Table::for_disk(Emmc::DEFAULT_SIZE).unwrap();
        write_first_sector(&emmc.image, &table.mbr());
        assert_eq!(emmc.unusable().unwrap(), None, "partitioned as the guest does");

        // An earlier emulator's image: 1 GiB, too small for today's partitions.
        emmc.reset().unwrap();
        create_image(&emmc.image, 1 << 30).unwrap();
        assert!(matches!(emmc.unusable().unwrap(), Some(EmmcError::TooSmall { .. })));

        // Large enough, but partitioned otherwise.
        emmc.reset().unwrap();
        create_image(&emmc.image, Emmc::DEFAULT_SIZE).unwrap();
        write_first_sector(&emmc.image, &Table::for_disk(4 << 30).unwrap().mbr());
        assert_eq!(emmc.unusable().unwrap(), Some(EmmcError::OtherTable));

        emmc.reset().unwrap();
        assert!(!emmc.image.exists());
        emmc.reset().unwrap();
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
