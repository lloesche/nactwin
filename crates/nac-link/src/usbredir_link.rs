//! Generic TCP runner for a USB device speaking `usbredir` to QEMU's `usb-redir` chardev.
//!
//! Emulated USB devices (`nac-atb`, `nac-usb-hub`) share the same transport lifecycle:
//!
//! 1. Exchange `usbredir` `Hello` packets on an already-connected TCP stream and announce the
//!    device (`EpInfo`, `InterfaceInfo`, `DeviceConnect`) within a [`Deadline`].
//! 2. Read framed packets from QEMU with a bounded receive buffer, hand each decoded packet to a
//!    [`UsbRedirDevice`] state machine, and write its replies with bounded [`Deadline`] I/O while
//!    optionally counting [`Traffic`].
//! 3. Allow sibling threads (e.g. `nac-atb`'s network thread) to push unsolicited device activity
//!    through a [`UsbRedirHandle`] without contending with the reader's blocking socket read.
//! 4. Stop cleanly when the caller's [`Stop`] is set and join the serving thread.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::Traffic;
use crate::deadline::{Deadline, SLICE, Stop, stopped};
use crate::usbredir::{Codec, GuestPacket, HostPacket, MAX_PACKET};

/// Upper bound on buffered unread bytes from the peer (matches `nac-usb`'s two-packet cap so a
/// pipelined max-size packet plus trailing bytes never trips the guard).
const MAX_RX_BUFFER: usize = (MAX_PACKET as usize) * 2;
/// Per-batch write timeout so a stalled peer cannot wedge the serve loop or a caller's `drive`.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Read chunk size for the background serve loop (64 KiB accommodates high-speed bulk bursts).
const READ_CHUNK: usize = 64 * 1024;

/// A USB device speaking `usbredir` over a [`UsbRedirLink`].
pub trait UsbRedirDevice: Send + 'static {
    /// Packets announcing the device immediately after the peer's `Hello` (typically `EpInfo`,
    /// `InterfaceInfo`, `DeviceConnect`).
    fn connect(&mut self) -> Vec<HostPacket>;

    /// Handles one decoded packet from QEMU after the `Hello` handshake; returns zero or more
    /// packets to send back.
    fn handle(&mut self, packet: GuestPacket) -> io::Result<Vec<HostPacket>>;
}

/// Optional lifecycle callbacks and traffic counter for a [`UsbRedirLink`]. All methods default
/// to no-ops.
///
/// Every call to [`on_attached`](Self::on_attached) is paired with exactly one call to
/// [`on_detached`](Self::on_detached) when the link ends (including startup failures after
/// `on_attached`).
pub trait UsbRedirObserver: Send + Sync + 'static {
    /// Optional traffic counter updated for every `usbredir` packet sent and received.
    fn traffic(&self) -> Option<&Traffic> {
        None
    }
    /// Called once QEMU's `Hello` has been received, right before writing the device's
    /// announcement packets.
    fn on_attached(&self, _peer_version: &str) {}
    /// Called when QEMU sends a packet type not modelled by [`GuestPacket`].
    fn on_ignored(&self, _kind: u32, _id: u64) {}
    /// Called when the link ends because of an I/O or protocol error (suppressed when already
    /// stopping).
    fn on_error(&self, _err: &io::Error) {}
    /// Called once when an attached link ends, right before the serving thread exits (or before
    /// returning an error if startup fails after [`on_attached`](Self::on_attached)).
    fn on_detached(&self) {}
}

/// Active connection state shared between the reader thread and [`UsbRedirHandle`] callers.
struct ActiveSession<D> {
    device: D,
    codec: Codec,
    stream: TcpStream,
}

/// Cloneable handle to a running [`UsbRedirLink`], allowing another thread (for example
/// `nac-atb`'s network thread) to invoke the device and send its resulting USB packets while the
/// link's reader thread stays blocked on the socket.
pub struct UsbRedirHandle<D> {
    stop: Stop,
    session: Arc<Mutex<Option<ActiveSession<D>>>>,
    observer: Arc<dyn UsbRedirObserver>,
}

impl<D> Clone for UsbRedirHandle<D> {
    fn clone(&self) -> Self {
        Self {
            stop: self.stop.clone(),
            session: Arc::clone(&self.session),
            observer: Arc::clone(&self.observer),
        }
    }
}

impl<D> fmt::Debug for UsbRedirHandle<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsbRedirHandle").finish_non_exhaustive()
    }
}

impl<D> UsbRedirHandle<D> {
    /// Runs `action` against the active device, encoding and writing every returned packet under a
    /// bounded write timeout. Returns `Ok(false)` when the link is no longer active.
    ///
    /// If writing fails, that stream is shut down and the session is cleared immediately so a
    /// partial write can never desynchronize subsequent `usbredir` framing, without setting the
    /// caller's [`Stop`].
    pub fn drive(
        &self,
        action: impl FnOnce(&mut D) -> io::Result<Vec<HostPacket>>,
    ) -> io::Result<bool> {
        let mut guard = lock(&self.session);
        let Some(active) = guard.as_mut() else {
            return Ok(false);
        };
        let packets = action(&mut active.device)?;
        if !packets.is_empty() {
            write_active_packets(&mut guard, self.observer.traffic(), &self.stop, &packets)?;
        }
        Ok(true)
    }
}

/// A running TCP `usbredir` link serving one [`UsbRedirDevice`]. Dropping an unjoined link sets
/// its [`Stop`] and waits for its background thread to exit.
pub struct UsbRedirLink<D> {
    handle: UsbRedirHandle<D>,
    thread: Option<JoinHandle<()>>,
}

impl<D: UsbRedirDevice> UsbRedirLink<D> {
    /// Completes the `Hello` + `DeviceConnect` handshake synchronously on `stream` within
    /// `deadline`, and spawns a background thread named `thread_name` to serve subsequent packets
    /// until EOF, error, or `stop`.
    pub fn attach<O: UsbRedirObserver>(
        mut stream: TcpStream,
        version: &'static str,
        thread_name: impl Into<String>,
        mut device: D,
        observer: O,
        stop: Stop,
        deadline: Deadline<'_>,
    ) -> io::Result<Self> {
        let _ = stream.set_nodelay(true);
        let reader = stream.try_clone()?;
        reader.set_read_timeout(Some(SLICE))?;

        let observer: Arc<dyn UsbRedirObserver> = Arc::new(observer);
        let mut codec = Codec::default();
        let mut rx = Vec::new();
        if let Err(err) = handshake(
            &mut stream,
            &mut codec,
            &mut device,
            &mut rx,
            version,
            observer.as_ref(),
            &stop,
            deadline,
        ) {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(err);
        }

        let session = Arc::new(Mutex::new(Some(ActiveSession { device, codec, stream })));
        let handle = UsbRedirHandle { stop, session, observer };
        let thread_handle = handle.clone();
        let thread = match thread::Builder::new().name(thread_name.into()).spawn(move || {
            serve_established(reader, rx, &thread_handle);
        }) {
            Ok(thread) => thread,
            Err(err) => {
                if let Some(active) = lock(&handle.session).take() {
                    let _ = active.stream.shutdown(Shutdown::Both);
                }
                handle.observer.on_detached();
                return Err(err);
            }
        };
        Ok(Self { handle, thread: Some(thread) })
    }
}

impl<D> UsbRedirLink<D> {
    /// Returns a cloneable [`UsbRedirHandle`] for pushing unsolicited device packets from another
    /// thread.
    pub fn handle(&self) -> UsbRedirHandle<D> {
        self.handle.clone()
    }

    /// Waits for the runner thread to exit.
    pub fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    /// Sets the link's [`Stop`] and waits for its runner thread to exit.
    pub fn stop(&mut self) {
        self.handle.stop.stop();
        self.join();
    }
}

impl<D> Drop for UsbRedirLink<D> {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.handle.stop.stop();
            let _ = thread.join();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn write_packets(
    stream: &mut TcpStream,
    codec: &Codec,
    traffic: Option<&Traffic>,
    deadline: Deadline<'_>,
    packets: &[HostPacket],
) -> io::Result<()> {
    let mut io = deadline.io(stream);
    for packet in packets {
        let wire = codec.encode(packet);
        if let Some(traffic) = traffic {
            traffic.sent.write_all(&mut io, &wire)?;
        } else {
            io.write_all(&wire)?;
        }
    }
    Ok(())
}

/// Writes `packets` on the active session held by `guard`; on error, shuts down the socket and
/// clears the session before returning so a partial write can never desynchronize framing.
fn write_active_packets<D>(
    guard: &mut std::sync::MutexGuard<'_, Option<ActiveSession<D>>>,
    traffic: Option<&Traffic>,
    stop: &Stop,
    packets: &[HostPacket],
) -> io::Result<()> {
    let Some(active) = guard.as_mut() else {
        return Ok(());
    };
    let deadline = Deadline::after(WRITE_TIMEOUT).with_stop(stop);
    if let Err(err) = write_packets(&mut active.stream, &active.codec, traffic, deadline, packets) {
        let _ = active.stream.shutdown(Shutdown::Both);
        guard.take();
        return Err(err);
    }
    Ok(())
}

/// Exchanges `usbredir` hellos and writes the device's announcement packets, leaving any trailing
/// pipelined bytes in `rx` for the serve loop.
///
/// If writing the announcement fails after `on_attached` has fired, `on_detached` is invoked
/// before returning `Err` so observer attach/detach state always stays balanced.
#[expect(clippy::too_many_arguments, reason = "internal handshake helper keeping attach linear")]
fn handshake<D: UsbRedirDevice>(
    stream: &mut TcpStream,
    codec: &mut Codec,
    device: &mut D,
    rx: &mut Vec<u8>,
    version: &'static str,
    observer: &dyn UsbRedirObserver,
    stop: &Stop,
    deadline: Deadline<'_>,
) -> io::Result<()> {
    let traffic = observer.traffic();
    write_packets(stream, codec, traffic, deadline, &[HostPacket::Hello { version }])?;

    let mut chunk = [0u8; 4096];
    loop {
        let n = deadline.io(&mut *stream).read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "usb-redir peer closed before hello",
            ));
        }
        let total = rx.len().saturating_add(n);
        if total > MAX_RX_BUFFER {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("usb-redir receive buffer overflow during handshake ({total} B)"),
            ));
        }
        rx.extend_from_slice(&chunk[..n]);
        if let Some(traffic) = traffic {
            traffic.received.arrived(n, 0);
        }
        match codec.decode(rx) {
            Ok(Some(GuestPacket::Hello { version: peer_version, .. })) => {
                if let Some(traffic) = traffic {
                    traffic.received.arrived(0, 1);
                }
                observer.on_attached(&peer_version);
                let packets = device.connect();
                // Give the announcement packets a fresh write budget so a peer whose `Hello`
                // arrived near the end of `deadline` (e.g. a paused VM resuming) isn't starved.
                let write_deadline = Deadline::after(WRITE_TIMEOUT).with_stop(stop);
                if let Err(err) = write_packets(stream, codec, traffic, write_deadline, &packets) {
                    observer.on_detached();
                    return Err(err);
                }
                return Ok(());
            }
            Ok(Some(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected usb-redir packet before hello",
                ));
            }
            Ok(None) => {}
            Err(err) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("usb-redir handshake error: {err}"),
                ));
            }
        }
    }
}

fn serve_established<D: UsbRedirDevice>(
    mut reader: TcpStream,
    mut rx: Vec<u8>,
    handle: &UsbRedirHandle<D>,
) {
    let result = serve_loop(&mut reader, &mut rx, handle);
    let _ = reader.shutdown(Shutdown::Both);
    if let Some(active) = lock(&handle.session).take() {
        let _ = active.stream.shutdown(Shutdown::Both);
    }
    if let Err(err) = result
        && !handle.stop.is_stopped()
        && !stopped(&err)
    {
        handle.observer.on_error(&err);
    }
    handle.observer.on_detached();
}

fn serve_loop<D: UsbRedirDevice>(
    reader: &mut TcpStream,
    rx: &mut Vec<u8>,
    handle: &UsbRedirHandle<D>,
) -> io::Result<()> {
    if !rx.is_empty() {
        drain_packets(rx, handle)?;
    }

    let mut chunk = vec![0u8; READ_CHUNK];
    while !handle.stop.is_stopped() && lock(&handle.session).is_some() {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                let total = rx.len().saturating_add(n);
                if total > MAX_RX_BUFFER {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("usb-redir receive buffer overflow ({total} B)"),
                    ));
                }
                rx.extend_from_slice(&chunk[..n]);
                if let Some(traffic) = handle.observer.traffic() {
                    traffic.received.arrived(n, 0);
                }
                drain_packets(rx, handle)?;
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn drain_packets<D: UsbRedirDevice>(
    rx: &mut Vec<u8>,
    handle: &UsbRedirHandle<D>,
) -> io::Result<()> {
    let traffic = handle.observer.traffic();
    while !handle.stop.is_stopped() {
        let ignored = {
            let mut guard = lock(&handle.session);
            let Some(active) = guard.as_mut() else {
                return Ok(());
            };
            match active.codec.decode(rx) {
                Ok(Some(GuestPacket::Other { kind, id })) => {
                    if let Some(traffic) = traffic {
                        traffic.received.arrived(0, 1);
                    }
                    Some((kind, id))
                }
                Ok(Some(packet)) => {
                    if let Some(traffic) = traffic {
                        traffic.received.arrived(0, 1);
                    }
                    let replies = active.device.handle(packet)?;
                    if !replies.is_empty() {
                        write_active_packets(&mut guard, traffic, &handle.stop, &replies)?;
                    }
                    None
                }
                Ok(None) => {
                    if rx.is_empty() && rx.capacity() > 65_536 {
                        rx.shrink_to(4096);
                    }
                    return Ok(());
                }
                Err(err) => return Err(io::Error::new(io::ErrorKind::InvalidData, err)),
            }
        };
        // Invoke observer outside `handle.session` so callbacks cannot deadlock on re-entry.
        if let Some((kind, id)) = ignored {
            handle.observer.on_ignored(kind, id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;
    use crate::usbredir::{DeviceConnect, EndpointInfo, InterfaceInfo, Setup, Speed, Status};

    struct NoObserver;
    impl UsbRedirObserver for NoObserver {}

    struct EchoDevice;

    impl UsbRedirDevice for EchoDevice {
        fn connect(&mut self) -> Vec<HostPacket> {
            vec![
                HostPacket::EpInfo(EndpointInfo { endpoints: Vec::new() }),
                HostPacket::InterfaceInfo(InterfaceInfo { interfaces: Vec::new() }),
                HostPacket::DeviceConnect(DeviceConnect {
                    speed: Speed::High,
                    class: 0,
                    subclass: 0,
                    protocol: 0,
                    vendor_id: 0x0424,
                    product_id: 0x4604,
                    device_version: 0x0200,
                }),
            ]
        }

        fn handle(&mut self, packet: GuestPacket) -> io::Result<Vec<HostPacket>> {
            match packet {
                GuestPacket::Control { id, endpoint, setup, .. } => Ok(vec![HostPacket::Control {
                    id,
                    endpoint,
                    setup,
                    status: Status::Success,
                    length: 1,
                    data: vec![0x5a],
                }]),
                _ => Ok(Vec::new()),
            }
        }
    }

    struct TrafficObserver(Arc<Traffic>);

    impl UsbRedirObserver for TrafficObserver {
        fn traffic(&self) -> Option<&Traffic> {
            Some(&self.0)
        }
    }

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

    fn control_wire(id: u64) -> Vec<u8> {
        let mut ctrl = Vec::new();
        ctrl.extend(100u32.to_le_bytes());
        ctrl.extend(10u32.to_le_bytes());
        ctrl.extend(id.to_le_bytes());
        ctrl.extend([0x00, 0x04, 0xc1, 0x00]);
        ctrl.extend(0x0936u16.to_le_bytes());
        ctrl.extend(0u16.to_le_bytes());
        ctrl.extend(1u16.to_le_bytes());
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

    fn complete_handshake(stream: &mut TcpStream) {
        let mut hello = [0u8; 80];
        stream.read_exact(&mut hello).unwrap();
        assert_eq!(u32::from_le_bytes(hello[0..4].try_into().unwrap()), 0);
        stream.write_all(&qemu_hello_wire()).unwrap();
        let kinds: Vec<u32> = (0..3).map(|_| read_frame_64(stream).0).collect();
        assert_eq!(kinds, [5, 4, 1]);
    }

    #[test]
    fn attach_handles_pipelined_packet_and_drive() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let traffic = Arc::new(Traffic::default());
        let (seen_pipelined, wait_pipelined) = std::sync::mpsc::channel();

        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut hello = [0u8; 80];
            stream.read_exact(&mut hello).unwrap();
            // Pipeline QEMU hello + control request in one write.
            let mut combined = qemu_hello_wire();
            combined.extend(control_wire(42));
            stream.write_all(&combined).unwrap();

            let kinds: Vec<u32> = (0..3).map(|_| read_frame_64(&mut stream).0).collect();
            assert_eq!(kinds, [5, 4, 1]);
            let (kind, id, payload) = read_frame_64(&mut stream);
            assert_eq!((kind, id), (100, 42));
            assert_eq!(&payload[10..], &[0x5a]);
            seen_pipelined.send(()).unwrap();

            // Expect unsolicited packet pushed via UsbRedirHandle::drive.
            let (kind, id, payload) = read_frame_64(&mut stream);
            assert_eq!((kind, id), (100, 99));
            assert_eq!(&payload[10..], &[0xee]);
        });

        let deadline = Deadline::after(Duration::from_secs(5));
        let stream = deadline.connect(addr).unwrap();
        let mut link = UsbRedirLink::attach(
            stream,
            "test 1",
            "test-usbredir",
            EchoDevice,
            TrafficObserver(Arc::clone(&traffic)),
            Stop::new(),
            deadline,
        )
        .unwrap();

        wait_pipelined.recv_timeout(Duration::from_secs(5)).unwrap();
        let pushed = link
            .handle()
            .drive(|_| {
                Ok(vec![HostPacket::Control {
                    id: 99,
                    endpoint: 0,
                    setup: Setup {
                        request_type: 0xc1,
                        request: 0x04,
                        value: 0,
                        index: 0,
                        length: 1,
                    },
                    status: Status::Success,
                    length: 1,
                    data: vec![0xee],
                }])
            })
            .unwrap();
        assert!(pushed);
        peer.join().unwrap();
        link.stop();
        assert_eq!(traffic.sent.total().messages, 6);
        assert_eq!(traffic.received.total().messages, 2);
    }

    #[test]
    fn rejects_pre_hello_packet_and_honors_stop_during_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut hello = [0u8; 80];
            stream.read_exact(&mut hello).unwrap();
            let mut bad = Vec::new();
            bad.extend(3u32.to_le_bytes());
            bad.extend(0u32.to_le_bytes());
            bad.extend(0u32.to_le_bytes());
            stream.write_all(&bad).unwrap();
            let mut eof = [0u8; 1];
            assert_eq!(stream.read(&mut eof).unwrap(), 0);
        });
        let deadline = Deadline::after(Duration::from_secs(5));
        let stream = deadline.connect(addr).unwrap();
        let err = UsbRedirLink::attach(
            stream,
            "test 1",
            "test-usbredir",
            EchoDevice,
            NoObserver,
            Stop::new(),
            deadline,
        )
        .err()
        .expect("must reject pre-hello packet");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        peer.join().unwrap();

        // Silent peer + Stop ends promptly.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Stop::new();
        let stopper = stop.clone();
        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut hello = [0u8; 80];
            stream.read_exact(&mut hello).unwrap();
            stopper.stop();
            let mut eof = [0u8; 1];
            let _ = stream.read(&mut eof);
        });
        let started = Instant::now();
        let deadline = Deadline::after(Duration::from_secs(30)).with_stop(&stop);
        let stream = deadline.connect(addr).unwrap();
        let err = UsbRedirLink::attach(
            stream,
            "test 1",
            "test-usbredir",
            EchoDevice,
            NoObserver,
            stop.clone(),
            deadline,
        )
        .err()
        .expect("stopped handshake must fail");
        assert!(stopped(&err));
        assert!(started.elapsed() < Duration::from_secs(2));
        peer.join().unwrap();
    }

    #[test]
    fn closes_socket_on_post_handshake_protocol_error_and_balances_observer() {
        struct RecordObserver {
            attached: Arc<AtomicUsize>,
            errored: Arc<AtomicBool>,
            detached: Arc<AtomicUsize>,
        }
        impl UsbRedirObserver for RecordObserver {
            fn on_attached(&self, _peer: &str) {
                self.attached.fetch_add(1, Ordering::SeqCst);
            }
            fn on_error(&self, _err: &io::Error) {
                self.errored.store(true, Ordering::SeqCst);
            }
            fn on_detached(&self) {
                self.detached.fetch_add(1, Ordering::SeqCst);
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let attached = Arc::new(AtomicUsize::new(0));
        let errored = Arc::new(AtomicBool::new(false));
        let detached = Arc::new(AtomicUsize::new(0));

        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            complete_handshake(&mut stream);
            let mut bad = Vec::new();
            bad.extend(100u32.to_le_bytes());
            bad.extend((MAX_PACKET + 1).to_le_bytes());
            bad.extend(99u64.to_le_bytes());
            stream.write_all(&bad).unwrap();
            let mut eof = [0u8; 1];
            assert_eq!(stream.read(&mut eof).unwrap(), 0);
        });

        let stop = Stop::new();
        let deadline = Deadline::after(Duration::from_secs(5));
        let stream = deadline.connect(addr).unwrap();
        let mut link = UsbRedirLink::attach(
            stream,
            "test 1",
            "test-usbredir",
            EchoDevice,
            RecordObserver {
                attached: Arc::clone(&attached),
                errored: Arc::clone(&errored),
                detached: Arc::clone(&detached),
            },
            stop.clone(),
            deadline,
        )
        .unwrap();
        peer.join().unwrap();
        link.join();
        assert!(!stop.is_stopped(), "joining an ended link must not set the caller's Stop");
        assert_eq!(attached.load(Ordering::SeqCst), 1);
        assert!(errored.load(Ordering::SeqCst));
        assert_eq!(detached.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn drive_write_failure_tears_down_session_without_stopping_caller() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (closed_peer, wait_closed) = std::sync::mpsc::channel();

        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            complete_handshake(&mut stream);
            drop(stream);
            closed_peer.send(()).unwrap();
        });

        let stop = Stop::new();
        let deadline = Deadline::after(Duration::from_secs(5));
        let stream = deadline.connect(addr).unwrap();
        let mut link = UsbRedirLink::attach(
            stream,
            "test 1",
            "test-usbredir",
            EchoDevice,
            NoObserver,
            stop.clone(),
            deadline,
        )
        .unwrap();
        wait_closed.recv_timeout(Duration::from_secs(5)).unwrap();
        let handle = link.handle();
        let retry_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < retry_deadline {
            match handle.drive(|_| {
                Ok(vec![HostPacket::Bulk {
                    id: 1,
                    endpoint: 0x82,
                    status: Status::Success,
                    length: 1024,
                    data: vec![0xaa; 1024],
                }])
            }) {
                Ok(false) => break,
                Err(_) => {
                    assert!(!handle.drive(|_| Ok(Vec::new())).unwrap());
                    break;
                }
                Ok(true) => thread::sleep(Duration::from_millis(10)),
            }
        }
        peer.join().unwrap();
        link.join();
        assert!(!stop.is_stopped(), "drive() write failure must not set the caller's Stop");
        assert!(!handle.drive(|_| Ok(Vec::new())).unwrap());
    }
}
