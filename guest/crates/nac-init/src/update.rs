//! The update system's root, made from its seed (see [`nac_image::update`]).

use std::error::Error;
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

use nac_image::boot::{UPDATE_MEDIUM_DISK_SERIAL, UPDATE_SYSTEM_DISK_SERIAL};

use crate::disk::find_optional;
use crate::log;

/// Fills `root`, an empty tmpfs, with the update system from its seed's disk. The update
/// medium's disk must be there too: the update system mounts it itself.
pub fn unpack_system(root: &Path) -> Result<(), Box<dyn Error>> {
    let (Some(seed), Some(_)) =
        (find_optional(UPDATE_SYSTEM_DISK_SERIAL)?, find_optional(UPDATE_MEDIUM_DISK_SERIAL)?)
    else {
        return Err("an update start, but the machine has no update".into());
    };
    unpack(&seed, root)?;
    log!("update system from {}", seed.display());
    Ok(())
}

/// Unpacks the tar archive on `disk` into `target` with its owners and permissions.
fn unpack(disk: &Path, target: &Path) -> io::Result<()> {
    let mut archive = tar::Archive::new(BufReader::new(File::open(disk)?));
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(true);
    archive.unpack(target)
}
