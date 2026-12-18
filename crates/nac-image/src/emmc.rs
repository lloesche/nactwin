//! The emulated eMMC.
//!
//! Besides its raw NAND, the unit has an eMMC, `/dev/mmcblk1`, for bulky data. A new one is
//! blank; the update system partitions and formats it (`oip-ssw-pers-mmc-part.sh` with
//! `sgdisk`, then `oip-ssw-pers-mmc-part-fs.sh`) and the update then installs the datastore
//! onto it (see [`crate::update`]). The script lays out a GPT by the eMMC's size, for an 8, 16
//! or 32 GB part:
//!
//! | Partition | Name | Holds | 16 GB layout (sectors) |
//! |---|---|---|---|
//! | 1 | `ImageIO` | raw storage of the image I/O service | 2048–264191 |
//! | 2 | `ReadOnly` | ext4, the read-only datastore (HMI resources, radio logos, speech and map data), at `/mnt/mmc_ovip` | 264192–28817407 |
//! | 3 | `ReadWrite` | ext4, the read-write datastore (navigation user data, contacts, crash reports), at `/mnt/mmc_ovip_rw` | 28817408–30539741 |
//!
//! The production system's `early-init-emmc.sh` mounts the two datastores by device name,
//! `/dev/mmcblk1p2` read-only and `/dev/mmcblk1p3` read-write.
//!
//! The emulated eMMC is an MMC device, as the unit's, on the second of two SD host controllers
//! (the unit's first serves its SD card slot), so the kernel names it `mmcblk1` and the
//! firmware's own udev rule (`30-imageio-emmc.rules`, which takes an MMC device for the eMMC)
//! gives it its names. Its disk image starts blank, as every byte of a new eMMC reads zero, and
//! has [`UNIT_SIZE`]: the 16 GB part, as the unit has room for a map update's 10.5 GB of maps
//! next to the datastore's 1.6 GB in its read-only datastore, which the 8 GB layout's 4.4 GiB
//! haven't.

/// Bytes per sector, the unit of the partition table.
pub const SECTOR: u64 = 512;

/// The emulated eMMC's size: a 16 GB part's sectors (more than the update's script's threshold
/// for the 16 GB layout, 30 000 000, and room for its last partition and the GPT's backup).
pub const UNIT_SIZE: u64 = 30_777_344 * SECTOR;

/// The unit's kernel name of the eMMC; its partitions are `mmcblk1p<n>`.
pub const DEVICE: &str = "mmcblk1";

/// Where the production system mounts the read-only datastore, partition 2.
pub const DATASTORE: &str = "/mnt/mmc_ovip";

/// Why the emulator can't use an eMMC image.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EmmcError {
    #[error(
        "an eMMC image of {0} bytes, not the unit's {UNIT_SIZE}: an image of the emulator's earlier \
         layout, which the update system would partition anew over its contents"
    )]
    OtherSize(u64),
}

/// Checks an eMMC image of `size` bytes: only the unit's size is taken.
pub fn check_size(size: u64) -> Result<(), EmmcError> {
    if size == UNIT_SIZE { Ok(()) } else { Err(EmmcError::OtherSize(size)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_size_takes_the_16_gb_layout() {
        let sectors = UNIT_SIZE / SECTOR;
        assert!(sectors > 30_000_000 && sectors <= 60_000_000);
        // The last partition ends at 30539741; the GPT's backup takes the last 33 sectors.
        assert!(sectors > 30_539_741 + 33);
        assert_eq!(check_size(UNIT_SIZE), Ok(()));
        assert_eq!(check_size(3 << 30), Err(EmmcError::OtherSize(3 << 30)));
    }
}
