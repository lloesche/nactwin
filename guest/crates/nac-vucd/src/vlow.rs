//! The vehicle's supply as the head unit's low-voltage detector sees it.
//!
//! On the unit, a supply monitor signals undervoltage to the firmware's `/dev/vlow` driver on
//! GPIOs. In the emulator the device is the guest kernel's `vlow_handler` driver (see
//! `emu/kernel/nac-vlow.patch`), whose line is its `supply` attribute; the host reports the
//! vehicle's supply over the VUC link (`supply low`, `supply normal`), and this module sets the
//! line. The detector is no part of the VUC: the link only carries the vehicle's state.

use std::fs;
use std::io;

/// The detector's line: `low` or `normal`.
const SUPPLY: &str = "/sys/class/misc/vlow/supply";

/// Sets the detector's line.
pub fn set_supply(low: bool) -> io::Result<()> {
    fs::write(SUPPLY, if low { "low" } else { "normal" })
}
