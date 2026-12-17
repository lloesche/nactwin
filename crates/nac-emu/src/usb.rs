//! The emulated unit's USB host controller.
//!
//! On the unit the i.MX6's USB host ports sit behind Continental's hub driver; the firmware's
//! USB manager (`usbmgr`) watches them through udev and libusb, and USB devices (the telematics
//! box, a phone, a memory stick) attach to them. The emulator's machine has one xHCI controller
//! (QEMU's `qemu-xhci` on PCI, which Linux's `xhci-pci` drives), with its root hub: shared
//! hardware, where every emulated or passed-through USB device is plugged in, on [`BUS`].

/// The controller's bus, for a device's `bus=` property.
pub(crate) const BUS: &str = "usb.0";

/// The QEMU arguments adding the controller.
pub(crate) fn qemu_args() -> [String; 2] {
    ["-device".into(), "qemu-xhci,id=usb".into()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bus_is_the_controllers() {
        let [_, device] = qemu_args();
        let id = device.split(',').find_map(|option| option.strip_prefix("id=")).unwrap();
        assert_eq!(BUS, format!("{id}.0"));
    }
}
