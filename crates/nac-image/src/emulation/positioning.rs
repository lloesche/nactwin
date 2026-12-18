//! The positioning hardware in the emulator: the guest kernel's `nac-positioning` drivers give
//! the firmware the receiver's UART and lines, its time pulse and the inertial sensors, as the
//! unit's drivers do from boot; `nac-gnssd` is the GNSS receiver at the wires' far end.
//!
//! The receiver's user is the sensor framework: its GNSS plugin powers the receiver up through
//! the firmware's power handling (`libgph`) and opens the UART at its start, so the receiver is
//! on its wires before that.

use super::UNITS;
use crate::boot::GNSS_DAEMON_PATH;
use crate::layout::{Attr, Layout};

const GNSS_UNIT: &str = "nac-emu-gnss.service";

/// The sensor framework, which loads the GNSS and gyroscope plugins (an early service, without
/// the default dependencies).
const USER: &str = "ovip-core-ssw-sensorframework.service";

/// `nac-gnssd` reports ready once it is on its wires; it needs the kernel's devices only, and
/// starts early, as the sensor framework does.
fn gnss_service() -> String {
    format!(
        "\
[Unit]
Description=nac-emu GNSS receiver on /dev/ttymxc2 and its lines, and the inertial sensors' motion
DefaultDependencies=no
Before={USER}
[Service]
Type=notify
ExecStart={GNSS_DAEMON_PATH}
"
    )
}

/// Adds the positioning hardware's changes to `layout`.
pub(super) fn overlay(layout: Layout) -> Layout {
    layout
        .file(format!("{UNITS}/{GNSS_UNIT}"), gnss_service(), Attr::root(0o644))
        .symlink(format!("{UNITS}/{USER}.wants/{GNSS_UNIT}"), format!("/{UNITS}/{GNSS_UNIT}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_receiver_is_on_its_wires_before_the_sensor_framework() {
        let unit = gnss_service();
        assert!(unit.contains("Before=ovip-core-ssw-sensorframework.service\n"));
        assert!(unit.contains("DefaultDependencies=no\n"));
        assert!(unit.contains("Type=notify\nExecStart=/usr/lib/nac-emu/gnssd\n"));
    }
}
