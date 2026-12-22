//! Threaded TCP bridge between a USB/IP server (`usbipd-win`) and QEMU's `usb-redir` chardev.
//!
//! Architecture (single-owner actor):
//! 1. [`UsbBridge::start`] connects to the USB/IP server, imports `bus_id`, fetches the device's
//!    configuration descriptors synchronously, binds an ephemeral loopback listener for QEMU, and
//!    spawns the actor thread (`usb-bridge-<bus_id>`).
//! 2. The caller hot-plugs QEMU onto [`UsbBridge::listen_addr`] via QMP `chardev-add` +
//!    `device_add`.
//! 3. Once QEMU connects, the actor spawns two thin reader threads (`usb-qemu-in`, `usb-ip-in`)
//!    feeding a bounded [`BridgeEvent`] channel. The actor exclusively owns [`BridgeState`], the
//!    outbound `usb-redir` [`Codec`], and both TCP write halves, so `USBIP_CMD_UNLINK` can never
//!    overtake `USBIP_CMD_SUBMIT` and multi-packet QEMU batches never interleave.
//! 4. Dropping [`UsbBridge`] (or calling [`UsbBridge::stop`]) shuts down both sockets immediately
//!    via unlocked shutdown handles (unblocking even stalled writes) and joins all threads,
//!    returning the physical USB device to Windows at once.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nac_link::usbredir::{Codec, GuestPacket, HostPacket, MAX_PACKET, Setup};

use crate::backend::BridgeStatus;

use super::descriptor::{Configuration, configuration_total_length, parse_configuration};
use super::state::{BridgeAction, BridgeState};
use super::usbip::{
    CmdSubmit, Direction, ImportedDevice, OP_REP_HEADER_LEN, URB_HEADER_LEN, USBIP_DEVICE_LEN,
    UsbIpError, UsbIpReply, check_op_rep_import_header, decode_imported_device,
    decode_reply_header, encode_cmd_submit, encode_cmd_unlink, encode_op_req_import, seqnum_is_in,
};

/// Version string announced in our `usb-redir` `hello`.
const REDIR_VERSION: &str = "nactwin-usb 1";
/// Timeout when connecting to `usbipd-win`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for the `OP_REQ_IMPORT` handshake, initial descriptor reads, and socket writes.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout waiting for QEMU's `usb-redir` chardev to connect after QMP hot-plug.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);
/// Poll slice so blocking reads and connects notice shutdown promptly.
const POLL_TIMEOUT: Duration = Duration::from_millis(200);
/// Maximum number of USB configurations fetched at attach time.
const MAX_CONFIGURATIONS: u8 = 8;
/// Maximum raw configuration descriptor size accepted at attach time (16 KiB).
const MAX_CONFIG_DESC: usize = 16 * 1024;
/// Upper bound on unread `usb-redir` bytes buffered from QEMU.
const MAX_READ_BUFFER: usize = (MAX_PACKET as usize) * 2;
/// Upper bound on queued events between reader threads and the actor loop (count).
const EVENT_QUEUE_MAX_ITEMS: usize = 64;
/// Upper bound on queued payload bytes between reader threads and the actor loop (4 MiB).
const EVENT_QUEUE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Failure while starting a [`UsbBridge`].
#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("USB attach cancelled by shutdown")]
    Cancelled,
    #[error("connecting to USB/IP server at {addr}: {source}")]
    Connect { addr: SocketAddr, source: io::Error },
    #[error("USB/IP protocol error: {0}")]
    UsbIp(#[from] UsbIpError),
    #[error("I/O error during USB attach ({what}): {source}")]
    Io { what: &'static str, source: io::Error },
}

enum BridgeEvent {
    Guest(GuestPacket),
    QemuClosed(Option<String>),
    UsbIp(UsbIpReply),
    UsbIpClosed(Option<String>),
}

impl BridgeEvent {
    fn payload_bytes(&self) -> usize {
        match self {
            Self::Guest(
                GuestPacket::Control { data, .. }
                | GuestPacket::Bulk { data, .. }
                | GuestPacket::Interrupt { data, .. },
            )
            | Self::UsbIp(UsbIpReply::Submit { data, .. }) => data.len(),
            Self::Guest(_)
            | Self::UsbIp(UsbIpReply::Unlink { .. })
            | Self::QemuClosed(_)
            | Self::UsbIpClosed(_) => 0,
        }
    }
}

struct QueueInner {
    items: VecDeque<(BridgeEvent, usize)>,
    bytes: usize,
    closed: bool,
}

/// Event queue bounded by both item count ([`EVENT_QUEUE_MAX_ITEMS`]) and total payload bytes
/// ([`EVENT_QUEUE_MAX_BYTES`]). Closing the queue wakes all blocked senders and the receiver
/// immediately so shutdown never polls or deadlocks.
struct EventQueue {
    inner: Mutex<QueueInner>,
    not_full: Condvar,
    not_empty: Condvar,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            inner: Mutex::new(QueueInner { items: VecDeque::new(), bytes: 0, closed: false }),
            not_full: Condvar::new(),
            not_empty: Condvar::new(),
        }
    }

    fn push(&self, event: BridgeEvent) -> Result<(), ()> {
        let cost = event.payload_bytes();
        let mut inner = lock(&self.inner);
        while !inner.closed
            && (inner.items.len() >= EVENT_QUEUE_MAX_ITEMS
                || (!inner.items.is_empty()
                    && inner.bytes.saturating_add(cost) > EVENT_QUEUE_MAX_BYTES))
        {
            inner = self.not_full.wait(inner).unwrap_or_else(PoisonError::into_inner);
        }
        if inner.closed {
            return Err(());
        }
        inner.bytes = inner.bytes.saturating_add(cost);
        inner.items.push_back((event, cost));
        self.not_empty.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<BridgeEvent> {
        let mut inner = lock(&self.inner);
        while inner.items.is_empty() && !inner.closed {
            inner = self.not_empty.wait(inner).unwrap_or_else(PoisonError::into_inner);
        }
        let (event, cost) = inner.items.pop_front()?;
        inner.bytes = inner.bytes.saturating_sub(cost);
        self.not_full.notify_all();
        Some(event)
    }

    fn close(&self) {
        let mut inner = lock(&self.inner);
        inner.closed = true;
        inner.items.clear();
        inner.bytes = 0;
        self.not_full.notify_all();
        self.not_empty.notify_all();
    }
}

/// Shared coordination handles kept outside the actor's writer ownership so [`UsbBridge::stop`]
/// can unblock stalled reads, writes, and queue sends instantaneously.
struct Shared {
    stopped: AtomicBool,
    status: Mutex<BridgeStatus>,
    queue: EventQueue,
    usbip_shutdown: TcpStream,
    qemu_shutdown: Mutex<Option<TcpStream>>,
}

impl Shared {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Registers QEMU's shutdown handle atomically with respect to [`Self::shutdown_sockets`],
    /// returning `false` if the bridge has already been stopped.
    fn register_qemu(&self, stream: TcpStream) -> bool {
        let mut slot = lock(&self.qemu_shutdown);
        if self.is_stopped() {
            return false;
        }
        *slot = Some(stream);
        true
    }

    fn shutdown_sockets(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.queue.close();
        let _ = self.usbip_shutdown.shutdown(Shutdown::Both);
        if let Some(stream) = lock(&self.qemu_shutdown).as_ref() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// An active host-side bridge for one physical USB device. Dropping it detaches and joins all
/// threads.
pub struct UsbBridge {
    #[cfg(test)]
    device: ImportedDevice,
    listen_addr: SocketAddr,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl UsbBridge {
    /// Connects to the USB/IP server at `usbip_addr`, imports `bus_id`, fetches its configuration
    /// descriptors, binds an ephemeral loopback listener for QEMU, and starts the bridge actor.
    ///
    /// Every blocking network step checks `shutdown` at [`POLL_TIMEOUT`] intervals so closing the
    /// host app aborts an in-progress attach promptly instead of stalling the UI thread.
    pub fn start(
        usbip_addr: SocketAddr,
        bus_id: &str,
        shutdown: &AtomicBool,
    ) -> Result<Self, BridgeError> {
        let mut usbip = connect_interruptible(usbip_addr, CONNECT_TIMEOUT, shutdown)?;
        let _ = usbip.set_nodelay(true);
        usbip
            .set_read_timeout(Some(POLL_TIMEOUT))
            .map_err(|source| BridgeError::Io { what: "setting USB/IP read timeout", source })?;
        usbip
            .set_write_timeout(Some(IO_TIMEOUT))
            .map_err(|source| BridgeError::Io { what: "setting USB/IP write timeout", source })?;

        let req = encode_op_req_import(bus_id)?;
        usbip
            .write_all(&req)
            .map_err(|source| BridgeError::Io { what: "sending OP_REQ_IMPORT", source })?;

        let import_deadline = Instant::now() + IO_TIMEOUT;
        let is_stopped = || shutdown.load(Ordering::SeqCst);
        let mut rep_hdr = [0u8; OP_REP_HEADER_LEN];
        read_exact(&mut usbip, &mut rep_hdr, Some(import_deadline), &is_stopped)
            .map_err(|err| classify_start_io("reading OP_REP_IMPORT header", shutdown, err))?;
        check_op_rep_import_header(&rep_hdr)?;

        let mut dev_body = vec![0u8; USBIP_DEVICE_LEN];
        read_exact(&mut usbip, &mut dev_body, Some(import_deadline), &is_stopped)
            .map_err(|err| classify_start_io("reading OP_REP_IMPORT device", shutdown, err))?;
        let device = decode_imported_device(&dev_body)?;

        let configurations = fetch_configurations(&mut usbip, &device, shutdown)?;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|source| BridgeError::Io { what: "binding usbredir listener", source })?;
        listener
            .set_nonblocking(true)
            .map_err(|source| BridgeError::Io { what: "configuring listener", source })?;
        let listen_addr = listener
            .local_addr()
            .map_err(|source| BridgeError::Io { what: "reading listener address", source })?;

        let usbip_reader = usbip
            .try_clone()
            .map_err(|source| BridgeError::Io { what: "cloning USB/IP reader socket", source })?;
        usbip_reader
            .set_read_timeout(Some(POLL_TIMEOUT))
            .map_err(|source| BridgeError::Io { what: "setting USB/IP poll timeout", source })?;
        let usbip_shutdown = usbip
            .try_clone()
            .map_err(|source| BridgeError::Io { what: "cloning USB/IP shutdown handle", source })?;

        let shared = Arc::new(Shared {
            stopped: AtomicBool::new(false),
            status: Mutex::new(BridgeStatus::Connecting),
            queue: EventQueue::new(),
            usbip_shutdown,
            qemu_shutdown: Mutex::new(None),
        });

        let state = BridgeState::new(device.clone(), configurations);
        let worker_shared = Arc::clone(&shared);
        let thread_name = format!("usb-bridge-{bus_id}");
        let worker = thread::Builder::new()
            .name(thread_name)
            .spawn(move || run_bridge(worker_shared, listener, state, usbip, usbip_reader))
            .map_err(|source| BridgeError::Io { what: "spawning bridge thread", source })?;

        Ok(Self {
            #[cfg(test)]
            device,
            listen_addr,
            shared,
            worker: Some(worker),
        })
    }

    /// Loopback TCP address QEMU's `usb-redir` chardev should connect to.
    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    /// Metadata reported by `usbipd-win` when the device was imported.
    #[cfg(test)]
    pub fn device(&self) -> &ImportedDevice {
        &self.device
    }

    /// Current status of the bridge (non-blocking).
    pub fn status(&self) -> BridgeStatus {
        lock(&self.shared.status).clone()
    }

    /// Stops the bridge, shuts down both sockets immediately (releasing the physical device back
    /// to Windows), and joins its threads.
    pub fn stop(&mut self) {
        self.shared.shutdown_sockets();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for UsbBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

fn connect_interruptible(
    addr: SocketAddr,
    timeout: Duration,
    shutdown: &AtomicBool,
) -> Result<TcpStream, BridgeError> {
    let deadline = Instant::now() + timeout;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return Err(BridgeError::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(BridgeError::Connect {
                addr,
                source: io::Error::from(io::ErrorKind::TimedOut),
            });
        }
        match TcpStream::connect_timeout(&addr, remaining.min(POLL_TIMEOUT)) {
            Ok(stream) => return Ok(stream),
            Err(err) if err.kind() == io::ErrorKind::TimedOut => continue,
            Err(source) => return Err(BridgeError::Connect { addr, source }),
        }
    }
}

fn classify_start_io(what: &'static str, shutdown: &AtomicBool, source: io::Error) -> BridgeError {
    if shutdown.load(Ordering::SeqCst) {
        BridgeError::Cancelled
    } else {
        BridgeError::Io { what, source }
    }
}

/// Reads exactly `buf.len()` bytes while checking `is_stopped` and an optional `deadline`.
///
/// Maps an intentional stop to [`io::ErrorKind::Interrupted`] and peer EOF to
/// [`io::ErrorKind::UnexpectedEof`]; callers check `is_stopped()` once when classifying errors.
fn read_exact(
    stream: &mut TcpStream,
    buf: &mut [u8],
    deadline: Option<Instant>,
    is_stopped: &impl Fn() -> bool,
) -> io::Result<()> {
    let mut read = 0;
    while read < buf.len() {
        if is_stopped() {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
        match stream.read(&mut buf[read..]) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(n) => read += n,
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

/// Context tag used for reading USB/IP reply headers so `read_usbip_loop` can distinguish clean
/// boundary EOF from mid-reply truncation without duplicating string literals.
const READING_USBIP_HEADER: &str = "reading USB/IP reply header";

/// Reads and frames one complete USB/IP reply (header, IN payload if `seqnum` is odd, and any
/// trailing isochronous descriptor table) using [`read_exact`].
fn read_usbip_reply(
    stream: &mut TcpStream,
    deadline: Option<Instant>,
    is_stopped: &impl Fn() -> bool,
) -> Result<UsbIpReply, BridgeError> {
    let mut hdr_bytes = [0u8; URB_HEADER_LEN];
    read_exact(stream, &mut hdr_bytes, deadline, is_stopped)
        .map_err(|source| BridgeError::Io { what: READING_USBIP_HEADER, source })?;
    let (header, iso_bytes) = decode_reply_header(&hdr_bytes)?;
    match header {
        UsbIpReply::Unlink { seqnum, status } => Ok(UsbIpReply::Unlink { seqnum, status }),
        UsbIpReply::Submit { seqnum, status, actual_length, .. } => {
            let mut data = Vec::new();
            if seqnum_is_in(seqnum) && actual_length > 0 {
                data.resize(actual_length as usize, 0);
                read_exact(stream, &mut data, deadline, is_stopped).map_err(|source| {
                    BridgeError::Io { what: "reading USB/IP IN payload", source }
                })?;
            }
            if iso_bytes > 0 {
                let mut discard = [0u8; 4096];
                let mut remaining = iso_bytes;
                while remaining > 0 {
                    let chunk = remaining.min(discard.len());
                    read_exact(stream, &mut discard[..chunk], deadline, is_stopped).map_err(
                        |source| BridgeError::Io {
                            what: "draining USB/IP ISO descriptors",
                            source,
                        },
                    )?;
                    remaining -= chunk;
                }
            }
            Ok(UsbIpReply::Submit { seqnum, status, actual_length, data })
        }
    }
}

/// Fetches every configuration descriptor of `device` synchronously over the USB/IP socket before
/// handing the socket to the concurrent bridge threads.
///
/// Transport errors, shutdown, and the shared [`IO_TIMEOUT`] deadline abort attach immediately;
/// USB-level non-zero URB statuses (e.g. a device stalling an optional secondary configuration) are
/// logged and skipped.
fn fetch_configurations(
    usbip: &mut TcpStream,
    device: &ImportedDevice,
    shutdown: &AtomicBool,
) -> Result<Vec<Configuration>, BridgeError> {
    let count = device.num_configurations.clamp(1, MAX_CONFIGURATIONS);
    let deadline = Instant::now() + IO_TIMEOUT;
    // Odd seqnums in the upper range so IN direction encoding matches the steady-state reader.
    let mut seqnums = (0x7000_0001u32..).step_by(2);
    let mut configs = Vec::new();
    for index in 0..count {
        let Some(seq) = seqnums.next() else { break };
        let Some(header) =
            get_config_descriptor(usbip, device.devid(), seq, index, 9, deadline, shutdown)?
        else {
            continue;
        };
        let total = match configuration_total_length(&header) {
            Ok(len) => usize::from(len).min(MAX_CONFIG_DESC) as u16,
            Err(err) => {
                log::warn!("usb: invalid config {index} header: {err}");
                continue;
            }
        };
        let Some(seq) = seqnums.next() else { break };
        let Some(full) =
            get_config_descriptor(usbip, device.devid(), seq, index, total, deadline, shutdown)?
        else {
            continue;
        };
        match parse_configuration(&full) {
            Ok(cfg) => configs.push(cfg),
            Err(err) => log::warn!("usb: parsing config {index} failed: {err}"),
        }
    }
    Ok(configs)
}

/// Issues a single `GET_DESCRIPTOR(CONFIGURATION, index, length)` Control IN URB on EP0.
///
/// Returns `Ok(None)` when the device stalls or reports a non-zero USB-level URB status, and
/// `Err(...)` on fatal transport/framing errors or shutdown.
fn get_config_descriptor(
    usbip: &mut TcpStream,
    devid: u32,
    seqnum: u32,
    index: u8,
    length: u16,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<Option<Vec<u8>>, BridgeError> {
    if shutdown.load(Ordering::SeqCst) {
        return Err(BridgeError::Cancelled);
    }
    let setup = Setup {
        request_type: 0x80,
        request: 0x06,
        value: 0x0200 | u16::from(index),
        index: 0,
        length,
    };
    let cmd = CmdSubmit {
        seqnum,
        devid,
        direction: Direction::In,
        endpoint: 0,
        transfer_flags: 0,
        transfer_buffer_length: u32::from(length),
        interval: 0,
        setup: setup.to_wire(),
        data: Vec::new(),
    };
    let wire = encode_cmd_submit(&cmd)?;
    usbip
        .write_all(&wire)
        .map_err(|source| BridgeError::Io { what: "sending descriptor request", source })?;
    let reply = read_usbip_reply(usbip, Some(deadline), &|| shutdown.load(Ordering::SeqCst))
        .map_err(
            |err| if shutdown.load(Ordering::SeqCst) { BridgeError::Cancelled } else { err },
        )?;
    match reply {
        UsbIpReply::Submit { seqnum: reply_seq, status, data, .. } => {
            if reply_seq != seqnum {
                return Err(BridgeError::Io {
                    what: "mismatched descriptor reply seqnum",
                    source: io::Error::other(format!("expected seqnum {seqnum}, got {reply_seq}")),
                });
            }
            if status != 0 {
                log::warn!("usb: config {index} ({length} B) URB failed (status {status})");
                return Ok(None);
            }
            Ok(Some(data))
        }
        UsbIpReply::Unlink { .. } => Err(BridgeError::Io {
            what: "unexpected unlink during descriptor fetch",
            source: io::Error::other("unexpected USBIP_RET_UNLINK"),
        }),
    }
}

/// Accepts QEMU's `usb-redir` chardev connection, configures timeouts, registers its shutdown
/// handle, and sends our initial `hello` packet.
fn open_qemu_link(
    shared: &Shared,
    listener: &TcpListener,
) -> Result<(TcpStream, TcpStream), String> {
    let mut qemu_writer = accept_qemu(shared, listener)?;
    let _ = qemu_writer.set_nodelay(true);
    qemu_writer
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|err| format!("configuring QEMU write timeout: {err}"))?;
    let qemu_reader =
        qemu_writer.try_clone().map_err(|err| format!("cloning QEMU socket: {err}"))?;
    let qemu_shutdown =
        qemu_writer.try_clone().map_err(|err| format!("cloning QEMU shutdown handle: {err}"))?;
    if !shared.register_qemu(qemu_shutdown) {
        return Err("detached".to_owned());
    }
    qemu_reader
        .set_read_timeout(Some(POLL_TIMEOUT))
        .map_err(|err| format!("configuring QEMU socket: {err}"))?;
    let hello = Codec::default().encode(&HostPacket::Hello { version: REDIR_VERSION });
    qemu_writer.write_all(&hello).map_err(|err| format!("sending usbredir hello: {err}"))?;
    Ok((qemu_writer, qemu_reader))
}

fn run_bridge(
    shared: Arc<Shared>,
    listener: TcpListener,
    mut state: BridgeState,
    mut usbip_writer: TcpStream,
    usbip_reader: TcpStream,
) {
    let mut readers = Vec::with_capacity(2);
    let reason = (|| -> Result<String, String> {
        let (mut qemu_writer, qemu_reader) = open_qemu_link(&shared, &listener)?;
        let qemu_shared = Arc::clone(&shared);
        readers.push(
            thread::Builder::new()
                .name("usb-qemu-in".into())
                .spawn(move || read_qemu_loop(&qemu_shared, qemu_reader))
                .map_err(|err| format!("spawning QEMU reader: {err}"))?,
        );
        let ip_shared = Arc::clone(&shared);
        readers.push(
            thread::Builder::new()
                .name("usb-ip-in".into())
                .spawn(move || read_usbip_loop(&ip_shared, usbip_reader))
                .map_err(|err| format!("spawning USB/IP reader: {err}"))?,
        );
        let mut encode_codec = Codec::default();
        Ok(actor_loop(&shared, &mut state, &mut encode_codec, &mut qemu_writer, &mut usbip_writer))
    })()
    .unwrap_or_else(|err| err);

    // Close the event queue and sockets BEFORE joining so any reader blocked in `queue.push` or
    // `stream.read` unblocks immediately.
    shared.shutdown_sockets();
    for handle in readers {
        let _ = handle.join();
    }
    set_detached(&shared, &reason);
}

fn actor_loop(
    shared: &Shared,
    state: &mut BridgeState,
    codec: &mut Codec,
    qemu_writer: &mut TcpStream,
    usbip_writer: &mut TcpStream,
) -> String {
    while let Some(event) = shared.queue.pop() {
        match event {
            BridgeEvent::Guest(packet) => {
                if let GuestPacket::Hello { capabilities, .. } = &packet {
                    codec.accept_peer(*capabilities);
                    *lock(&shared.status) = BridgeStatus::Attached;
                }
                let actions = state.on_guest_packet(packet);
                if let Err(err) = dispatch(codec, qemu_writer, usbip_writer, actions) {
                    return format!("write failed: {err}");
                }
            }
            BridgeEvent::UsbIp(reply) => {
                let actions = state.on_usbip_reply(reply);
                if let Err(err) = dispatch(codec, qemu_writer, usbip_writer, actions) {
                    return format!("write failed: {err}");
                }
            }
            BridgeEvent::UsbIpClosed(detail) => {
                let reason = match detail {
                    Some(err) => format!("device disconnected ({err})"),
                    None => "device unplugged".to_owned(),
                };
                log::info!("usb: {reason}");
                if codec.capabilities().is_some() {
                    let disconnect = codec.encode(&HostPacket::DeviceDisconnect);
                    let _ = qemu_writer.write_all(&disconnect);
                }
                return reason;
            }
            BridgeEvent::QemuClosed(detail) => {
                return match detail {
                    Some(err) => format!("QEMU link ended: {err}"),
                    None => "detached".to_owned(),
                };
            }
        }
    }
    "detached".to_owned()
}

/// Waits for QEMU's `usb-redir` chardev to connect. Uses non-blocking `accept` with a short sleep
/// because `std::net::TcpListener` has no accept timeout and cannot be cancelled across threads on
/// Windows without opening a loopback self-connection.
fn accept_qemu(shared: &Shared, listener: &TcpListener) -> Result<TcpStream, String> {
    let deadline = Instant::now() + ACCEPT_TIMEOUT;
    while !shared.is_stopped() {
        match listener.accept() {
            Ok((stream, _)) => {
                stream
                    .set_nonblocking(false)
                    .map_err(|err| format!("configuring accepted QEMU socket: {err}"))?;
                return Ok(stream);
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err("timed out waiting for QEMU".to_owned());
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                log::warn!("usb: accepting QEMU connection failed: {err}");
                return Err(format!("accepting QEMU connection: {err}"));
            }
        }
    }
    Err("detached".to_owned())
}

fn read_qemu_loop(shared: &Shared, mut reader: TcpStream) {
    let mut codec = Codec::default();
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let result = (|| -> io::Result<()> {
        while !shared.is_stopped() {
            let Some(n) = read_some(&mut reader, &mut chunk)? else { continue };
            if n == 0 {
                return Ok(());
            }
            if buffer.len() + n > MAX_READ_BUFFER {
                return Err(io::Error::other("usbredir input buffer exceeded limit"));
            }
            buffer.extend_from_slice(&chunk[..n]);
            while let Some(packet) = codec.decode(&mut buffer).map_err(io::Error::other)? {
                if shared.queue.push(BridgeEvent::Guest(packet)).is_err() {
                    return Ok(());
                }
            }
        }
        Ok(())
    })();
    if !shared.is_stopped() {
        let detail = result.err().map(|e| e.to_string());
        let _ = shared.queue.push(BridgeEvent::QemuClosed(detail));
    }
}

fn read_usbip_loop(shared: &Shared, mut reader: TcpStream) {
    let result = (|| -> Result<(), BridgeError> {
        while !shared.is_stopped() {
            let reply = read_usbip_reply(&mut reader, None, &|| shared.is_stopped())?;
            if shared.queue.push(BridgeEvent::UsbIp(reply)).is_err() {
                return Ok(());
            }
        }
        Ok(())
    })();

    if !shared.is_stopped() {
        let detail = match result {
            Ok(()) => None,
            Err(BridgeError::Io { what: READING_USBIP_HEADER, ref source })
                if source.kind() == io::ErrorKind::UnexpectedEof =>
            {
                None
            }
            Err(err) => Some(err.to_string()),
        };
        let _ = shared.queue.push(BridgeEvent::UsbIpClosed(detail));
    }
}

fn dispatch(
    codec: &Codec,
    qemu_writer: &mut TcpStream,
    usbip_writer: &mut TcpStream,
    actions: Vec<BridgeAction>,
) -> io::Result<()> {
    for action in actions {
        match action {
            BridgeAction::Qemu(packet) => {
                let bytes = codec.encode(&packet);
                qemu_writer.write_all(&bytes)?;
            }
            BridgeAction::Submit(cmd) => {
                let bytes = encode_cmd_submit(&cmd).map_err(io::Error::other)?;
                usbip_writer.write_all(&bytes)?;
            }
            BridgeAction::Unlink(cmd) => {
                let bytes = encode_cmd_unlink(&cmd);
                usbip_writer.write_all(&bytes)?;
            }
        }
    }
    Ok(())
}

fn read_some(stream: &mut TcpStream, buf: &mut [u8]) -> io::Result<Option<usize>> {
    match stream.read(buf) {
        Ok(n) => Ok(Some(n)),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

fn set_detached(shared: &Shared, reason: &str) {
    let mut status = lock(&shared.status);
    if !matches!(*status, BridgeStatus::Detached(_)) {
        *status = BridgeStatus::Detached(reason.to_owned());
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::super::usbip::{OP_REP_IMPORT, USBIP_RET_SUBMIT, USBIP_VERSION};
    use nac_link::testing::{accept, accept_within};

    use super::*;

    fn spawn_fake_usbip_server(close_after_first_bulk: bool) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut stream = accept(&listener);
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut req = [0u8; 40];
            stream.read_exact(&mut req).unwrap();
            assert_eq!(&req[8..11], b"1-4");

            let mut rep = Vec::with_capacity(OP_REP_HEADER_LEN + USBIP_DEVICE_LEN);
            rep.extend_from_slice(&USBIP_VERSION.to_be_bytes());
            rep.extend_from_slice(&OP_REP_IMPORT.to_be_bytes());
            rep.extend_from_slice(&0u32.to_be_bytes());
            let mut dev = vec![0u8; USBIP_DEVICE_LEN];
            dev[256..260].copy_from_slice(b"1-4\0");
            dev[288..292].copy_from_slice(&1u32.to_be_bytes());
            dev[292..296].copy_from_slice(&4u32.to_be_bytes());
            dev[296..300].copy_from_slice(&3u32.to_be_bytes()); // High
            dev[300..302].copy_from_slice(&0x1209u16.to_be_bytes());
            dev[302..304].copy_from_slice(&0x0001u16.to_be_bytes());
            dev[309] = 1;
            dev[310] = 1;
            dev[311] = 1;
            rep.extend_from_slice(&dev);
            stream.write_all(&rep).unwrap();

            let mut cfg_desc = Vec::new();
            cfg_desc.extend_from_slice(&[9, 0x02, 32, 0, 1, 1, 0, 0x80, 50]);
            cfg_desc.extend_from_slice(&[9, 0x04, 0, 0, 2, 0x08, 0x06, 0x50, 0]);
            cfg_desc.extend_from_slice(&[7, 0x05, 0x81, 0x02, 0x00, 0x02, 0]);
            cfg_desc.extend_from_slice(&[7, 0x05, 0x02, 0x02, 0x00, 0x02, 0]);

            loop {
                let mut hdr = [0u8; URB_HEADER_LEN];
                if stream.read_exact(&mut hdr).is_err() {
                    break;
                }
                let seqnum = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
                let ep = u32::from_be_bytes(hdr[16..20].try_into().unwrap());
                let len = u32::from_be_bytes(hdr[24..28].try_into().unwrap()) as usize;
                let data: Vec<u8> = if ep == 0 {
                    cfg_desc[..len.min(cfg_desc.len())].to_vec()
                } else {
                    b"hello-usb".to_vec()
                };
                let mut ret = [0u8; URB_HEADER_LEN];
                ret[0..4].copy_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
                ret[4..8].copy_from_slice(&seqnum.to_be_bytes());
                ret[24..28].copy_from_slice(&(data.len() as u32).to_be_bytes());
                if stream.write_all(&ret).is_err() || stream.write_all(&data).is_err() {
                    break;
                }
                if ep != 0 && close_after_first_bulk {
                    break;
                }
            }
        });
        (addr, handle)
    }

    fn read_redir_packet(stream: &mut TcpStream, header_len: usize) -> (u32, u64, Vec<u8>) {
        let mut head = vec![0u8; header_len];
        stream.read_exact(&mut head).unwrap();
        let kind = u32::from_le_bytes(head[0..4].try_into().unwrap());
        let len = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
        let id = if header_len == 16 {
            u64::from_le_bytes(head[8..16].try_into().unwrap())
        } else {
            u64::from(u32::from_le_bytes(head[8..12].try_into().unwrap()))
        };
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).unwrap();
        (kind, id, body)
    }

    fn send_qemu_hello(qemu: &mut TcpStream) {
        let mut hello_body = vec![0u8; 64];
        hello_body[..9].copy_from_slice(b"qemu 11.2");
        hello_body.extend_from_slice(&0b1111_0110u32.to_le_bytes());
        let mut hello = Vec::new();
        hello.extend_from_slice(&0u32.to_le_bytes());
        hello.extend_from_slice(&(hello_body.len() as u32).to_le_bytes());
        hello.extend_from_slice(&0u32.to_le_bytes());
        hello.extend_from_slice(&hello_body);
        qemu.write_all(&hello).unwrap();
    }

    #[test]
    fn bridges_usbip_device_to_fake_qemu_and_stops_cleanly() {
        let (usbip_addr, server) = spawn_fake_usbip_server(false);
        let shutdown = AtomicBool::new(false);
        let mut bridge = UsbBridge::start(usbip_addr, "1-4", &shutdown).unwrap();
        assert_eq!(bridge.device().vendor_id, 0x1209);

        let mut qemu = TcpStream::connect(bridge.listen_addr()).unwrap();
        qemu.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        assert_eq!(read_redir_packet(&mut qemu, 12).0, 0);
        send_qemu_hello(&mut qemu);

        let kinds: Vec<u32> = (0..3).map(|_| read_redir_packet(&mut qemu, 16).0).collect();
        assert_eq!(kinds, [5, 4, 1]);
        assert_eq!(bridge.status(), BridgeStatus::Attached);

        // Send a Bulk IN request on endpoint 0x81 (id 77).
        let bulk_body = [0x81u8, 0, 64, 0, 0, 0, 0, 0, 0, 0];
        let mut bulk = Vec::new();
        bulk.extend_from_slice(&101u32.to_le_bytes());
        bulk.extend_from_slice(&(bulk_body.len() as u32).to_le_bytes());
        bulk.extend_from_slice(&77u64.to_le_bytes());
        bulk.extend_from_slice(&bulk_body);
        qemu.write_all(&bulk).unwrap();

        let (kind, id, body) = read_redir_packet(&mut qemu, 16);
        assert_eq!((kind, id), (101, 77));
        assert_eq!(&body[10..], b"hello-usb");

        let started = Instant::now();
        bridge.stop();
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(qemu);
        server.join().unwrap();
    }

    #[test]
    fn clean_usbip_eof_sends_device_disconnect_and_reports_unplugged() {
        let (usbip_addr, server) = spawn_fake_usbip_server(true);
        let shutdown = AtomicBool::new(false);
        let bridge = UsbBridge::start(usbip_addr, "1-4", &shutdown).unwrap();

        let mut qemu = TcpStream::connect(bridge.listen_addr()).unwrap();
        qemu.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(read_redir_packet(&mut qemu, 12).0, 0);
        send_qemu_hello(&mut qemu);
        for _ in 0..3 {
            let _ = read_redir_packet(&mut qemu, 16);
        }

        // Trigger one bulk transfer, after which the fake server closes the TCP stream cleanly.
        let bulk_body = [0x81u8, 0, 64, 0, 0, 0, 0, 0, 0, 0];
        let mut bulk = Vec::new();
        bulk.extend_from_slice(&101u32.to_le_bytes());
        bulk.extend_from_slice(&(bulk_body.len() as u32).to_le_bytes());
        bulk.extend_from_slice(&1u64.to_le_bytes());
        bulk.extend_from_slice(&bulk_body);
        qemu.write_all(&bulk).unwrap();
        assert_eq!(read_redir_packet(&mut qemu, 16).0, 101);

        // Next packet from the bridge must be DeviceDisconnect (kind 2).
        let (kind, _, _) = read_redir_packet(&mut qemu, 16);
        assert_eq!(kind, 2, "expected DeviceDisconnect on clean USB/IP EOF");

        let deadline = Instant::now() + Duration::from_secs(3);
        while !matches!(bridge.status(), BridgeStatus::Detached(_)) {
            assert!(Instant::now() < deadline, "status never became Detached");
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(bridge.status(), BridgeStatus::Detached("device unplugged".into()));
        server.join().unwrap();
    }

    #[test]
    fn start_aborts_promptly_when_shutdown_fires_during_stalled_import() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let _stream = accept_within(&listener, Duration::from_secs(5));
            // Hold socket open without replying so UsbBridge::start blocks in OP_REP_IMPORT.
            thread::sleep(Duration::from_secs(2));
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&shutdown);
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            trigger.store(true, Ordering::SeqCst);
        });

        let started = Instant::now();
        let err = match UsbBridge::start(addr, "1-4", &shutdown) {
            Ok(_) => panic!("expected Cancelled"),
            Err(err) => err,
        };
        assert!(matches!(err, BridgeError::Cancelled), "unexpected {err:?}");
        assert!(started.elapsed() < Duration::from_secs(1), "stalled for {:?}", started.elapsed());

        cancel_thread.join().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn event_queue_enforces_byte_cap_and_close_unblocks_sender() {
        let queue = Arc::new(EventQueue::new());
        // Four 1 MiB payloads fill EVENT_QUEUE_MAX_BYTES (4 MiB).
        for i in 0..4u32 {
            queue
                .push(BridgeEvent::UsbIp(UsbIpReply::Submit {
                    seqnum: i * 2 + 1,
                    status: 0,
                    actual_length: 1 << 20,
                    data: vec![0u8; 1 << 20],
                }))
                .unwrap();
        }
        // A fifth 1 MiB push blocks until close() wakes it with Err(()).
        let q_sender = Arc::clone(&queue);
        let blocked = thread::spawn(move || {
            q_sender.push(BridgeEvent::UsbIp(UsbIpReply::Submit {
                seqnum: 9,
                status: 0,
                actual_length: 1 << 20,
                data: vec![0u8; 1 << 20],
            }))
        });
        thread::sleep(Duration::from_millis(50));
        queue.close();
        assert_eq!(blocked.join().unwrap(), Err(()));
        assert!(queue.pop().is_none());
    }

    #[test]
    fn event_queue_enforces_item_cap_and_unblocks_when_popped() {
        let queue = Arc::new(EventQueue::new());
        for i in 0..EVENT_QUEUE_MAX_ITEMS as u32 {
            queue.push(BridgeEvent::UsbIp(UsbIpReply::Unlink { seqnum: i, status: 0 })).unwrap();
        }
        let q_sender = Arc::clone(&queue);
        let sender = thread::spawn(move || {
            q_sender.push(BridgeEvent::UsbIp(UsbIpReply::Unlink { seqnum: 999, status: 0 }))
        });
        thread::sleep(Duration::from_millis(50));
        assert!(queue.pop().is_some());
        assert_eq!(sender.join().unwrap(), Ok(()));
    }
}
