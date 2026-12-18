//! The emulated NAND: a virtual disk holding an image of the unit's chip (see
//! [`nac_image::nand`]), presented by the guest kernel's `nac-nand` driver with the unit's
//! partitions, in the unit's order: `nba` (`mtd0`, the firmware's raw partition), `oops` and
//! `ubi`. The driver writes every erase and program through to the disk before it completes,
//! as on real flash.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use nac_image::flash::{EC_HEADER_SIZE, Eraseblock, Geometry};
use nac_image::nand::Chip;

/// The driver's parameter naming its disk and geometry.
const MEDIUM_PARAMETER: &str = "/sys/module/nac_nand/parameters/medium";

/// The partition the firmware's block manager (NBA) runs on, which it opens as `/dev/mtd0`.
const RAW_PARTITION: &str = "nba";
/// Its device, the first: [`Partitions::attach`] checks that it is.
pub const RAW_DEVICE: &str = "/dev/mtd0";
/// The partition holding UBI.
const UBI_PARTITION: &str = "ubi";

/// The chip the image on `disk` holds, from its descriptor.
pub fn chip(disk: &Path) -> io::Result<Chip> {
    Chip::read_image(&mut File::open(disk)?)?.map_err(invalid)
}

/// An MTD device: the NAND's partitions.
#[derive(Debug, Clone)]
pub struct Mtd {
    pub index: u32,
    pub name: String,
    pub size: u64,
}

/// The NAND's partitions, as the unit has them: the raw partition first.
#[derive(Debug)]
pub struct Partitions(Vec<Mtd>);

impl Partitions {
    /// Has the driver present `disk`, an image of `chip`, and checks its partitions: `mtd0`
    /// must be the raw partition, and one must hold UBI.
    pub fn attach(disk: &Path, chip: Chip) -> io::Result<Self> {
        let disk = disk.to_str().ok_or_else(|| invalid("the NAND disk's path isn't UTF-8"))?;
        fs::write(MEDIUM_PARAMETER, chip.medium_parameter(disk))?;
        let mut partitions = Mtd::all()?;
        partitions.sort_by_key(|mtd| mtd.index);
        let partitions = Self(partitions);
        if partitions.0.first().is_none_or(|mtd| mtd.index != 0 || mtd.name != RAW_PARTITION) {
            return Err(invalid(format!(
                "mtd0 isn't the NAND's {RAW_PARTITION:?} partition ({partitions})"
            )));
        }
        partitions.ubi()?;
        Ok(partitions)
    }

    /// The partition holding UBI.
    pub fn ubi(&self) -> io::Result<&Mtd> {
        self.0
            .iter()
            .find(|mtd| mtd.name == UBI_PARTITION)
            .ok_or_else(|| invalid(format!("the NAND has no {UBI_PARTITION:?} partition ({self})")))
    }
}

/// `mtd0 "nba", mtd1 "oops", …`
impl fmt::Display for Partitions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, mtd) in self.0.iter().enumerate() {
            let separator = if i == 0 { "" } else { ", " };
            write!(f, "{separator}mtd{} {:?}", mtd.index, mtd.name)?;
        }
        Ok(())
    }
}

impl Mtd {
    /// Every MTD device.
    fn all() -> io::Result<Vec<Self>> {
        let mut found = Vec::new();
        for entry in fs::read_dir("/sys/class/mtd")? {
            let dir = entry?.path();
            let Some(index) = dir
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("mtd"))
                .and_then(|n| n.parse().ok())
            else {
                continue; // mtdNro, the read-only twins
            };
            let name = read_trimmed(&dir.join("name"))?;
            found.push(Self { index, name, size: read_number(&dir.join("size"))? });
        }
        Ok(found)
    }

    /// What the partition holds, judged by its first eraseblock that isn't erased (UBI writes
    /// its header to every eraseblock it uses): erased flash or UBI for `geometry`. Anything
    /// else is an error, so UBI is never attached to flash it would misread or reformat.
    pub fn survey(&self, geometry: Geometry) -> io::Result<Eraseblock> {
        let mut device = File::open(format!("/dev/mtd{}", self.index))?;
        let mut head = [0; EC_HEADER_SIZE];
        for start in (0..self.size).step_by(geometry.eraseblock as usize) {
            device.seek(SeekFrom::Start(start))?;
            device.read_exact(&mut head)?;
            match geometry.inspect(&head).map_err(invalid)? {
                Eraseblock::Erased => continue,
                ubi => return Ok(ubi),
            }
        }
        Ok(Eraseblock::Erased)
    }
}

pub(crate) fn read_trimmed(path: &Path) -> io::Result<String> {
    Ok(fs::read_to_string(path)?.trim().to_owned())
}

pub(crate) fn read_number(path: &Path) -> io::Result<u64> {
    read_trimmed(path)?.parse().map_err(|_| invalid(format!("{} is not a number", path.display())))
}

pub(crate) fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}
