//! The map image, where the machine has maps (see `nac_image::maps`): checked and named here,
//! before the firmware starts, so the emulation overlay's service finds it and mounts it over
//! the datastore's navigation folder once the firmware has mounted the datastore.

use std::error::Error;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::symlink;
use std::path::Path;

use nac_image::boot::MAPS_DISK_SERIAL;
use nac_image::ext2::{SUPERBLOCK_END, is_superblock};
use nac_image::maps;

use crate::disk::find_optional;
use crate::emmc;
use crate::log;

/// Checks the map image, which must hold a filesystem and come with the eMMC whose datastore it
/// belongs to, and names its disk `/dev/nac-maps`. Without one the unit has no maps.
pub fn prepare() -> Result<(), Box<dyn Error>> {
    let Some(disk) = find_optional(MAPS_DISK_SERIAL)? else {
        log!("no map image: the unit has no maps");
        return Ok(());
    };
    if !emmc::present() {
        return Err(format!("the map image {} comes without an eMMC", disk.display()).into());
    }
    let mut head = vec![0; SUPERBLOCK_END];
    File::open(&disk)?.read_exact(&mut head)?;
    if !is_superblock(&head) {
        return Err(format!("the map image {} holds no ext filesystem", disk.display()).into());
    }
    let name = disk.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    symlink(name, Path::new("/dev").join(maps::DEVICE_NAME))?;
    log!("maps: {} goes over {}", disk.display(), maps::mount_point());
    Ok(())
}
