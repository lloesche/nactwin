//! The Bluetooth and Wi-Fi chip in the emulator: its driver is our `hydra_core` and `unifi_sdio`
//! (and the other modules under the firmware's names, installed with the kernel), which the
//! firmware's own scripts load; they reach the chip on the host through the chip link, a module
//! of ours that stays loaded, which `nac-csrd` joins to the chip's virtio serial port.

use super::{UNITS, hardware_unit};
use crate::boot::{CSR_DAEMON_PATH, CSR_LINK_MODULE_PATH};
use crate::layout::{Attr, Layout};

/// The firmware's unit that powers the chip up and loads its driver.
const POWER_UP: &str = "csr_powerup.service";
const CSR_UNIT: &str = "nac-emu-csr.service";

/// The chip link's module, then `nac-csrd`, which joins it to the chip's port: from early on,
/// needing only devtmpfs, for as long as the machine runs, like the bus the chip sits on. The
/// module stays loaded when the daemon restarts (its load then fails, which is fine).
fn csr_service() -> String {
    hardware_unit(
        "nac-emu Bluetooth and Wi-Fi chip: the driver's link to the chip on the host",
        &format!("Before={POWER_UP}\n"),
        &format!(
            "ExecStartPre=-/sbin/insmod {CSR_LINK_MODULE_PATH}\n\
             ExecStart={CSR_DAEMON_PATH}\n\
             Restart=always\n"
        ),
    )
}

/// Adds the chip's link to `layout`.
pub(super) fn overlay(layout: Layout) -> Layout {
    layout
        .file(format!("{UNITS}/{CSR_UNIT}"), csr_service(), Attr::root(0o644))
        .symlink(format!("{UNITS}/{POWER_UP}.wants/{CSR_UNIT}"), format!("/{UNITS}/{CSR_UNIT}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_link_runs_whenever_the_firmware_powers_the_chip() {
        let unit = csr_service();
        assert!(unit.contains("Before=csr_powerup.service\n"));
        assert!(unit.contains("ControlGroup=cpu:/\nNice=-10\n"));
        assert!(unit.contains(
            "ExecStartPre=-/sbin/insmod /usr/lib/nac-emu/nac_csr_link.ko\n\
             ExecStart=/usr/lib/nac-emu/csrd\nRestart=always\n"
        ));
    }
}
