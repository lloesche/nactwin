//! The emulated unit's USB host controllers and onboard USB hub wiring.
//!
//! On the Wave 2 head unit the i.MX6's third USB bus connects to a Microchip USB4604 compound
//! hub, which presents two USB functions on Bus 3:
//!
//! - the four-port USB 2.0 hub (`0x0424:0x4604`, Bus 3, device address 2), whose downstream ports
//!   serve the external USB sockets and the telematics box;
//! - its integrated Hub Feature Controller (`0x0424:0x2530`, Bus 3, device address 3), queried by
//!   `SensorFramework`'s USB plug-in (`libUsbPlugIn`) for telematics box VBUS and over-current
//!   status registers.
//!
//! The emulator's machine attaches two PCI xHCI controllers (`qemu-xhci`, driven by Linux's
//! `xhci-pci`) at pinned PCI slots [`PRIMARY_PCI_ADDR`] (`0x18`) and [`ONBOARD_PCI_ADDR`] (`0x19`)
//! so Linux always probes the primary controller before the onboard-hub controller regardless of
//! optional PCI devices:
//!
//! - primary controller [`BUS`] (`id=usb,p2=5,p3=4,addr=0x18`): Bus 1 (USB 2.0, five ports) and
//!   Bus 2 (SuperSpeed USB 3.0, four ports). Port 1 ([`ATB_PORT`]) carries the telematics box
//!   ([`crate::atb`]) when present; the remaining four USB 2.0 and four USB 3.0 ports serve
//!   physical host USB passthrough via QMP (`nac-usb`).
//! - onboard-hub controller (`id=usb-onboard,p2=2,p3=1,addr=0x19`): Bus 3 (USB 2.0, two ports)
//!   carrying the USB4604 hub on port 1 (Bus 3, device address 2) and its Hub Feature Controller
//!   on port 2 (Bus 3, device address 3), plus one unused USB 3.0 root port on Bus 4 so Linux's
//!   xHCI hub driver does not log a zero-port configuration error.

use nac_usb_hub::HubLinks;

/// The primary controller's bus, for a device's `bus=` property (ATB and host USB passthrough).
pub const BUS: &str = "usb.0";

/// Dedicated controller's bus carrying the onboard USB4604 hub and its HFC (Linux Bus 3).
const ONBOARD_BUS: &str = "usb-onboard.0";

/// Pinned PCI slot of the primary xHCI controller (probed first → Bus 1 USB 2.0, Bus 2 USB 3.0).
/// Kept above auto-assigned PCI devices and below q35's conventional ICH9 slots (`0x1c`–`0x1f`) so
/// the two USB controllers never collide or reorder.
const PRIMARY_PCI_ADDR: &str = "0x18";

/// Pinned PCI slot of the onboard-hub xHCI controller (probed second → Bus 3 USB 2.0, Bus 4 USB
/// 3.0).
const ONBOARD_PCI_ADDR: &str = "0x19";

/// Root-hub port on [`ONBOARD_BUS`] carrying the USB4604 hub (`0x0424:0x4604`, Bus 3 dev 2).
const HUB_PORT: u8 = 1;

/// Root-hub port on [`ONBOARD_BUS`] carrying the USB4604 HFC (`0x0424:0x2530`, Bus 3 dev 3).
const HFC_PORT: u8 = 2;

/// Root-hub port on [`BUS`] reserved for the emulated telematics box (`nac-atb`).
pub(crate) const ATB_PORT: u8 = 1;

/// The QEMU arguments adding both pinned xHCI controllers and attaching the emulated USB4604 hub
/// on [`ONBOARD_BUS`] port [`HUB_PORT`] (Bus 3 dev 2) and its HFC on port [`HFC_PORT`] (Bus 3
/// dev 3).
pub(crate) fn qemu_args(links: HubLinks) -> [String; 12] {
    [
        "-device".into(),
        format!("qemu-xhci,id=usb,p2=5,p3=4,addr={PRIMARY_PCI_ADDR}"),
        "-device".into(),
        format!("qemu-xhci,id=usb-onboard,p2=2,p3=1,addr={ONBOARD_PCI_ADDR}"),
        "-chardev".into(),
        format!("socket,id=usb-hub,host=127.0.0.1,port={},server=on,wait=off", links.hub.port()),
        "-device".into(),
        format!("usb-redir,chardev=usb-hub,bus={ONBOARD_BUS},port={HUB_PORT},id=usb-hub"),
        "-chardev".into(),
        format!(
            "socket,id=usb-hub-hfc,host=127.0.0.1,port={},server=on,wait=off",
            links.hfc.port()
        ),
        "-device".into(),
        format!("usb-redir,chardev=usb-hub-hfc,bus={ONBOARD_BUS},port={HFC_PORT},id=usb-hub-hfc"),
    ]
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use super::*;

    #[test]
    fn emits_both_pinned_controllers_and_onboard_hub_plus_hfc_on_bus_three() {
        let links = HubLinks {
            hub: SocketAddr::from((Ipv4Addr::LOCALHOST, 4612)),
            hfc: SocketAddr::from((Ipv4Addr::LOCALHOST, 4613)),
        };
        let args = qemu_args(links);
        let id = args[1].split(',').find_map(|option| option.strip_prefix("id=")).unwrap();
        assert_eq!(BUS, format!("{id}.0"));
        assert_eq!(
            args,
            [
                "-device",
                "qemu-xhci,id=usb,p2=5,p3=4,addr=0x18",
                "-device",
                "qemu-xhci,id=usb-onboard,p2=2,p3=1,addr=0x19",
                "-chardev",
                "socket,id=usb-hub,host=127.0.0.1,port=4612,server=on,wait=off",
                "-device",
                "usb-redir,chardev=usb-hub,bus=usb-onboard.0,port=1,id=usb-hub",
                "-chardev",
                "socket,id=usb-hub-hfc,host=127.0.0.1,port=4613,server=on,wait=off",
                "-device",
                "usb-redir,chardev=usb-hub-hfc,bus=usb-onboard.0,port=2,id=usb-hub-hfc",
            ]
        );
    }
}
