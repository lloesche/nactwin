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
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nac_link::deadline::{Deadline, Stop, stopped};
use nac_link::usbredir::{UsbRedirLink, UsbRedirObserver};

pub use device::UsbHubDevice;

/// Per-attempt budget for connecting to one `usb-redir` chardev and exchanging `Hello` packets.
/// Retried while stopped is unset so a QEMU started paused (`-S`) attaches as soon as it resumes.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
/// Pause between connect or handshake retry attempts.
const RETRY: Duration = Duration::from_millis(250);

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
/// and joins its background thread and both links.
pub struct Usb4604 {
    stop: Stop,
    thread: Option<JoinHandle<()>>,
}

impl Usb4604 {
    /// Starts the onboard USB4604 hub and Hub Feature Controller on a background thread without
    /// blocking the caller, matching `nac_atb::TelematicsBox`.
    ///
    /// QEMU must already be serving QMP before calling this: connecting to `usb-redir` before QEMU
    /// finishes starting can crash QEMU. When QEMU starts paused (`-S`), `usb-redir` defers its
    /// `Hello` reply until QMP `cont`; the background thread waits and retries until both
    /// functions attach or [`stop`](Self::stop) is called. Attaching the hub (`0x0424:0x4604`)
    /// before the HFC (`0x0424:0x2530`) ensures Linux enumerates the hub at device address 2 and
    /// the HFC at device address 3 on their shared bus.
    pub fn start(links: HubLinks) -> io::Result<Self> {
        Self::start_with(links, ATTACH_TIMEOUT, RETRY)
    }

    fn start_with(links: HubLinks, attach_timeout: Duration, retry: Duration) -> io::Result<Self> {
        let stop = Stop::new();
        let thread_stop = stop.clone();
        let thread = thread::Builder::new()
            .name("usb-hub-attach".into())
            .spawn(move || serve(links, thread_stop, attach_timeout, retry))?;
        Ok(Self { stop, thread: Some(thread) })
    }

    /// Signals both links and the attach thread before QEMU closes its sockets.
    pub fn request_stop(&self) {
        self.stop.stop();
    }

    /// Signals the attach thread and both `usb-redir` links to exit in parallel, then waits for
    /// them to finish.
    pub fn stop(&mut self) {
        self.request_stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Usb4604 {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve(links: HubLinks, stop: Stop, attach_timeout: Duration, retry: Duration) {
    let Some(mut hub) =
        attach_function(links.hub, "usb-hub", UsbHubDevice::hub, &stop, attach_timeout, retry)
    else {
        return;
    };
    let Some(mut hfc) = attach_function(
        links.hfc,
        "usb-hub-hfc",
        UsbHubDevice::feature_controller,
        &stop,
        attach_timeout,
        retry,
    ) else {
        hub.stop();
        return;
    };
    // Both links share `stop`, so `Usb4604::stop()` wakes both runner threads in parallel.
    hub.join();
    hfc.join();
}

fn attach_function(
    addr: SocketAddr,
    name: &'static str,
    device: fn() -> UsbHubDevice,
    stop: &Stop,
    attach_timeout: Duration,
    retry: Duration,
) -> Option<UsbRedirLink<UsbHubDevice>> {
    let mut logged_wait = false;
    let mut logged_error = false;
    while !stop.is_stopped() {
        let deadline = Deadline::after(attach_timeout).with_stop(stop);
        let result = deadline.connect(addr).and_then(|stream| {
            UsbRedirLink::attach(
                stream,
                "nactwin-usb-hub 1",
                name,
                device(),
                WarnObserver(name),
                stop.clone(),
                deadline,
            )
        });
        match result {
            Ok(link) => return Some(link),
            Err(err) if stop.is_stopped() || stopped(&err) => return None,
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                log::warn!("{name}: protocol error during attach: {err}");
                return None;
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::ConnectionRefused
                ) =>
            {
                // Expected while QEMU is still starting up or paused (`-S`) before QMP `cont`.
                if !logged_wait {
                    log::debug!("{name}: waiting for QEMU ({err}); retrying");
                    logged_wait = true;
                }
            }
            Err(err) => {
                if !logged_error {
                    log::warn!("{name}: attach failed ({err}); retrying");
                    logged_error = true;
                }
            }
        }
        let _ = Deadline::after(retry).with_stop(stop).sleep(retry);
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    use nac_link::usbredir::{Codec, HostPacket, Status};

    use super::*;
    use crate::device::{BIT_PIO_HIGH, HFC_PRODUCT_ID, HUB_PRODUCT_ID, REG_ATB_VBUS, VENDOR_ID};

    fn qemu_hello_wire() -> Vec<u8> {
        Codec::default().encode(&HostPacket::Hello { version: "qemu 11.2" })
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

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    fn accept_peer(listener: &TcpListener) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
                    return stream;
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "peer did not connect in time");
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("accept failed: {err}"),
            }
        }
    }

    fn read_hello(stream: &mut TcpStream) {
        let mut hello = [0u8; 80];
        stream.read_exact(&mut hello).unwrap();
        assert_eq!(u32::from_le_bytes(hello[0..4].try_into().unwrap()), 0);
    }

    fn peer_complete_handshake(stream: &mut TcpStream) -> Vec<u8> {
        read_hello(stream);
        stream.write_all(&qemu_hello_wire()).unwrap();
        let (k0, _, _) = read_frame_64(stream);
        let (k1, _, _) = read_frame_64(stream);
        let (k2, _, connect_body) = read_frame_64(stream);
        assert_eq!((k0, k1, k2), (5, 4, 1));
        connect_body
    }

    fn assert_eof(stream: &mut TcpStream) {
        let mut eof = [0u8; 1];
        assert_eq!(stream.read(&mut eof).unwrap(), 0);
    }

    fn bind_links() -> (TcpListener, TcpListener, HubLinks) {
        let hub_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hfc_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let links = HubLinks {
            hub: hub_listener.local_addr().unwrap(),
            hfc: hfc_listener.local_addr().unwrap(),
        };
        (hub_listener, hfc_listener, links)
    }

    #[test]
    fn starts_both_functions_and_serves_pipelined_vendor_read() {
        let (hub_listener, hfc_listener, links) = bind_links();

        let peer = thread::spawn(move || {
            let mut hub_stream = accept_peer(&hub_listener);
            let hub_connect = peer_complete_handshake(&mut hub_stream);
            assert_eq!(u16::from_le_bytes(hub_connect[4..6].try_into().unwrap()), VENDOR_ID);
            assert_eq!(u16::from_le_bytes(hub_connect[6..8].try_into().unwrap()), HUB_PRODUCT_ID);

            let mut hfc_stream = accept_peer(&hfc_listener);
            read_hello(&mut hfc_stream);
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

        let mut hub = Usb4604::start(links).unwrap();
        peer.join().unwrap();
        hub.stop();
    }

    #[test]
    fn paused_peer_does_not_block_start_and_attaches_after_resume() {
        let (hub_listener, hfc_listener, links) = bind_links();
        let (connected_tx, connected_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (attached_tx, attached_rx) = mpsc::channel();

        let peer = thread::spawn(move || {
            // Simulate a QEMU started with `-S`: accepts the TCP connection and reads our Hello,
            // but withholds QEMU's Hello until QMP `cont` resumes the VM.
            let mut hub_stream = accept_peer(&hub_listener);
            read_hello(&mut hub_stream);
            // HFC must not attach before the hub completes its handshake.
            hfc_listener.set_nonblocking(true).unwrap();
            assert_eq!(hfc_listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
            connected_tx.send(()).unwrap();

            resume_rx.recv_timeout(TEST_TIMEOUT).unwrap();
            hub_stream.write_all(&qemu_hello_wire()).unwrap();
            let (k0, _, _) = read_frame_64(&mut hub_stream);
            let (k1, _, _) = read_frame_64(&mut hub_stream);
            let (k2, _, hub_connect) = read_frame_64(&mut hub_stream);
            assert_eq!((k0, k1, k2), (5, 4, 1));
            assert_eq!(u16::from_le_bytes(hub_connect[6..8].try_into().unwrap()), HUB_PRODUCT_ID);

            let mut hfc_stream = accept_peer(&hfc_listener);
            let hfc_connect = peer_complete_handshake(&mut hfc_stream);
            assert_eq!(u16::from_le_bytes(hfc_connect[6..8].try_into().unwrap()), HFC_PRODUCT_ID);

            hfc_stream.write_all(&vendor_read_wire(7, REG_ATB_VBUS, 1)).unwrap();
            let (kind, id, payload) = read_frame_64(&mut hfc_stream);
            assert_eq!((kind, id), (100, 7));
            assert_eq!(payload[3], Status::Success as u8);
            assert_eq!(&payload[10..], &[BIT_PIO_HIGH]);
            attached_tx.send(()).unwrap();

            assert_eof(&mut hub_stream);
            assert_eof(&mut hfc_stream);
        });

        let started = Instant::now();
        let mut hub = Usb4604::start(links).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "start() blocked: {:?}",
            started.elapsed()
        );

        // Peer has received our Hello while paused; now simulate QMP `cont`.
        connected_rx.recv_timeout(TEST_TIMEOUT).unwrap();
        resume_tx.send(()).unwrap();
        attached_rx.recv_timeout(TEST_TIMEOUT).unwrap();

        let stopping = Instant::now();
        hub.stop();
        assert!(
            stopping.elapsed() < Duration::from_secs(2),
            "stop() took {:?}",
            stopping.elapsed()
        );
        peer.join().unwrap();
    }

    #[test]
    fn retries_after_attach_timeout_or_transient_eof() {
        let (hub_listener, hfc_listener, links) = bind_links();
        let (attached_tx, attached_rx) = mpsc::channel();

        let peer = thread::spawn(move || {
            // Attempt 1: stays silent past attach_timeout (long pause before QMP `cont`).
            let mut first_hub = accept_peer(&hub_listener);
            read_hello(&mut first_hub);
            assert_eof(&mut first_hub);

            // Attempt 2: peer closes before sending Hello (transient UnexpectedEof).
            let mut second_hub = accept_peer(&hub_listener);
            read_hello(&mut second_hub);
            drop(second_hub);

            // Attempt 3: succeeds on both functions.
            let mut hub_stream = accept_peer(&hub_listener);
            let _ = peer_complete_handshake(&mut hub_stream);
            let mut hfc_stream = accept_peer(&hfc_listener);
            let _ = peer_complete_handshake(&mut hfc_stream);
            attached_tx.send(()).unwrap();
            assert_eof(&mut hub_stream);
            assert_eof(&mut hfc_stream);
        });

        let mut hub =
            Usb4604::start_with(links, Duration::from_millis(300), Duration::from_millis(20))
                .unwrap();
        attached_rx.recv_timeout(TEST_TIMEOUT).unwrap();
        hub.stop();
        peer.join().unwrap();
    }

    #[test]
    fn protocol_error_on_hfc_tears_down_hub_and_does_not_retry() {
        let (hub_listener, hfc_listener, links) = bind_links();

        let peer = thread::spawn(move || {
            let mut hub_stream = accept_peer(&hub_listener);
            let _ = peer_complete_handshake(&mut hub_stream);

            let mut hfc_stream = accept_peer(&hfc_listener);
            read_hello(&mut hfc_stream);
            // Send a Reset packet (type 3) before Hello -> InvalidData.
            let mut bad = Vec::new();
            bad.extend(3u32.to_le_bytes());
            bad.extend(0u32.to_le_bytes());
            bad.extend(0u32.to_le_bytes());
            hfc_stream.write_all(&bad).unwrap();

            assert_eof(&mut hfc_stream);
            // Hub must also be torn down cleanly once HFC aborts.
            assert_eof(&mut hub_stream);
            hfc_listener.set_nonblocking(true).unwrap();
            assert_eq!(hfc_listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        });

        let mut hub =
            Usb4604::start_with(links, Duration::from_secs(5), Duration::from_millis(20)).unwrap();
        peer.join().unwrap();
        let started = Instant::now();
        hub.stop();
        assert!(started.elapsed() < Duration::from_secs(2), "stop() took {:?}", started.elapsed());
    }

    #[test]
    fn stop_returns_promptly_while_paused_partially_attached_or_idle() {
        // 1. Stopped while QEMU is still paused (silent hub peer).
        let (hub_listener, _hfc_listener, links) = bind_links();
        let (connected_tx, connected_rx) = mpsc::channel();
        let peer = thread::spawn(move || {
            let mut hub_stream = accept_peer(&hub_listener);
            read_hello(&mut hub_stream);
            connected_tx.send(()).unwrap();
            assert_eof(&mut hub_stream);
        });
        let mut hub = Usb4604::start(links).unwrap();
        connected_rx.recv_timeout(TEST_TIMEOUT).unwrap();
        let started = Instant::now();
        hub.stop();
        assert!(started.elapsed() < Duration::from_secs(2), "stop() took {:?}", started.elapsed());
        peer.join().unwrap();

        // 2. Stopped while hub is attached and HFC is still waiting for Hello.
        let (hub_listener, hfc_listener, links) = bind_links();
        let (hfc_waiting_tx, hfc_waiting_rx) = mpsc::channel();
        let peer = thread::spawn(move || {
            let mut hub_stream = accept_peer(&hub_listener);
            let _ = peer_complete_handshake(&mut hub_stream);
            let mut hfc_stream = accept_peer(&hfc_listener);
            read_hello(&mut hfc_stream);
            hfc_waiting_tx.send(()).unwrap();
            assert_eof(&mut hub_stream);
            assert_eof(&mut hfc_stream);
        });
        let mut hub = Usb4604::start(links).unwrap();
        hfc_waiting_rx.recv_timeout(TEST_TIMEOUT).unwrap();
        let started = Instant::now();
        hub.stop();
        assert!(started.elapsed() < Duration::from_secs(2), "stop() took {:?}", started.elapsed());
        peer.join().unwrap();

        // 3. Stopped while both functions are attached and idle.
        let (hub_listener, hfc_listener, links) = bind_links();
        let (ready_tx, ready_rx) = mpsc::channel();
        let peer = thread::spawn(move || {
            let mut hub_stream = accept_peer(&hub_listener);
            let _ = peer_complete_handshake(&mut hub_stream);
            let mut hfc_stream = accept_peer(&hfc_listener);
            let _ = peer_complete_handshake(&mut hfc_stream);
            ready_tx.send(()).unwrap();
            assert_eof(&mut hub_stream);
            assert_eof(&mut hfc_stream);
        });

        let mut hub = Usb4604::start(links).unwrap();
        ready_rx.recv_timeout(TEST_TIMEOUT).unwrap();
        let started = Instant::now();
        hub.stop();
        assert!(started.elapsed() < Duration::from_secs(2), "stop() took {:?}", started.elapsed());
        peer.join().unwrap();
    }
}
