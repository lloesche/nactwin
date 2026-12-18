//! The bootloader's exchange data: the images it reads from NBA's volume on the NAND's raw
//! partition before the kernel starts, for user space in `/proc/oip/ssw/shm_access`.
//!
//! On the unit the bootloader leaves them in RAM and names them in the device tree; the
//! emulator's kernel takes them from a file named to its `nac-shm-access` driver (see
//! docs/imageio.md). `nac-init` reads them as the bootloader does, through the `nac-nand`
//! driver's raw access to the partition (pages and OOB, without error correction), before the
//! first reader starts: the DSP's boot reads the hardware info at once.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

use nac_iio::exchange;
use nac_iio::nba::{Flash, Layout, Map, Volume};

use crate::{log, sys};

/// Where the kernel's driver takes the exchange data from.
const EXCHANGE_PARAMETER: &str = "/sys/module/nac_shm_access/parameters/exchange";

/// The raw partition, read without error correction.
struct RawPartition {
    mtd: File,
    layout: Layout,
}

impl Flash for RawPartition {
    type Error = io::Error;

    fn read_page(&mut self, page: u32, data: &mut [u8]) -> io::Result<()> {
        self.mtd.read_exact_at(data, u64::from(page) * self.layout.page as u64)
    }

    fn read_oob(&mut self, page: u32, oob: &mut [u8]) -> io::Result<()> {
        sys::mtd_read_oob(&self.mtd, u64::from(page) * self.layout.page as u64, oob)
    }
}

/// Reads the exchange data's images from `mtd` (the raw partition's device, a chip of `layout`)
/// and hands them to the kernel, by way of the file `scratch`, which it removes again (the
/// driver keeps copies).
pub fn preload(mtd: &Path, layout: Layout, scratch: &Path) -> io::Result<()> {
    let mtd_file = File::open(mtd)?;
    sys::mtd_raw_mode(&mtd_file)?;
    let mut partition = RawPartition { mtd: mtd_file, layout };
    let map = Map::scan(&mut partition, layout, Volume::UNIT)?;
    let images = exchange::read(&mut partition, layout, &map)?;
    if images.is_empty() {
        log!("exchange data: the NAND holds none of its images");
        return Ok(());
    }
    let names: Vec<String> = images.iter().map(|(cached, _)| cached.name()).collect();
    fs::write(scratch, exchange::build(&images))?;
    let handed = fs::write(EXCHANGE_PARAMETER, scratch.as_os_str().as_encoded_bytes());
    let _ = fs::remove_file(scratch);
    handed?;
    log!("exchange data: {}", names.join(", "));
    Ok(())
}
