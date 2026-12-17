//! The touchscreen's LVDS back-channel in the emulator: `nac-lvdsd` stands in for the kernel
//! module `lvds_ts.ko`, which the unit loads before systemd starts (`early-init.sh` runs the
//! module loader), so its users find `/dev/lvds_ts` and the touch input devices from the start.

use super::UNITS;
use crate::boot::LVDS_DAEMON_PATH;
use crate::layout::{Attr, Layout};

const LVDS_UNIT: &str = "nac-emu-lvds.service";

/// The units that use the back-channel: the lifecycle manager (display on and off), the
/// compositor (the touch input devices, which it opens once, at its start) and the display
/// manager (`/dev/lvds_ts`).
const USERS: [&str; 3] =
    ["node-state-manager.service", "wayland.service", "ovip-core-ssw-display-manager.service"];

/// `nac-lvdsd` reports ready once `/dev/lvds_ts` and the input devices exist and udev has
/// linked the input devices by name (`60-persistent-touchscreen.rules`): it runs after udev
/// and before every user, needing nothing else.
fn lvds_service() -> String {
    let users = USERS.join(" ");
    format!(
        "\
[Unit]
Description=nac-emu LVDS back-channel: /dev/lvds_ts and the touch input devices
DefaultDependencies=no
After=systemd-udevd.service
Before={users}
[Service]
Type=notify
ExecStart={LVDS_DAEMON_PATH}
"
    )
}

/// The firmware's `12-restrict-ovip.rules` gives the driver's misc device to the display
/// manager's group; the emulated device is a CUSE device, of another subsystem.
const UDEV_RULE: &str = "etc/udev/rules.d/60-nac-emu-lvds.rules";
const PERMISSIONS: &str = "\
# nac-emu: /dev/lvds_ts as the firmware's rule for the driver's misc device has it
SUBSYSTEM==\"cuse\", KERNEL==\"lvds_ts\", GROUP=\"stdOVIP\", MODE=\"0660\"
";

/// Adds the back-channel's changes to `layout`.
pub(super) fn overlay(mut layout: Layout) -> Layout {
    let file = Attr::root(0o644);
    layout = layout.file(format!("{UNITS}/{LVDS_UNIT}"), lvds_service(), file.clone()).file(
        UDEV_RULE,
        PERMISSIONS,
        file,
    );
    for user in USERS {
        layout = layout
            .symlink(format!("{UNITS}/{user}.wants/{LVDS_UNIT}"), format!("/{UNITS}/{LVDS_UNIT}"));
    }
    layout
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_back_channel_is_ready_before_its_users() {
        let unit = lvds_service();
        assert!(unit.contains(
            "Before=node-state-manager.service wayland.service \
             ovip-core-ssw-display-manager.service\n"
        ));
        assert!(unit.contains("After=systemd-udevd.service\n"));
        assert!(unit.contains("Type=notify\nExecStart=/usr/lib/nac-emu/lvdsd\n"));
    }
}
