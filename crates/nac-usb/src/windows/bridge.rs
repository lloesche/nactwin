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

use nac_iphone::{PairingStore, PhoneAddress, Route};
use nac_link::Stop;
use nac_link::usb_descriptor::{Configuration, configuration_total_length, parse_configuration};
use nac_link::usbip::{
    self, ClientError, CmdSubmit, Direction, ImportedDevice, UsbIpError, UsbIpReply,
    encode_cmd_submit, encode_cmd_unlink,
};
use nac_link::usbredir::{Codec, GuestPacket, HostPacket, MAX_PACKET, Setup};

use crate::backend::{BridgeStatus, CarPlay};

use super::state::{BridgeAction, BridgeState};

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
    #[error("USB/IP server ({what}): {source}")]
    Server { what: &'static str, source: ClientError },
    #[error("I/O error during USB attach ({what}): {source}")]
    Io { what: &'static str, source: io::Error },
}

enum BridgeEvent {
    Guest(GuestPacket),
    QemuClosed(Option<String>),
    UsbIp(UsbIpReply),
    UsbIpEnded(ClientError),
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
            | Self::UsbIpEnded(_) => 0,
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
    /// Ends the bridge of an iPhone that switched roles.
    stop_iphone: Stop,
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
        self.stop_iphone.stop();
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
        carplay: Option<&CarPlay>,
        shutdown: &AtomicBool,
    ) -> Result<Self, BridgeError> {
        let usbip = connect_interruptible(usbip_addr, CONNECT_TIMEOUT, shutdown)?;
        let _ = usbip.set_nodelay(true);
        usbip
            .set_read_timeout(Some(POLL_TIMEOUT))
            .map_err(|source| BridgeError::Io { what: "setting USB/IP read timeout", source })?;
        usbip
            .set_write_timeout(Some(IO_TIMEOUT))
            .map_err(|source| BridgeError::Io { what: "setting USB/IP write timeout", source })?;

        let device = usbip::import(&mut starting(&usbip, shutdown), bus_id)
            .map_err(|err| start_error("importing the device", shutdown, err))?;
        let configurations = fetch_configurations(&usbip, &device, shutdown)?;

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
            stop_iphone: Stop::new(),
            status: Mutex::new(BridgeStatus::Connecting),
            queue: EventQueue::new(),
            usbip_shutdown,
            qemu_shutdown: Mutex::new(None),
        });

        let mut state = BridgeState::new(device.clone(), configurations);
        let iphone = carplay.map(|carplay| Route {
            phone: PhoneAddress { server: usbip_addr, bus_id: bus_id.to_owned() },
            unit: carplay.gadget,
            pairings: PairingStore::new(&carplay.pairings),
        });
        if iphone.is_some() {
            state = state.switch_roles();
        }
        let worker_shared = Arc::clone(&shared);
        let thread_name = format!("usb-bridge-{bus_id}");
        let worker = thread::Builder::new()
            .name(thread_name)
            .spawn(move || run_bridge(worker_shared, listener, state, usbip, usbip_reader, iphone))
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

/// The server's connection for a step of the start, which may take [`IO_TIMEOUT`].
fn starting<'a>(
    stream: &'a TcpStream,
    shutdown: &'a AtomicBool,
) -> ServerStream<'a, impl Fn() -> bool> {
    let deadline = Some(Instant::now() + IO_TIMEOUT);
    ServerStream { stream, deadline, is_stopped: || shutdown.load(Ordering::SeqCst) }
}

fn start_error(what: &'static str, shutdown: &AtomicBool, source: ClientError) -> BridgeError {
    if shutdown.load(Ordering::SeqCst) {
        BridgeError::Cancelled
    } else {
        BridgeError::Server { what, source }
    }
}

/// The connection to the USB/IP server, whose reads end with an error once `is_stopped` says so or
/// `deadline` has passed. The stream's read timeout is how often it looks.
struct ServerStream<'a, F> {
    stream: &'a TcpStream,
    deadline: Option<Instant>,
    is_stopped: F,
}

impl<F: Fn() -> bool> Read for ServerStream<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // Not `Interrupted`, after which readers try again.
            if (self.is_stopped)() {
                return Err(io::Error::other("stopped"));
            }
            if self.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if let Some(read) = read_some(self.stream, buf)? {
                return Ok(read);
            }
        }
    }
}

impl<F> Write for ServerStream<'_, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Fetches every configuration descriptor of `device` synchronously over the USB/IP socket before
/// handing the socket to the concurrent bridge threads.
///
/// Transport errors, shutdown, and the shared [`IO_TIMEOUT`] deadline abort attach immediately;
/// USB-level non-zero URB statuses (e.g. a device stalling an optional secondary configuration) are
/// logged and skipped.
fn fetch_configurations(
    usbip: &TcpStream,
    device: &ImportedDevice,
    shutdown: &AtomicBool,
) -> Result<Vec<Configuration>, BridgeError> {
    let count = device.num_configurations.clamp(1, MAX_CONFIGURATIONS);
    let mut usbip = starting(usbip, shutdown);
    // Odd seqnums in the upper range so IN direction encoding matches the steady-state reader.
    let mut seqnums = (0x7000_0001u32..).step_by(2);
    let mut configs = Vec::new();
    for index in 0..count {
        let Some(seq) = seqnums.next() else { break };
        let Some(header) =
            get_config_descriptor(&mut usbip, device.devid(), seq, index, 9, shutdown)?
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
            get_config_descriptor(&mut usbip, device.devid(), seq, index, total, shutdown)?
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
    usbip: &mut (impl Read + Write),
    devid: u32,
    seqnum: u32,
    index: u8,
    length: u16,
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
    let reply = usbip
        .write_all(&wire)
        .map_err(ClientError::from)
        .and_then(|()| usbip::read_reply(usbip))
        .map_err(|err| start_error("reading a descriptor", shutdown, err))?;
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
    iphone: Option<Route>,
) {
    let mut readers = Vec::with_capacity(2);
    let ended = (|| -> Result<BridgeStatus, String> {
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
        let end =
            actor_loop(&shared, &mut state, &mut encode_codec, &mut qemu_writer, &mut usbip_writer);
        Ok(match (end, iphone) {
            (End::Unplugged(reason), _) => BridgeStatus::Unplugged(reason),
            (End::Detached(reason), _) => BridgeStatus::Detached(reason),
            (End::RolesSwitched, Some(route)) => {
                // The iPhone is taken again, by its own bridge.
                let _ = usbip_writer.shutdown(Shutdown::Both);
                bridge_iphone(&shared, |stop| nac_iphone::run(&route, stop))
            }
            (End::RolesSwitched, None) => unreachable!("only an iPhone's bridge switches roles"),
        })
    })()
    .unwrap_or_else(BridgeStatus::Detached);

    // Close the event queue and sockets BEFORE joining so any reader blocked in `queue.push` or
    // `stream.read` unblocks immediately.
    shared.shutdown_sockets();
    for handle in readers {
        let _ = handle.join();
    }
    *lock(&shared.status) = ended;
}

/// How a device's passthrough ended.
enum End {
    /// The device left the host.
    Unplugged(String),
    Detached(String),
    /// The device is an iPhone the unit wants to be the USB host; it has left the unit's bus.
    RolesSwitched,
}

impl End {
    /// The end of the connection to the USB/IP server. It closes a device's when the device is
    /// unplugged; anything else is a failure, after which the device may still be there.
    fn of_device(err: ClientError) -> Self {
        match err {
            ClientError::Closed => Self::Unplugged("device unplugged".to_owned()),
            err => Self::Detached(format!("USB/IP connection failed: {err}")),
        }
    }
}

/// Closes the queue at the end of its scope, however that comes.
struct CloseOnDrop<'a>(&'a EventQueue);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Bridges the iPhone to the unit's own gadget with `run`, until either is gone or the endpoint is
/// stopped, and says how it ended. QEMU's end stays open, with no device on it.
fn bridge_iphone(
    shared: &Shared,
    run: impl FnOnce(&Stop) -> Result<(), nac_iphone::Error> + Send,
) -> BridgeStatus {
    thread::scope(|scope| {
        let bridge = scope.spawn(|| {
            let _ended = CloseOnDrop(&shared.queue);
            run(&shared.stop_iphone)
        });
        while let Some(event) = shared.queue.pop() {
            if let BridgeEvent::QemuClosed(_) = event {
                shared.stop_iphone.stop();
            }
        }
        match bridge.join() {
            Ok(Ok(())) => BridgeStatus::Detached("detached".to_owned()),
            Ok(Err(err)) => {
                log::warn!("usb: CarPlay over USB ended: {err}");
                match err {
                    nac_iphone::Error::PhoneGone => BridgeStatus::Unplugged(err.to_string()),
                    err => BridgeStatus::Detached(err.to_string()),
                }
            }
            Err(_) => {
                log::error!("usb: CarPlay over USB failed: its bridge panicked");
                BridgeStatus::Detached("CarPlay over USB failed".to_owned())
            }
        }
    })
}

fn actor_loop(
    shared: &Shared,
    state: &mut BridgeState,
    codec: &mut Codec,
    qemu_writer: &mut TcpStream,
    usbip_writer: &mut TcpStream,
) -> End {
    while let Some(event) = shared.queue.pop() {
        match event {
            BridgeEvent::Guest(packet) => {
                if let GuestPacket::Hello { capabilities, .. } = &packet {
                    codec.accept_peer(*capabilities);
                    *lock(&shared.status) = BridgeStatus::Attached;
                }
                let actions = state.on_guest_packet(packet);
                let switches_roles = actions.contains(&BridgeAction::SwitchRoles);
                if let Err(end) = dispatch(codec, qemu_writer, usbip_writer, actions) {
                    return end;
                }
                if switches_roles {
                    log::info!("usb: the head unit asked the iPhone to switch roles for CarPlay");
                    return End::RolesSwitched;
                }
            }
            BridgeEvent::UsbIp(reply) => {
                let actions = state.on_usbip_reply(reply);
                if let Err(end) = dispatch(codec, qemu_writer, usbip_writer, actions) {
                    return end;
                }
            }
            BridgeEvent::UsbIpEnded(err) => {
                log::info!("usb: the device's connection ended: {err}");
                if codec.capabilities().is_some() {
                    let disconnect = codec.encode(&HostPacket::DeviceDisconnect);
                    let _ = qemu_writer.write_all(&disconnect);
                }
                return End::of_device(err);
            }
            BridgeEvent::QemuClosed(detail) => {
                return End::Detached(match detail {
                    Some(err) => format!("QEMU link ended: {err}"),
                    None => "detached".to_owned(),
                });
            }
        }
    }
    End::Detached("detached".to_owned())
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

fn read_qemu_loop(shared: &Shared, reader: TcpStream) {
    let mut codec = Codec::default();
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let result = (|| -> io::Result<()> {
        while !shared.is_stopped() {
            let Some(n) = read_some(&reader, &mut chunk)? else { continue };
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

fn read_usbip_loop(shared: &Shared, reader: TcpStream) {
    let mut stream =
        ServerStream { stream: &reader, deadline: None, is_stopped: || shared.is_stopped() };
    let err = loop {
        match usbip::read_reply(&mut stream) {
            Ok(reply) => {
                if shared.queue.push(BridgeEvent::UsbIp(reply)).is_err() {
                    return;
                }
            }
            Err(err) => break err,
        }
    };
    if !shared.is_stopped() {
        let _ = shared.queue.push(BridgeEvent::UsbIpEnded(err));
    }
}

fn dispatch(
    codec: &Codec,
    qemu_writer: &mut TcpStream,
    usbip_writer: &mut TcpStream,
    actions: Vec<BridgeAction>,
) -> Result<(), End> {
    let qemu_gone = |err: io::Error| End::Detached(format!("write failed: {err}"));
    // A write may be the first to find the connection closed.
    let device_gone = |err: io::Error| End::of_device(err.into());
    for action in actions {
        match action {
            BridgeAction::Qemu(packet) => {
                let bytes = codec.encode(&packet);
                qemu_writer.write_all(&bytes).map_err(qemu_gone)?;
            }
            BridgeAction::Submit(cmd) => {
                let bytes = encode_cmd_submit(&cmd)
                    .map_err(|err| End::Detached(format!("USB/IP protocol error: {err}")))?;
                usbip_writer.write_all(&bytes).map_err(device_gone)?;
            }
            BridgeAction::Unlink(cmd) => {
                let bytes = encode_cmd_unlink(&cmd);
                usbip_writer.write_all(&bytes).map_err(device_gone)?;
            }
            // The actor's to carry out, once everything before it is sent.
            BridgeAction::SwitchRoles => {}
        }
    }
    Ok(())
}

fn read_some(mut stream: &TcpStream, buf: &mut [u8]) -> io::Result<Option<usize>> {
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

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use nac_iphone::sim::{SimulatedPhone, SimulatedUnit};
    use nac_link::testing::{accept, accept_within};
    use nac_link::usbip::{
        OP_REP_HEADER_LEN, OP_REP_IMPORT, URB_HEADER_LEN, USBIP_DEVICE_LEN, USBIP_RET_SUBMIT,
        USBIP_VERSION,
    };

    use super::*;

    /// What the fake server does once it has answered a bulk transfer.
    #[derive(Clone, Copy, PartialEq)]
    enum AfterBulk {
        GoOn,
        /// Closes the connection, as at an unplugging.
        Close,
        /// Sends what isn't USB/IP.
        Garble,
    }

    fn spawn_fake_usbip_server(after_bulk: AfterBulk) -> (SocketAddr, JoinHandle<()>) {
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
                match after_bulk {
                    AfterBulk::Close if ep != 0 => break,
                    AfterBulk::Garble if ep != 0 => {
                        let _ = stream.write_all(&[0xff; URB_HEADER_LEN]);
                    }
                    _ => {}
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
        let (usbip_addr, server) = spawn_fake_usbip_server(AfterBulk::GoOn);
        let shutdown = AtomicBool::new(false);
        let mut bridge = UsbBridge::start(usbip_addr, "1-4", None, &shutdown).unwrap();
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

    /// Waits until `done`; panics if the bridge ends before, or it takes too long.
    fn wait_for(bridge: &UsbBridge, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done() {
            if let BridgeStatus::Unplugged(reason) | BridgeStatus::Detached(reason) =
                bridge.status()
            {
                panic!("the bridge ended before the {what}: {reason}");
            }
            assert!(Instant::now() < deadline, "no {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_iphone_asked_to_switch_roles_leaves_the_unit_and_is_bridged_to_its_gadget() {
        let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
        let pairings = std::env::temp_dir().join(format!("nac-usb-roles-{}", std::process::id()));
        let carplay = CarPlay { gadget: unit.link(), pairings: pairings.clone() };
        let shutdown = AtomicBool::new(false);
        let bridge =
            UsbBridge::start(phone.server(), SimulatedPhone::BUS_ID, Some(&carplay), &shutdown)
                .unwrap();
        let mut qemu = TcpStream::connect(bridge.listen_addr()).unwrap();
        qemu.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(read_redir_packet(&mut qemu, 12).0, 0);
        send_qemu_hello(&mut qemu);
        let kinds: Vec<u32> = (0..3).map(|_| read_redir_packet(&mut qemu, 16).0).collect();
        assert_eq!(kinds, [5, 4, 1]);

        // The unit asks the iPhone to be the host: the answer comes, and the iPhone is gone.
        let mut request = Vec::new();
        request.extend_from_slice(&100u32.to_le_bytes());
        request.extend_from_slice(&10u32.to_le_bytes());
        request.extend_from_slice(&9u64.to_le_bytes());
        request.extend_from_slice(&[0, 0x51, 0x40, 0, 1, 0, 0, 0, 0, 0]);
        qemu.write_all(&request).unwrap();
        let (kind, id, body) = read_redir_packet(&mut qemu, 16);
        assert_eq!((kind, id, body[3]), (100, 9, 0));
        assert_eq!(read_redir_packet(&mut qemu, 16).0, 2);

        unit.send_iap(b"hello");
        wait_for(&bridge, "iAP2 answer", || unit.received_iap() == b"hello");
        assert_eq!(phone.role_switches(), 0);
        unit.become_host();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !matches!(bridge.status(), BridgeStatus::Detached(_)) {
            assert!(Instant::now() < deadline, "the bridge goes on without the unit");
            thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_dir_all(pairings).unwrap();
    }

    /// The same with the firmware's own software: run it against a booted machine, its QMP and
    /// gadget ports in `NAC_QMP_PORT` and `NAC_GADGET_PORT` (see docs/usb.md).
    #[test]
    #[ignore = "needs a booted machine"]
    fn a_booted_unit_switches_roles_with_an_iphone() {
        let port = |name: &str| {
            let port = std::env::var(name).unwrap_or_else(|_| panic!("{name} isn't set"));
            SocketAddr::from((Ipv4Addr::LOCALHOST, port.parse().unwrap()))
        };
        let phone = SimulatedPhone::plug_in().unwrap();
        let pairings = std::env::temp_dir().join(format!("nac-usb-booted-{}", std::process::id()));
        let carplay = CarPlay { gadget: port("NAC_GADGET_PORT"), pairings: pairings.clone() };
        let shutdown = AtomicBool::new(false);
        let mut bridge =
            UsbBridge::start(phone.server(), SimulatedPhone::BUS_ID, Some(&carplay), &shutdown)
                .unwrap();
        let limit = || nac_link::Deadline::after(Duration::from_secs(10));
        let mut qmp = nac_emu::qmp::Qmp::connect(port("NAC_QMP_PORT"), limit()).unwrap();
        qmp.attach_usb_redir("simulated-iphone", bridge.listen_addr(), limit()).unwrap();
        // The firmware's first iAP2 bytes are the last step: they pass its gadget, the bridge and
        // the iPhone's usbmux.
        wait_for(&bridge, "iAP2 of the firmware", || !phone.received_iap().is_empty());
        assert_eq!(phone.received_iap()[..2], [0xff, 0x55]);
        // Left on for a look at the machine.
        let look = std::env::var("NAC_LOOK_SECONDS").ok().and_then(|text| text.parse().ok());
        thread::sleep(Duration::from_secs(look.unwrap_or(0)));
        bridge.stop();
        qmp.detach_usb_redir("simulated-iphone", limit()).unwrap();
        std::fs::remove_dir_all(pairings).unwrap();
    }

    /// How a bridge ends whose server does `after_bulk`. QEMU sees the device leave.
    fn end_after_a_bulk_transfer(after_bulk: AfterBulk) -> BridgeStatus {
        let (usbip_addr, server) = spawn_fake_usbip_server(after_bulk);
        let shutdown = AtomicBool::new(false);
        let bridge = UsbBridge::start(usbip_addr, "1-4", None, &shutdown).unwrap();

        let mut qemu = TcpStream::connect(bridge.listen_addr()).unwrap();
        qemu.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(read_redir_packet(&mut qemu, 12).0, 0);
        send_qemu_hello(&mut qemu);
        for _ in 0..3 {
            let _ = read_redir_packet(&mut qemu, 16);
        }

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
        assert_eq!(kind, 2, "expected DeviceDisconnect at the end of the device's connection");

        let deadline = Instant::now() + Duration::from_secs(3);
        let end = loop {
            match bridge.status() {
                BridgeStatus::Connecting | BridgeStatus::Attached => {}
                end => break end,
            }
            assert!(Instant::now() < deadline, "the bridge never ended");
            thread::sleep(Duration::from_millis(20));
        };
        drop(bridge);
        server.join().unwrap();
        end
    }

    #[test]
    fn a_device_is_unplugged_when_the_server_closes_its_connection() {
        let end = end_after_a_bulk_transfer(AfterBulk::Close);
        assert_eq!(end, BridgeStatus::Unplugged("device unplugged".into()));
    }

    #[test]
    fn a_device_whose_connection_fails_is_detached_not_unplugged() {
        let end = end_after_a_bulk_transfer(AfterBulk::Garble);
        assert!(matches!(end, BridgeStatus::Detached(_)), "{end:?}");
    }

    #[test]
    fn a_panic_in_the_iphones_bridge_ends_it() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let shared = Shared {
            stopped: AtomicBool::new(false),
            stop_iphone: Stop::new(),
            status: Mutex::new(BridgeStatus::Attached),
            queue: EventQueue::new(),
            usbip_shutdown: TcpStream::connect(listener.local_addr().unwrap()).unwrap(),
            qemu_shutdown: Mutex::new(None),
        };
        let end = bridge_iphone(&shared, |_| panic!("a bug"));
        assert_eq!(end, BridgeStatus::Detached("CarPlay over USB failed".into()));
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
        let err = match UsbBridge::start(addr, "1-4", None, &shutdown) {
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
