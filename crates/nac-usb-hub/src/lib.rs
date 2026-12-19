//! The emulated onboard Microchip USB4604 compound USB 2.0 hub of the Continental NAC head unit.
//!
//! On the Wave 2 head unit the i.MX6's third USB bus connects to a Microchip USB4604 compound
//! hub, which presents two USB functions on the bus:
//!
//! - **Four-port USB 2.0 hub (`0x0424:0x4604`, Bus 3, device address 2):** serves the external
//!   USB sockets and the telematics box (port 3). Both `usbmgr` and `SensorFramework`'s USB
//!   plug-in (`libUsbPlugIn`) fetch its USB 2.0 hub class descriptor and query per-port status
//!   (`GET_PORT_STATUS`) for device-presence and over-current checks.
//! - **Hub Feature Controller (`0x0424:0x2530`, Bus 3, device address 3):** Microchip's integrated
//!   vendor configuration function. `libUsbPlugIn`'s over-current monitor thread opens
//!   `0x0424:0x2530` and sends vendor control transfers (`bmRequestType` `0xc1` / `0x41`,
//!   `bRequest` `0x04` read / `0x03` write) to PIO registers `0x0936` (telematics box VBUS, bit 3
//!   high) and `0x0839` (telematics box over-current, active low, bit 3 high when healthy).
//!
//! [`device::UsbHubDevice`] implements both USB functions as a pure state machine; [`Usb4604`]
//! connects both functions to QEMU's `usb-redir` sockets over [`nac_link::usbredir::UsbRedirLink`]
//! and stops them in parallel on drop.

pub mod device;

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use nac_link::deadline::{Deadline, Stop};
use nac_link::usbredir::{UsbRedirLink, UsbRedirObserver};

pub use device::UsbHubDevice;

/// Total budget for connecting to QEMU's `usb-redir` sockets and completing both initial
/// handshakes.
pub const START_TIMEOUT: Duration = Duration::from_secs(5);

/// Loopback TCP addresses of the USB4604 hub and Hub Feature Controller `usb-redir` chardevs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HubLinks {
    pub hub: SocketAddr,
    pub hfc: SocketAddr,
}

struct WarnObserver(&'static str);

impl UsbRedirObserver for WarnObserver {
    fn on_error(&self, err: &io::Error) {
        log::warn!("{}: link error: {err}", self.0);
    }
}

/// Running host-side emulated Microchip USB4604 hub and Hub Feature Controller. Dropping it stops
/// and joins both links.
pub struct Usb4604 {
    stop: Stop,
    hub: UsbRedirLink<UsbHubDevice>,
    hfc: UsbRedirLink<UsbHubDevice>,
}

impl Usb4604 {
    /// Connects to QEMU's `usb-redir` chardevs for both functions of the USB4604 chip, completes
    /// each initial `usb-redir` hello and `DeviceConnect` handshake synchronously within
    /// `deadline`, and spawns their background serving threads.
    ///
    /// QEMU must already be serving QMP before calling this: connecting to `usb-redir` before QEMU
    /// finishes starting can crash QEMU. Attaching the hub (`0x0424:0x4604`) synchronously before
    /// the HFC (`0x0424:0x2530`) ensures Linux enumerates the hub at device address 2 and the HFC
    /// at device address 3 on their shared bus.
    pub fn start(links: HubLinks, deadline: Deadline<'_>) -> io::Result<Self> {
        let stop = Stop::new();
        let hub_stream = deadline.connect(links.hub)?;
        let hub = UsbRedirLink::attach(
            hub_stream,
            "nactwin-usb-hub 1",
            "usb-hub",
            UsbHubDevice::hub(),
            WarnObserver("usb-hub"),
            stop.clone(),
            deadline,
        )?;
        let hfc_stream = deadline.connect(links.hfc)?;
        let hfc = UsbRedirLink::attach(
            hfc_stream,
            "nactwin-usb-hub 1",
            "usb-hub-hfc",
            UsbHubDevice::feature_controller(),
            WarnObserver("usb-hub-hfc"),
            stop.clone(),
            deadline,
        )?;
        Ok(Self { stop, hub, hfc })
    }

    /// Signals both runner threads to exit in parallel, then waits for both to finish.
    pub fn stop(&mut self) {
        self.stop.stop();
        self.hfc.join();
        self.hub.join();
    }
}

impl Drop for Usb4604 {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::Instant;

    use nac_link::usbredir::Status;

    use super::*;
    use crate::device::{BIT_PIO_HIGH, HFC_PRODUCT_ID, HUB_PRODUCT_ID, REG_ATB_VBUS, VENDOR_ID};

    fn qemu_hello_wire() -> Vec<u8> {
        let mut body = vec![0u8; 64];
        body[..9].copy_from_slice(b"qemu 11.2");
        body.extend(0b0111_0010u32.to_le_bytes());
        let mut frame = Vec::new();
        frame.extend(0u32.to_le_bytes());
        frame.extend((body.len() as u32).to_le_bytes());
        frame.extend(0u32.to_le_bytes());
        frame.extend(body);
        frame
    }

    fn vendor_read_wire(id: u64, reg: u16, len: u16) -> Vec<u8> {
        let mut ctrl = Vec::new();
        ctrl.extend(100u32.to_le_bytes());
        ctrl.extend(10u32.to_le_bytes());
        ctrl.extend(id.to_le_bytes());
        ctrl.extend([0x00, 0x04, 0xc1, 0x00]);
        ctrl.extend(reg.to_le_bytes());
        ctrl.extend(0u16.to_le_bytes());
        ctrl.extend(len.to_le_bytes());
        ctrl
    }

    fn read_frame_64(stream: &mut TcpStream) -> (u32, u64, Vec<u8>) {
        let mut hdr = [0u8; 16];
        stream.read_exact(&mut hdr).unwrap();
        let kind = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let len = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
        let id = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).unwrap();
        (kind, id, payload)
    }

    fn peer_complete_handshake(stream: &mut TcpStream) -> Vec<u8> {
        let mut hello = [0u8; 80];
        stream.read_exact(&mut hello).unwrap();
        assert_eq!(u32::from_le_bytes(hello[0..4].try_into().unwrap()), 0);
        stream.write_all(&qemu_hello_wire()).unwrap();
        let (k0, _, _) = read_frame_64(stream);
        let (k1, _, _) = read_frame_64(stream);
        let (k2, _, connect_body) = read_frame_64(stream);
        assert_eq!((k0, k1, k2), (5, 4, 1));
        connect_body
    }

    #[test]
    fn starts_both_functions_and_serves_pipelined_vendor_read() {
        let hub_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hfc_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let links = HubLinks {
            hub: hub_listener.local_addr().unwrap(),
            hfc: hfc_listener.local_addr().unwrap(),
        };

        let peer = thread::spawn(move || {
            let (mut hub_stream, _) = hub_listener.accept().unwrap();
            hub_stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let hub_connect = peer_complete_handshake(&mut hub_stream);
            assert_eq!(u16::from_le_bytes(hub_connect[4..6].try_into().unwrap()), VENDOR_ID);
            assert_eq!(u16::from_le_bytes(hub_connect[6..8].try_into().unwrap()), HUB_PRODUCT_ID);

            let (mut hfc_stream, _) = hfc_listener.accept().unwrap();
            hfc_stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut hello = [0u8; 80];
            hfc_stream.read_exact(&mut hello).unwrap();
            let mut combined = qemu_hello_wire();
            combined.extend(vendor_read_wire(42, REG_ATB_VBUS, 1));
            hfc_stream.write_all(&combined).unwrap();

            let (k0, _, _) = read_frame_64(&mut hfc_stream);
            let (k1, _, _) = read_frame_64(&mut hfc_stream);
            let (k2, _, hfc_connect) = read_frame_64(&mut hfc_stream);
            assert_eq!((k0, k1, k2), (5, 4, 1));
            assert_eq!(u16::from_le_bytes(hfc_connect[4..6].try_into().unwrap()), VENDOR_ID);
            assert_eq!(u16::from_le_bytes(hfc_connect[6..8].try_into().unwrap()), HFC_PRODUCT_ID);

            let (kind, id, payload) = read_frame_64(&mut hfc_stream);
            assert_eq!((kind, id), (100, 42));
            assert_eq!(payload[3], Status::Success as u8);
            assert_eq!(&payload[10..], &[BIT_PIO_HIGH]);
        });

        let mut hub = Usb4604::start(links, Deadline::after(START_TIMEOUT)).unwrap();
        peer.join().unwrap();
        hub.stop();
    }

    #[test]
    fn stop_returns_promptly_while_peers_are_idle() {
        let hub_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hfc_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let links = HubLinks {
            hub: hub_listener.local_addr().unwrap(),
            hfc: hfc_listener.local_addr().unwrap(),
        };

        let peer = thread::spawn(move || {
            let (mut hub_stream, _) = hub_listener.accept().unwrap();
            hub_stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let _ = peer_complete_handshake(&mut hub_stream);
            let (mut hfc_stream, _) = hfc_listener.accept().unwrap();
            hfc_stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let _ = peer_complete_handshake(&mut hfc_stream);
            let mut buf = [0u8; 1];
            let _ = hub_stream.read(&mut buf);
            let _ = hfc_stream.read(&mut buf);
        });

        let mut hub = Usb4604::start(links, Deadline::after(START_TIMEOUT)).unwrap();
        let started = Instant::now();
        hub.stop();
        assert!(started.elapsed() < Duration::from_secs(2), "stop() took {:?}", started.elapsed());
        peer.join().unwrap();
    }
}
