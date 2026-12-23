//! The unit's USB OTG port in the emulator: which of the emulated ports it is, if any, and its cable
//! while the unit is a USB device (wired CarPlay, `docs/usb.md`).

use super::{UNITS, daemon_unit};
use crate::boot::USB_DAEMON_PATH;
use crate::layout::{Attr, Layout};

/// The firmware's unit that starts a media player for each USB device; the iPhone's asks for the
/// role switch.
const DEVICE_MONITOR: &str = "mms-device-monitor.service";
const USB_UNIT: &str = "nac-emu-usb.service";

/// On the unit, a USB device on the OTG port gets the link `/dev/usbotg1`, by the i.MX6's
/// controller it is on; `mms-device-monitor` lets an iPhone switch roles only there. The emulated
/// ports for the host's devices are on the primary xHCI controller, at its pinned PCI slot. The
/// other devices there aren't on the unit's OTG port: hubs, the controller's own among them, and the
/// telematics box, known by its vendor.
///
/// The host installs this rule with the payload where the unit is to have the port (`nac-emu`'s
/// `MachineConfig::usb_otg`). Without it, the firmware never asks an iPhone to switch roles.
pub const OTG_UDEV_RULE: &str = "/etc/udev/rules.d/60-nac-emu-usbotg.rules";
/// The content of [`OTG_UDEV_RULE`].
pub const OTG_LINK: &str = "\
# nac-emu: the primary USB controller's ports for the host's devices stand for the unit's OTG port
ACTION==\"add\", SUBSYSTEM==\"usb\", ENV{DEVTYPE}==\"usb_device\", KERNELS==\"0000:00:18.0\", \
ATTR{bDeviceClass}!=\"09\", ATTR{idVendor}!=\"114f\", SYMLINK+=\"usbotg1\"
";

fn usb_service() -> String {
    daemon_unit(
        "nac-emu USB device role: the unit's gadget, joined to the host",
        &format!("Before={DEVICE_MONITOR}\n"),
        USB_DAEMON_PATH,
    )
}

/// Adds the gadget's cable to `layout`.
pub(super) fn overlay(layout: Layout) -> Layout {
    layout.file(format!("{UNITS}/{USB_UNIT}"), usb_service(), Attr::root(0o644)).symlink(
        format!("{UNITS}/{DEVICE_MONITOR}.wants/{USB_UNIT}"),
        format!("/{UNITS}/{USB_UNIT}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_otg_rule_is_one_line_for_udev() {
        let rules: Vec<_> = OTG_LINK.lines().filter(|line| !line.starts_with('#')).collect();
        assert_eq!(rules.len(), 1, "udev takes each line as a rule of its own");
    }

    #[test]
    fn the_gadgets_cable_is_there_before_a_player_can_switch_roles() {
        let unit = usb_service();
        assert!(unit.contains("Before=mms-device-monitor.service\n"));
        assert!(unit.contains("ExecStart=/usr/lib/nac-emu/usbd\n"));
    }
}
