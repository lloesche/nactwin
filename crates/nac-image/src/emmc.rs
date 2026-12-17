//! The emulated eMMC: its partition table and what each partition holds.
//!
//! Besides its raw NAND, the unit has an eMMC, `/dev/mmcblk1`, for bulky data: partition 1 is
//! raw storage that only the image I/O service reads (`ssw-imageio-starter`; see the firmware's
//! udev rule `11-restrict.rules`), partition 2 the read-only datastore (HMI resources, radio
//! logos, speech and map data) and partition 3 the read-write one. The firmware's
//! `early-init-emmc.sh` mounts the two datastores by device name, both as ext4:
//! `/dev/mmcblk1p2` read-only at `/mnt/mmc_ovip`, `/dev/mmcblk1p3` (after `fsck.ext4 -y`)
//! read-write at `/mnt/mmc_ovip_rw`.
//!
//! The emulated eMMC is a disk image that starts blank, as every byte of a new eMMC reads zero.
//! [`Table::for_disk`] is the partition table `nac-init` gives it; the sizes are the emulator's
//! (the unit's aren't known), with the read-write datastore taking whatever the disk has left,
//! up to [`MAX_FILESYSTEM`].
//! [`Table::inspect`] tells a blank disk from one with this table and refuses anything else, so
//! a disk is never repartitioned over data it holds.

use std::fmt;

/// Bytes per sector, the unit of the partition table.
pub const SECTOR: u64 = 512;

/// Partitions start and end on MiB boundaries, as partitioning tools align them.
const ALIGNMENT: u64 = 1 << 20;

/// The largest filesystem partition: the firmware's only `mke2fs`, BusyBox's, is built without
/// large file support and fails on a device of 2 GiB or more.
pub const MAX_FILESYSTEM: u64 = (2 << 30) - ALIGNMENT;

/// The unit's kernel name of the eMMC; its partitions are `mmcblk1p<n>`.
pub const DEVICE: &str = "mmcblk1";

/// What a partition holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// Raw storage without a filesystem; left empty.
    Raw,
    /// An ext filesystem that the firmware mounts at `mount_point` itself.
    Filesystem { mount_point: &'static str, read_only: bool },
}

/// A partition of the eMMC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Partition {
    /// The partition number: the firmware opens `/dev/mmcblk1p<number>`.
    pub number: u32,
    /// Its size in bytes (a multiple of a MiB), or `None` for the rest of the disk.
    pub size: Option<u64>,
    pub content: Content,
}

impl Partition {
    /// Raw storage of the image I/O service.
    pub const IMAGE_IO: Partition =
        Partition { number: 1, size: Some(16 << 20), content: Content::Raw };

    /// The read-only datastore, filled by the update (see [`crate::datastore`]). Sized for the
    /// datastore the emulator installs, 1.5 GiB (1.2 GB of it speech data), with room to spare.
    pub const DATASTORE: Partition = Partition {
        number: 2,
        size: Some(1920 << 20),
        content: Content::Filesystem { mount_point: "/mnt/mmc_ovip", read_only: true },
    };

    /// The read-write datastore: navigation user data, contacts, crash reports.
    pub const DATASTORE_RW: Partition = Partition {
        number: 3,
        size: None,
        content: Content::Filesystem { mount_point: "/mnt/mmc_ovip_rw", read_only: false },
    };

    /// All partitions, in disk order.
    pub const ALL: [Partition; 3] = [Self::IMAGE_IO, Self::DATASTORE, Self::DATASTORE_RW];

    /// The firmware's device name, e.g. `mmcblk1p2`.
    pub fn device_name(&self) -> String {
        format!("{DEVICE}p{}", self.number)
    }

    /// Where the firmware mounts it, if it holds a filesystem.
    pub fn mount_point(&self) -> Option<&'static str> {
        match self.content {
            Content::Raw => None,
            Content::Filesystem { mount_point, .. } => Some(mount_point),
        }
    }

    /// Whether the firmware mounts it read-only: its content is the update's alone.
    pub fn read_only(&self) -> bool {
        matches!(self.content, Content::Filesystem { read_only: true, .. })
    }

    /// Its mount point relative to the unit's root (`mnt/mmc_ovip`), where an archive of the
    /// unit's files puts its entries.
    pub fn root(&self) -> Option<&'static str> {
        self.mount_point().map(|mount_point| mount_point.trim_start_matches('/'))
    }

    /// The MBR partition type: Linux, or non-filesystem data.
    fn type_id(&self) -> u8 {
        match self.content {
            Content::Raw => 0xDA,
            Content::Filesystem { .. } => 0x83,
        }
    }
}

/// Where a partition lies, in sectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub start: u64,
    pub sectors: u64,
}

impl Extent {
    pub fn offset(&self) -> u64 {
        self.start * SECTOR
    }

    pub fn bytes(&self) -> u64 {
        self.sectors * SECTOR
    }
}

/// What the first sector of the eMMC holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// Zeros: a blank eMMC.
    Blank,
    /// This partition table.
    Partitioned,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EmmcError {
    #[error("an eMMC of {size} bytes is too small: its partitions need at least {needed}")]
    TooSmall { size: u64, needed: u64 },
    #[error("the eMMC holds another partition table")]
    OtherTable,
}

/// The eMMC's partition table for a disk of a given size: [`Partition::ALL`] one after the
/// other from the first MiB, the last one taking the rest of the disk (whole MiBs) up to
/// [`MAX_FILESYSTEM`]; what lies beyond is left unused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    entries: Vec<(Partition, Extent)>,
}

impl Table {
    /// The least the partition taking the rest of the disk must get.
    const MIN_REST: u64 = 64 << 20;

    pub fn for_disk(size: u64) -> Result<Self, EmmcError> {
        let fixed: u64 = Partition::ALL.iter().filter_map(|p| p.size).sum();
        let needed = ALIGNMENT + fixed + Self::MIN_REST;
        let usable_end = size / ALIGNMENT * ALIGNMENT;
        if usable_end < needed {
            return Err(EmmcError::TooSmall { size, needed });
        }
        let mut start = ALIGNMENT;
        let entries = Partition::ALL
            .iter()
            .map(|&partition| {
                let bytes =
                    partition.size.unwrap_or((usable_end - fixed - ALIGNMENT).min(MAX_FILESYSTEM));
                let extent = Extent { start: start / SECTOR, sectors: bytes / SECTOR };
                start += bytes;
                (partition, extent)
            })
            .collect();
        Ok(Self { entries })
    }

    pub fn partitions(&self) -> impl Iterator<Item = (Partition, Extent)> + '_ {
        self.entries.iter().copied()
    }

    /// The extent of partition `partition`.
    pub fn extent(&self, partition: Partition) -> Extent {
        self.partitions()
            .find(|(p, _)| *p == partition)
            .map(|(_, extent)| extent)
            .expect("every partition is in the table")
    }

    /// The master boot record holding the table: partition entries addressed by LBA only (the
    /// CHS fields mark that), no boot code.
    pub fn mbr(&self) -> [u8; SECTOR as usize] {
        const LBA_ONLY: [u8; 3] = [0xFE, 0xFF, 0xFF];
        let mut mbr = [0; SECTOR as usize];
        for (i, (partition, extent)) in self.entries.iter().enumerate() {
            let entry = &mut mbr[446 + 16 * i..446 + 16 * (i + 1)];
            entry[1..4].copy_from_slice(&LBA_ONLY);
            entry[4] = partition.type_id();
            entry[5..8].copy_from_slice(&LBA_ONLY);
            entry[8..12].copy_from_slice(&lba(extent.start).to_le_bytes());
            entry[12..16].copy_from_slice(&lba(extent.sectors).to_le_bytes());
        }
        mbr[510..].copy_from_slice(&[0x55, 0xAA]);
        mbr
    }

    /// What the eMMC's first sector holds: nothing yet, or this table. Anything else is an
    /// error.
    pub fn inspect(&self, first_sector: &[u8]) -> Result<Found, EmmcError> {
        if first_sector.len() == SECTOR as usize && first_sector.iter().all(|&byte| byte == 0) {
            Ok(Found::Blank)
        } else if first_sector == self.mbr() {
            Ok(Found::Partitioned)
        } else {
            Err(EmmcError::OtherTable)
        }
    }
}

impl fmt::Display for Table {
    /// One line per partition, e.g. `p2 1920 MiB at 17 MiB`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (partition, extent)) in self.entries.iter().enumerate() {
            let separator = if i == 0 { "" } else { ", " };
            write!(
                f,
                "{separator}p{} {} MiB at {} MiB",
                partition.number,
                extent.bytes() >> 20,
                extent.offset() >> 20
            )?;
        }
        Ok(())
    }
}

/// A sector number as the MBR stores it; disks of 2 TiB and more don't occur here.
fn lba(sectors: u64) -> u32 {
    u32::try_from(sectors).expect("the eMMC is smaller than 2 TiB")
}

/// Bytes from the start of a partition that [`holds_ext_filesystem`] needs.
pub const EXT_SUPERBLOCK_END: usize = 2048;

/// Whether a partition holds an ext2/3/4 filesystem, from its first [`EXT_SUPERBLOCK_END`]
/// bytes: the superblock starts at byte 1024 and has its magic `0xEF53` at offset 56.
pub fn holds_ext_filesystem(head: &[u8]) -> bool {
    head.get(1080..1082) == Some(&[0x53, 0xEF])
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn partitions_follow_each_other_and_the_last_takes_the_rest() {
        let table = Table::for_disk(3 * GIB).unwrap();
        let extents: Vec<_> = table.partitions().map(|(p, e)| (p.number, e)).collect();
        let mib = |n: u64| n * (1 << 20) / SECTOR;
        assert_eq!(
            extents,
            [
                (1, Extent { start: mib(1), sectors: mib(16) }),
                (2, Extent { start: mib(17), sectors: mib(1920) }),
                (3, Extent { start: mib(1937), sectors: mib(3072 - 1937) }),
            ]
        );
        assert_eq!(table.extent(Partition::DATASTORE).offset(), 17 << 20);
        assert_eq!(
            table.to_string(),
            "p1 16 MiB at 1 MiB, p2 1920 MiB at 17 MiB, p3 1135 MiB at 1937 MiB"
        );
    }

    #[test]
    fn a_partial_mib_at_the_end_is_left_unused() {
        let table = Table::for_disk(3 * GIB + 1000).unwrap();
        assert_eq!(table, Table::for_disk(3 * GIB).unwrap());
    }

    #[test]
    fn filesystems_stay_below_2_gib() {
        let table = Table::for_disk(16 * GIB).unwrap();
        assert_eq!(table.extent(Partition::DATASTORE_RW).bytes(), MAX_FILESYSTEM);
        for partition in Partition::ALL.iter().filter(|p| p.mount_point().is_some()) {
            assert!(table.extent(*partition).bytes() < 2 * GIB, "{partition:?}");
        }
    }

    #[test]
    fn a_small_disk_is_refused() {
        let needed = (1 + 16 + 1920 + 64) << 20;
        assert_eq!(
            Table::for_disk(needed).unwrap().extent(Partition::DATASTORE_RW).bytes(),
            64 << 20
        );
        assert_eq!(
            Table::for_disk(needed - 1),
            Err(EmmcError::TooSmall { size: needed - 1, needed })
        );
    }

    #[test]
    fn the_mbr_lists_the_partitions_by_lba() {
        let mbr = Table::for_disk(3 * GIB).unwrap().mbr();
        assert_eq!(mbr[510..], [0x55, 0xAA]);
        let entry = |i: usize| &mbr[446 + 16 * i..446 + 16 * (i + 1)];
        let le32 = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().unwrap());
        assert_eq!(entry(0)[4], 0xDA, "raw data");
        assert_eq!(entry(1)[4], 0x83, "Linux");
        assert_eq!((le32(&entry(1)[8..12]), le32(&entry(1)[12..16])), (17 * 2048, 1920 * 2048));
        assert_eq!(entry(3), [0; 16], "no fourth partition");
        assert!(mbr[..446].iter().all(|&byte| byte == 0), "no boot code");
    }

    #[test]
    fn tells_a_blank_disk_from_its_table_and_refuses_others() {
        let table = Table::for_disk(3 * GIB).unwrap();
        assert_eq!(table.inspect(&[0; 512]), Ok(Found::Blank));
        assert_eq!(table.inspect(&table.mbr()), Ok(Found::Partitioned));
        let larger = Table::for_disk(4 * GIB).unwrap();
        assert_eq!(table.inspect(&larger.mbr()), Err(EmmcError::OtherTable));
        assert_eq!(table.inspect(&[0; 16]), Err(EmmcError::OtherTable), "a short read");
    }

    #[test]
    fn device_names_and_mount_points_are_the_firmwares() {
        assert_eq!(Partition::DATASTORE.device_name(), "mmcblk1p2");
        assert_eq!(Partition::DATASTORE.mount_point(), Some("/mnt/mmc_ovip"));
        assert_eq!(Partition::DATASTORE_RW.mount_point(), Some("/mnt/mmc_ovip_rw"));
        assert_eq!(Partition::IMAGE_IO.mount_point(), None);
        assert_eq!(Partition::DATASTORE.root(), Some("mnt/mmc_ovip"));
        assert!(Partition::DATASTORE.read_only() && !Partition::DATASTORE_RW.read_only());
    }

    #[test]
    fn recognises_an_ext_superblock() {
        let mut head = vec![0; EXT_SUPERBLOCK_END];
        assert!(!holds_ext_filesystem(&head));
        head[1080..1082].copy_from_slice(&0xEF53u16.to_le_bytes());
        assert!(holds_ext_filesystem(&head));
        assert!(!holds_ext_filesystem(&head[..1081]));
    }
}
