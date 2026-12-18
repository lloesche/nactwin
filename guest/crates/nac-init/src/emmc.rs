//! The emulated eMMC: an MMC device the kernel names `mmcblk1`, as on the unit (see
//! `nac_image::emmc`). It starts blank, and the update system partitions and fills it.

use std::path::Path;

use nac_image::emmc;

/// Whether the machine has an eMMC. The kernel has probed every device before it runs init.
pub fn present() -> bool {
    Path::new("/sys/block").join(emmc::DEVICE).exists()
}
