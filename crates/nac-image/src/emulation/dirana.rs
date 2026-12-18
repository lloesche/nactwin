//! The Dirana3, the unit's AM/FM tuners and audio DSP, in the emulator: `nac-diranad` hosts the
//! chip on I2C bus 2 and drives its handshake line.
//!
//! On the unit the chip is there from power-on, and the firmware's `avDiranaBoot` (started by
//! the initramfs, before systemd) boots it. At power-on the daemon raises the chip's handshake
//! line, which the boot program reads first; the daemon itself starts as early as systemd can
//! start it: until it hosts the bus, the boot program's transfers fail as on a unit whose chip
//! doesn't answer yet, and the boot program tries again.

use super::{UNITS, daemon_unit};
use crate::boot::{DIRANA_DAEMON_PATH, POWER_ON_DIR};
use crate::layout::{Attr, Layout};

const DIRANA_UNIT: &str = "nac-emu-dirana.service";

/// The units that use the chip: the AM/FM core and the audio manager.
const USERS: [&str; 2] = ["brs-amfmcore.service", "media-audiomanager.service"];

/// The early boot's target, which every service of the firmware comes after.
const SYSINIT: &str = "sysinit.target";

/// `nac-diranad` reports ready once it hosts the bus.
fn dirana_service() -> String {
    daemon_unit(
        "nac-emu Dirana3 (AM/FM tuners, audio DSP) on I2C bus 2",
        &format!("Before={}\n", USERS.join(" ")),
        DIRANA_DAEMON_PATH,
    )
}

/// The chip at power-on: its handshake line high.
fn power_on() -> String {
    format!("#!/bin/sh\nexec {DIRANA_DAEMON_PATH} power-on\n")
}

/// Adds the chip's changes to `layout`.
pub(super) fn overlay(layout: Layout) -> Layout {
    let file = Attr::root(0o644);
    layout
        .file(format!("{UNITS}/{DIRANA_UNIT}"), dirana_service(), file)
        .file(
            format!("{}/50-dirana", POWER_ON_DIR.trim_start_matches('/')),
            power_on(),
            Attr::root(0o755),
        )
        .symlink(
            format!("{UNITS}/{SYSINIT}.wants/{DIRANA_UNIT}"),
            format!("/{UNITS}/{DIRANA_UNIT}"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chip_is_on_its_bus_before_its_users() {
        let unit = dirana_service();
        assert!(unit.contains("Before=brs-amfmcore.service media-audiomanager.service\n"));
        assert!(unit.contains("Type=notify\nExecStart=/usr/lib/nac-emu/diranad\n"));
        assert!(unit.contains("DefaultDependencies=no\n"));
        assert_eq!(power_on(), "#!/bin/sh\nexec /usr/lib/nac-emu/diranad power-on\n");
    }
}
