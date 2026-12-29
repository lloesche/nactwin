//! Threaded TCP bridge between a USB/IP server (`usbipd-win`, or our own for an iPhone) and QEMU's
//! `usb-redir` chardev.
//!
//! Architecture (single-owner actor):
//! 1. [`UsbBridge::start`] connects to the USB/IP server, imports `bus_id`, fetches the device's
//!    configuration descriptors synchronously, binds an ephemeral loopback listener for QEMU, and
//!    spawns the actor thread (`usb-bridge`).
//! 2. The caller hot-plugs QEMU onto [`UsbBridge::listen_addr`] via QMP `chardev-add` +
//!    `device_add`.
//! 3. Once QEMU connects, the actor spawns two thin reader threads (`usb-qemu-in`, `usb-ip-in`)
//!    feeding a bounded [`BridgeEvent`] channel. The actor exclusively owns [`BridgeState`], the
//!    outbound `usb-redir` [`Codec`], and both TCP write halves, so `USBIP_CMD_UNLINK` can never
//!    overtake `USBIP_CMD_SUBMIT` and multi-packet QEMU batches never interleave.
//! 4. An iPhone for CarPlay is only passed through until the unit has it switch roles; then
//!    [`nac_iphone`] takes over. What fails on the way there, or takes too long, ends the bridge as
//!    [`BridgeStatus::Interrupted`], for its owner to start afresh: nothing is repeated here.
//! 5. Dropping [`UsbBridge`] (or calling [`UsbBridge::stop`]) shuts down both sockets immediately
//!    via unlocked shutdown handles (unblocking even stalled writes) and joins all threads,
//!    returning the physical USB device to Windows at once.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nac_iphone::{PairingStore, PhoneAddress, Progress, Route};
use nac_link::Stop;
use nac_link::socket::read_within;
use nac_link::usb_descriptor::{Configuration, configuration_total_length, parse_configuration};
use nac_link::usbip::{
    self, ClientError, CmdSubmit, Direction, ImportedDevice, UsbIpError, UsbIpReply,
    encode_cmd_submit, encode_cmd_unlink,
};
use nac_link::usbredir::{Codec, GuestPacket, HostPacket, MAX_PACKET, Setup};

use crate::backend::{BridgeStatus, CarPlay};

use super::state::{BridgeAction, BridgeState, CarPlayRequests};

/// Version string announced in our `usb-redir` `hello`.
const REDIR_VERSION: &str = "nactwin-usb 1";
/// Timeout when connecting to the USB/IP server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for the `OP_REQ_IMPORT` handshake, initial descriptor reads, and socket writes.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout waiting for QEMU's `usb-redir` chardev to connect after QMP hot-plug.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the unit may take to have an iPhone switch roles, from the moment it gets it. It takes a
/// real one a few seconds; one that is still starting, resets the iPhone again and again, or has given
/// it up without a word, gets it anew.
pub(super) const ROLE_SWITCH_LIMIT: Duration = Duration::from_secs(45);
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

/// What the unit gets of an iPhone's CarPlay. Of no importance for other devices.
#[derive(Clone, Copy, Debug)]
pub enum IphoneRole<'a> {
    /// The unit doesn't ask for it: the iPhone is a device like any other.
    Device,
    /// The unit would ask for it, but the server can't take the iPhone in its CarPlay mode: to the
    /// unit, it is an iPhone that can't do CarPlay.
    WithoutCarPlay,
    /// The bridge goes on when the unit asks the iPhone to switch roles, which may take so long:
    /// [`ROLE_SWITCH_LIMIT`], but for tests.
    Bridged(&'a CarPlay, Duration),
}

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

/// Nothing came in time.
#[derive(Debug)]
struct Expired;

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

    /// The next event; `None` once the queue is closed.
    fn pop(&self) -> Option<BridgeEvent> {
        self.pop_until(None).ok().flatten()
    }

    /// The same, unless `until` comes first.
    fn pop_until(&self, until: Option<Instant>) -> Result<Option<BridgeEvent>, Expired> {
        let mut inner = lock(&self.inner);
        while inner.items.is_empty() && !inner.closed {
            let Some(until) = until else {
                inner = self.not_empty.wait(inner).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Expired);
            }
            let waited = self.not_empty.wait_timeout(inner, left);
            inner = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        let Some((event, cost)) = inner.items.pop_front() else { return Ok(None) };
        inner.bytes = inner.bytes.saturating_sub(cost);
        self.not_full.notify_all();
        Ok(Some(event))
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
        role: IphoneRole<'_>,
        shutdown: &AtomicBool,
    ) -> Result<Self, BridgeError> {
        let usbip = connect_interruptible(usbip_addr, CONNECT_TIMEOUT, shutdown)?;
        let _ = usbip.set_nodelay(true);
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

        let (requests, iphone) = match role {
            IphoneRole::Device => (CarPlayRequests::PassedOn, None),
            IphoneRole::WithoutCarPlay => (CarPlayRequests::Refused, None),
            IphoneRole::Bridged(carplay, limit) => {
                let route = Route {
                    phone: PhoneAddress { server: usbip_addr, bus_id: bus_id.to_owned() },
                    unit: carplay.gadget,
                    pairings: PairingStore::new(&carplay.pairings),
                };
                (CarPlayRequests::Bridged, Some(Iphone { route, limit }))
            }
        };
        let state = BridgeState::new(device.clone(), configurations).with_carplay(requests);
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("usb-bridge".into())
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

    /// Metadata reported by the server when the device was imported.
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
/// `deadline` has passed. It looks every [`POLL_TIMEOUT`].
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
            if let Some(read) = read_within(self.stream, buf, POLL_TIMEOUT)? {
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
    let hello = Codec::default().encode(&HostPacket::Hello { version: REDIR_VERSION });
    qemu_writer.write_all(&hello).map_err(|err| format!("sending usbredir hello: {err}"))?;
    Ok((qemu_writer, qemu_reader))
}

/// What an iPhone's bridge needs to go on with CarPlay.
struct Iphone {
    route: Route,
    /// How long the unit may take to have it switch roles.
    limit: Duration,
}

fn run_bridge(
    shared: Arc<Shared>,
    listener: TcpListener,
    mut state: BridgeState,
    mut usbip_writer: TcpStream,
    usbip_reader: TcpStream,
    iphone: Option<Iphone>,
) {
    // An iPhone comes to the unit again and again until CarPlay runs.
    let failed: fn(String) -> BridgeStatus =
        if iphone.is_some() { BridgeStatus::Interrupted } else { BridgeStatus::Detached };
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
        let end = actor_loop(
            &shared,
            &mut state,
            &mut encode_codec,
            &mut qemu_writer,
            &mut usbip_writer,
            iphone.as_ref().map(|iphone| iphone.limit),
        );
        Ok(match (end, iphone) {
            (End::Unplugged(reason), _) => BridgeStatus::Unplugged(reason),
            (End::Detached(reason), _) => failed(reason),
            (End::RolesSwitched, Some(Iphone { route, .. })) => {
                // The iPhone is taken again, by its own bridge.
                let _ = usbip_writer.shutdown(Shutdown::Both);
                bridge_iphone(&shared, |stop, tell| nac_iphone::run(&route, stop, tell))
            }
            (End::RolesSwitched, None) => unreachable!("only an iPhone's bridge switches roles"),
        })
    })()
    .unwrap_or_else(failed);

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
/// stopped, and says how it ended. The endpoint's status follows the progress `run` tells. QEMU's end
/// stays open, with no device on it.
fn bridge_iphone(
    shared: &Shared,
    run: impl FnOnce(&Stop, &(dyn Fn(Progress) + Sync)) -> Result<(), nac_iphone::Error> + Send,
) -> BridgeStatus {
    *lock(&shared.status) = BridgeStatus::Connecting;
    thread::scope(|scope| {
        let bridge = scope.spawn(|| {
            let _ended = CloseOnDrop(&shared.queue);
            run(&shared.stop_iphone, &|progress| {
                *lock(&shared.status) = match progress {
                    Progress::Connecting => BridgeStatus::Connecting,
                    Progress::WaitsForUser(what) => BridgeStatus::WaitingForUser(what.to_owned()),
                    Progress::Connected => BridgeStatus::Attached,
                }
            })
        });
        while let Some(event) = shared.queue.pop() {
            if let BridgeEvent::QemuClosed(_) = event {
                shared.stop_iphone.stop();
            }
        }
        match bridge.join() {
            // Stopped, or QEMU's end is closed.
            Ok(Ok(())) => BridgeStatus::Interrupted("QEMU link ended".to_owned()),
            Ok(Err(err)) => {
                log::warn!("usb: CarPlay over USB ended: {err}");
                match err {
                    nac_iphone::Error::PhoneGone => BridgeStatus::Unplugged(err.to_string()),
                    err if err.is_final() => BridgeStatus::Detached(err.to_string()),
                    err => BridgeStatus::Interrupted(err.to_string()),
                }
            }
            Err(_) => {
                log::error!("usb: CarPlay over USB failed: its bridge panicked");
                BridgeStatus::Interrupted("CarPlay over USB failed".to_owned())
            }
        }
    })
}

/// Passes the device through until it ends. An iPhone for CarPlay comes with the `limit` for the role
/// switch, and isn't attached before CarPlay is.
fn actor_loop(
    shared: &Shared,
    state: &mut BridgeState,
    codec: &mut Codec,
    qemu_writer: &mut TcpStream,
    usbip_writer: &mut TcpStream,
    limit: Option<Duration>,
) -> End {
    let until = limit.map(|limit| Instant::now() + limit);
    loop {
        let event = match shared.queue.pop_until(until) {
            Ok(Some(event)) => event,
            Ok(None) => return End::Detached("detached".to_owned()),
            Err(Expired) => {
                let reason = "the head unit didn't ask the iPhone to switch roles for CarPlay";
                return End::Detached(reason.to_owned());
            }
        };
        match event {
            BridgeEvent::Guest(packet) => {
                if let GuestPacket::Hello { capabilities, .. } = &packet {
                    codec.accept_peer(*capabilities);
                    if limit.is_none() {
                        *lock(&shared.status) = BridgeStatus::Attached;
                    }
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
            let Some(n) = read_within(&reader, &mut chunk, POLL_TIMEOUT)? else { continue };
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

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// QEMU's end of an endpoint, for tests.
#[cfg(test)]
pub(super) mod testing {
    use super::*;

    pub fn read_redir_packet(stream: &mut TcpStream, header_len: usize) -> (u32, u64, Vec<u8>) {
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

    pub fn send_qemu_hello(qemu: &mut TcpStream) {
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

    /// Has the unit ask an iPhone to be the host: the answer comes, and the iPhone is gone.
    pub fn switch_roles(qemu: &mut TcpStream) {
        send_control(qemu, 9, &[0, nac_iphone::ROLE_SWITCH, 0x40, 0, 1, 0, 0, 0, 0, 0]);
        let (kind, id, body) = read_redir_packet(qemu, 16);
        assert_eq!((kind, id, body[3]), (100, 9, 0));
        assert_eq!(read_redir_packet(qemu, 16).0, 2);
    }

    /// Has the unit send an iPhone a vendor request that returns four bytes; the packet's id.
    pub fn ask_iphone(qemu: &mut TcpStream, request: u8) -> u64 {
        const ID: u64 = 8;
        send_control(qemu, ID, &[0x80, request, 0xc0, 0, 0, 0, 0, 0, 4, 0]);
        ID
    }

    /// Has the unit reset the device.
    pub fn reset_device(qemu: &mut TcpStream) {
        qemu.write_all(&[3u32, 0, 0, 0].map(u32::to_le_bytes).concat()).unwrap();
    }

    /// Sends a control packet: endpoint, request, its type, status, value, index and length.
    fn send_control(qemu: &mut TcpStream, id: u64, request: &[u8; 10]) {
        let mut packet = [100u32, request.len() as u32].map(u32::to_le_bytes).concat();
        packet.extend_from_slice(&id.to_le_bytes());
        packet.extend_from_slice(request);
        qemu.write_all(&packet).unwrap();
    }

    /// Connects to an endpoint as QEMU does, until the device is announced.
    pub fn connect_qemu(endpoint: SocketAddr) -> TcpStream {
        let mut qemu = TcpStream::connect(endpoint).unwrap();
        qemu.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(read_redir_packet(&mut qemu, 12).0, 0);
        send_qemu_hello(&mut qemu);
        let kinds: Vec<u32> = (0..3).map(|_| read_redir_packet(&mut qemu, 16).0).collect();
        assert_eq!(kinds, [5, 4, 1]);
        qemu
    }
}

#[cfg(test)]
mod tests {
    use nac_iphone::sim::{SimulatedPhone, SimulatedUnit};
    use nac_link::testing::{accept, accept_within};
    use nac_link::usbip::{
        OP_REP_HEADER_LEN, OP_REP_IMPORT, URB_HEADER_LEN, USBIP_DEVICE_LEN, USBIP_RET_SUBMIT,
        USBIP_VERSION,
    };

    use super::testing::{connect_qemu, read_redir_packet, switch_roles};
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

    #[test]
    fn bridges_usbip_device_to_fake_qemu_and_stops_cleanly() {
        let (usbip_addr, server) = spawn_fake_usbip_server(AfterBulk::GoOn);
        let shutdown = AtomicBool::new(false);
        let mut bridge =
            UsbBridge::start(usbip_addr, "1-4", IphoneRole::Device, &shutdown).unwrap();
        assert_eq!(bridge.device().vendor_id, 0x1209);

        let mut qemu = connect_qemu(bridge.listen_addr());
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
            let status = bridge.status();
            assert!(!status.has_ended(), "the bridge ended before the {what}: {status:?}");
            assert!(Instant::now() < deadline, "no {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_iphone_asked_to_switch_roles_leaves_the_unit_and_is_bridged_to_its_gadget() {
        let (phone, unit) = (SimulatedPhone::plug_in().unwrap(), SimulatedUnit::start().unwrap());
        let pairings = std::env::temp_dir().join(format!("nac-usb-roles-{}", std::process::id()));
        let carplay = CarPlay { gadget: unit.link(), pairings: pairings.clone() };
        let (role, shutdown) =
            (IphoneRole::Bridged(&carplay, ROLE_SWITCH_LIMIT), AtomicBool::new(false));
        let bridge =
            UsbBridge::start(phone.server(), SimulatedPhone::BUS_ID, role, &shutdown).unwrap();
        let mut qemu = connect_qemu(bridge.listen_addr());
        switch_roles(&mut qemu);

        unit.identify();
        wait_for(&bridge, "unit's login", || bridge.status() == BridgeStatus::Attached);
        assert_eq!(phone.role_switches(), 0);
        unit.become_host();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !matches!(bridge.status(), BridgeStatus::Interrupted(_)) {
            assert!(Instant::now() < deadline, "the bridge goes on without the unit");
            thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_dir_all(pairings).unwrap();
    }

    /// How a bridge ends whose server does `after_bulk`. QEMU sees the device leave.
    fn end_after_a_bulk_transfer(after_bulk: AfterBulk) -> BridgeStatus {
        let (usbip_addr, server) = spawn_fake_usbip_server(after_bulk);
        let shutdown = AtomicBool::new(false);
        let bridge = UsbBridge::start(usbip_addr, "1-4", IphoneRole::Device, &shutdown).unwrap();

        let mut qemu = connect_qemu(bridge.listen_addr());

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
            let status = bridge.status();
            if status.has_ended() {
                break status;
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
        let end = bridge_iphone(&shared, |_, _| panic!("a bug"));
        assert_eq!(end, BridgeStatus::Interrupted("CarPlay over USB failed".into()));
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
        let err = match UsbBridge::start(addr, "1-4", IphoneRole::Device, &shutdown) {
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
