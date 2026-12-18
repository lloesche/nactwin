//! The UBI volumes on the emulated NAND: the unit's, under the ids its firmware uses, and the
//! emulator's own. This is the one definition of the volume layout; `nac-init` creates the
//! volumes from it, and the NAND's size is checked against [`required`].
//!
//! The unit's UBI holds two root filesystems, each the image the update installs (with
//! `INSTALL_LARGE_NBX`), and the bootloader picks one with `root=` on the kernel's command line:
//!
//! - [`PRODUCTION_ROOT`], `ubi0_51`: the production system (`rootfs.fsn`, image `0x633`), booted
//!   normally. The update's package stage mounts it, from the update system, as "the
//!   production rootfs" (`update_group_with_new_persistency.sh`);
//! - [`TEST_SOFTWARE_ROOT`], `ubi0_50`: the factory's test software (`tsw.fsn`, image `0x632`),
//!   booted only in the forced test software mode.
//!
//! The update system itself, which installs updates, runs from its kernel's initramfs and has
//! no volume. Beside the root filesystems are the two writable partitions (see
//! [`Partition`]) and, for the emulator only, the writable layer the production system runs
//! under ([`OVERLAY`]).

use crate::partitions::Partition;

/// What decides a volume's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// Fixed, in bytes.
    Bytes(u64),
    /// The size of the root filesystem image it holds.
    OfImage,
}

/// A UBI volume of the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Volume {
    /// The volume id: the firmware names it `/dev/ubi0_<id>`.
    pub id: u32,
    pub name: &'static str,
    pub size: Size,
}

impl Volume {
    /// The device the firmware mounts it from, `/dev/ubi0_<id>`.
    pub fn device(&self) -> String {
        format!("/dev/ubi0_{}", self.id)
    }
}

/// The production system's root filesystem.
pub const PRODUCTION_ROOT: Volume = Volume { id: 51, name: "rootfs", size: Size::OfImage };

/// The factory test software's root filesystem.
pub const TEST_SOFTWARE_ROOT: Volume = Volume { id: 50, name: "tsw", size: Size::OfImage };

/// The emulator's writable layer of the production system: the overlayfs' `upper/` and
/// `work/`, and `nac-init`'s records of what it installed (root filesystem images, the
/// emulation overlay) and of an update not yet completed.
pub const OVERLAY: Volume = Volume { id: 1, name: "overlay", size: Size::Bytes(256 << 20) };

/// The persistence (see [`Partition::PERSIST`]).
pub const PERSIST: Volume = partition(Partition::PERSIST, 64 << 20);

/// The system state (see [`Partition::RW_DATA`]).
pub const RW_DATA: Volume = partition(Partition::RW_DATA, 128 << 20);

/// Every volume, in the order `nac-init` creates them.
pub const ALL: [Volume; 5] = [OVERLAY, PERSIST, RW_DATA, TEST_SOFTWARE_ROOT, PRODUCTION_ROOT];

const fn partition(partition: Partition, bytes: u64) -> Volume {
    Volume { id: partition.volume_id, name: partition.name, size: Size::Bytes(bytes) }
}

/// Whether `id` is a volume of the layout; others are left over from an earlier one.
pub fn is_defined(id: u32) -> bool {
    ALL.iter().any(|volume| volume.id == id)
}

/// Bytes the layout needs, given the sizes of the root filesystem images.
pub fn required(production_image: u64, test_software_image: u64) -> u64 {
    ALL.iter()
        .map(|volume| match (volume.size, volume.id) {
            (Size::Bytes(bytes), _) => bytes,
            (Size::OfImage, id) if id == PRODUCTION_ROOT.id => production_image,
            (Size::OfImage, _) => test_software_image,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_root_filesystems_are_where_the_bootloader_looks() {
        assert_eq!(PRODUCTION_ROOT.device(), "/dev/ubi0_51");
        assert_eq!(TEST_SOFTWARE_ROOT.device(), "/dev/ubi0_50");
        assert_eq!(PERSIST.device(), "/dev/ubi0_17");
        assert_eq!(RW_DATA.device(), "/dev/ubi0_60");
    }

    #[test]
    fn ids_and_names_are_unique() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert!(a.id != b.id && a.name != b.name, "{a:?} {b:?}");
            }
        }
        assert!(is_defined(51) && !is_defined(0));
    }

    #[test]
    fn the_unit_images_fit_its_ubi_partition() {
        // Firmware 21.08.90.52's images; UBI on the unit's 992 MiB partition leaves 940 MiB.
        let needed = required(374_325_248, 41_140_224);
        assert_eq!(needed >> 20, 844);
        assert!(needed < 940 << 20);
    }
}
