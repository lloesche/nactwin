//! The running box: its three links to the emulated machine, each served by a thread.
//!
//! - **USB** ([`Links::usb`]): QEMU's `usb-redir` device, served by QEMU on a TCP port. The box
//!   is the device at the far end ([`crate::device`]).
//! - **Network** ([`Links::network`]): a QEMU `stream` netdev joined by a hub to the box's
//!   user-mode network (slirp, the box's IP side and its mobile network); frames between it and
//!   the USB function pass the box's [gate](crate::network::Gate).
//! - **MQTT** ([`Links::mqtt`]): the head unit's broker, reached through a port the user-mode
//!   network forwards to it, so the box's connection comes from the box's own address, as in the
//!   car ([`crate::telematics`]).
//!
//! The USB and network threads try to connect until QEMU serves their link, then serve it until
//! QEMU closes it (the machine stops) or the box is stopped. The MQTT thread connects to the
//! broker again whenever it goes away (the head unit boots, or restarts it). What the box does
//! is logged to a file, if given one, and what its links carry is counted ([`BoxTraffic`]).

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use nac_gnss::fix::Fix;
use nac_link::Traffic;
use nac_link::deadline::{Deadline, Stop, stopped};
use nac_link::netdev::{FrameBuffer, stream_frame};
use nac_link::usbredir::{
    GuestPacket, HostPacket, UsbRedirDevice, UsbRedirHandle, UsbRedirLink, UsbRedirObserver,
};

use crate::device::{Identity, Output, UsbDevice};
use crate::mqtt::{self, Incoming};
use crate::network::Gate;
use crate::telematics::{Button, CLIENT_ID, Event, Network, Publication, SUBSCRIPTION, Telematics};

/// Where the box reaches the machine (all served by QEMU, on the loopback interface).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Links {
    pub usb: SocketAddr,
    pub network: SocketAddr,
    pub mqtt: SocketAddr,
}

/// What the box is doing, for its owner (e.g. to light its buttons).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The head unit has enumerated the box (QEMU's USB link is up).
    pub attached: bool,
    /// The box is connected to the head unit's broker.
    pub broker: bool,
    /// The head unit has the data channel open.
    pub data_channel: bool,
    /// The call in progress.
    pub call: Option<Button>,
}

/// What the box's links carry, counted as it goes (see [`nac_link::traffic`]): `received` is
/// what comes from the head unit, `sent` what goes to it.
#[derive(Debug, Default)]
pub struct BoxTraffic {
    /// USB redirection packets.
    pub usb: Traffic,
    /// Ethernet frames between the head unit and the box's network, through the gate.
    pub network: Traffic,
    /// MQTT packets with the head unit's broker.
    pub mqtt: Traffic,
}

/// Command from [`Control`] to the MQTT / telematics thread.
#[derive(Clone, Copy, Debug)]
enum Command {
    Button(Button, bool, Instant),
    CancelHold,
}

/// Presses the box's buttons and reads its state; cheap to clone, usable from any thread.
#[derive(Clone, Debug)]
pub struct Control {
    commands: Sender<Command>,
    shared: Arc<Shared>,
}

impl Control {
    /// Reports a raw overhead button edge (`down == true` on press, `false` on release).
    pub fn button(&self, button: Button, down: bool) {
        let _ = self.commands.send(Command::Button(button, down, Instant::now()));
    }

    /// Aborts any pending overhead button hold so a power cut or stop never starts a call.
    pub fn cancel_hold(&self) {
        let _ = self.commands.send(Command::CancelHold);
    }

    pub fn state(&self) -> State {
        *self.shared.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the box's links have carried since it started.
    pub fn traffic(&self) -> &BoxTraffic {
        &self.shared.traffic
    }
}

/// A running telematics box. Dropping it stops it.
pub struct TelematicsBox {
    shared: Arc<Shared>,
    control: Control,
    threads: Vec<JoinHandle<()>>,
}

#[derive(Debug)]
struct Shared {
    stop: Stop,
    state: Mutex<State>,
    /// Active USB link handle once [`serve_usb`] attaches.
    usb: Mutex<Option<UsbRedirHandle<AtbUsb>>>,
    /// QEMU's netdev stream, once connected.
    network: Mutex<Option<TcpStream>>,
    traffic: BoxTraffic,
    log: Log,
}

/// The box's USB device coupled to [`Shared`] so outgoing Ethernet frames forward to the network
/// link through the box's [`Gate`].
struct AtbUsb {
    device: UsbDevice,
    shared: Arc<Shared>,
}

impl AtbUsb {
    fn dispatch(&self, output: Output) -> io::Result<Vec<HostPacket>> {
        if !output.frames.is_empty() {
            let gate = Gate { data_channel: lock(&self.shared.state).data_channel };
            if let Some(stream) = lock(&self.shared.network).as_mut() {
                for frame in output.frames.iter().filter(|frame| gate.passes(frame)) {
                    self.shared.traffic.network.received.write_all(stream, &stream_frame(frame))?;
                }
            }
        }
        Ok(output.packets)
    }
}

impl UsbRedirDevice for AtbUsb {
    fn connect(&mut self) -> Vec<HostPacket> {
        self.device.connect()
    }

    fn handle(&mut self, packet: GuestPacket) -> io::Result<Vec<HostPacket>> {
        let output = self.device.handle(packet);
        self.dispatch(output)
    }
}

struct AtbUsbObserver(Arc<Shared>);

impl UsbRedirObserver for AtbUsbObserver {
    fn traffic(&self) -> Option<&Traffic> {
        Some(&self.0.traffic.usb)
    }

    fn on_attached(&self, peer_version: &str) {
        self.0.log.line(&format!("USB: attached to {peer_version}"));
        self.0.update(|state| state.attached = true);
    }

    fn on_ignored(&self, kind: u32, id: u64) {
        self.0.log.line(&format!("USB: ignored packet type {kind} (id {id})"));
    }

    fn on_error(&self, err: &io::Error) {
        self.0.log.line(&format!("USB: link failed: {err}"));
    }

    fn on_detached(&self) {
        self.0.log.line("USB: detached");
        self.0.update(|state| state.attached = false);
    }
}

/// How long a single USB attach attempt (TCP connect + `usbredir` handshake) may wait.
const USB_ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a link that isn't up is tried again.
const RETRY: Duration = Duration::from_millis(500);
/// How long a wait for data lasts before the thread checks whether it is to stop or publish.
const POLL: Duration = Duration::from_millis(100);
/// The MQTT keep-alive the box asks for (matching the car's 30 s session), and how often it pings.
const KEEP_ALIVE: Duration = Duration::from_secs(30);
const PING: Duration = Duration::from_secs(10);

/// What a link's thread runs.
type LinkThread = Box<dyn FnOnce(&Arc<Shared>) + Send>;

impl TelematicsBox {
    /// Starts the box on QEMU's links, each served by a thread, reporting `fix` on `atb/location`
    /// and logging to `log`. QEMU must be up: it doesn't survive a client on a link before it has
    /// finished starting.
    pub fn start(
        links: Links,
        identity: Identity,
        fix: Fix,
        log: Option<File>,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            stop: Stop::default(),
            state: Mutex::default(),
            usb: Mutex::new(None),
            network: Mutex::new(None),
            traffic: BoxTraffic::default(),
            log: Log(Mutex::new(log), Instant::now()),
        });
        let (commands, presses) = mpsc::channel();
        let control = Control { commands, shared: shared.clone() };
        let mut atb = Self { shared, control, threads: Vec::new() };
        let runs: [(&str, LinkThread); 3] = [
            ("usb", Box::new(move |shared| serve_usb(shared, links.usb, identity))),
            ("network", Box::new(move |shared| serve_network(shared, links.network))),
            ("mqtt", Box::new(move |shared| serve_mqtt(shared, links.mqtt, fix, &presses))),
        ];
        for (name, run) in runs {
            let shared = atb.shared.clone();
            // A failed spawn drops `atb`, which stops and joins the threads already running.
            let thread =
                thread::Builder::new().name(format!("atb-{name}")).spawn(move || run(&shared))?;
            atb.threads.push(thread);
        }
        Ok(atb)
    }

    pub fn control(&self) -> Control {
        self.control.clone()
    }

    /// Stops the box and waits for its threads.
    pub fn stop(&mut self) {
        self.control.cancel_hold();
        self.shared.stop.stop();
        if let Some(stream) = lock(&self.shared.network).as_ref() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for TelematicsBox {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.is_stopped()
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
    }

    /// Connects to `addr`, retrying until it answers or the box is stopped.
    fn connect(&self, addr: SocketAddr) -> Option<TcpStream> {
        while !self.stopped() {
            if let Ok(stream) = Deadline::after(POLL).with_stop(&self.stop).connect(addr) {
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(POLL));
                return Some(stream);
            }
            self.pause(RETRY);
        }
        None
    }

    /// Waits for `duration`, or until the box is stopped.
    fn pause(&self, duration: Duration) {
        let _ = Deadline::after(duration).with_stop(&self.stop).sleep(duration);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The USB link: connects once QEMU serves the port, then serves until EOF or stop.
fn serve_usb(shared: &Arc<Shared>, addr: SocketAddr, identity: Identity) {
    let Some(stream) = shared.connect(addr) else { return };
    let deadline = Deadline::after(USB_ATTACH_TIMEOUT).with_stop(&shared.stop);
    match UsbRedirLink::attach(
        stream,
        "nactwin-atb 1",
        "atb-usb-io",
        AtbUsb { device: UsbDevice::new(identity), shared: Arc::clone(shared) },
        AtbUsbObserver(Arc::clone(shared)),
        shared.stop.clone(),
        deadline,
    ) {
        Ok(mut link) => {
            *lock(&shared.usb) = Some(link.handle());
            link.join();
            *lock(&shared.usb) = None;
        }
        Err(err) if shared.stopped() || stopped(&err) => {}
        Err(err) => shared.log.line(&format!("USB: link failed: {err}")),
    }
}

/// The network link: frames from the box's network to the head unit.
fn serve_network(shared: &Shared, addr: SocketAddr) {
    let Some(stream) = shared.connect(addr) else { return };
    if let Err(err) = run_network(shared, stream)
        && !shared.stopped()
        && !stopped(&err)
    {
        shared.log.line(&format!("network: link failed: {err}"));
    }
    *lock(&shared.network) = None;
}

fn run_network(shared: &Shared, stream: TcpStream) -> io::Result<()> {
    let mut reader = stream.try_clone()?;
    reader.set_read_timeout(Some(POLL))?;
    *lock(&shared.network) = Some(stream);
    let mut frames = FrameBuffer::default();
    let mut chunk = vec![0; 64 * 1024];
    while !shared.stopped() {
        let Some(read) = read_some(&mut reader, &mut chunk)? else { continue };
        if read == 0 {
            return Ok(());
        }
        frames.extend(&chunk[..read]);
        while let Some(frame) = frames.next_frame().map_err(io::Error::other)? {
            // On its way to the head unit, through the USB device.
            shared.traffic.network.sent.arrived(frame.len(), 1);
            let usb = lock(&shared.usb).clone();
            if let Some(usb) = usb {
                usb.drive(|atb_usb| {
                    let output = atb_usb.device.receive(frame);
                    atb_usb.dispatch(output)
                })?;
            }
        }
    }
    Ok(())
}

/// Applies one [`Control`] command to `telematics`.
fn apply_command(
    telematics: &mut Telematics,
    command: Command,
) -> (Vec<Publication>, Option<Event>) {
    match command {
        Command::Button(button, down, at) => telematics.button(button, down, at),
        Command::CancelHold => {
            telematics.cancel_hold();
            (Vec::new(), None)
        }
    }
}

/// The MQTT link: connects to the head unit's broker, again whenever it goes away, and runs the
/// box's behaviour.
fn serve_mqtt(shared: &Shared, addr: SocketAddr, fix: Fix, commands: &Receiver<Command>) {
    let mut telematics = Telematics::new(Network::default(), fix);
    // A failed handshake is logged once until one succeeds: while the head unit boots, the
    // broker isn't there for minutes.
    let mut reported_failure = false;
    while !shared.stopped() {
        match handshake(shared, addr) {
            Ok(Some(broker)) => {
                reported_failure = false;
                shared.update(|state| state.broker = true);
                shared.log.line("MQTT: connected to the head unit's broker");
                let ended = broker.serve(shared, commands, &mut telematics);
                telematics.disconnected();
                shared.update(|state| state.broker = false);
                if let Err(err) = ended {
                    shared.log.line(&format!("MQTT: the session ended ({err})"));
                }
            }
            Ok(None) => {}
            Err(err) if !reported_failure => {
                shared.log.line(&format!("MQTT: no broker session ({err}); retrying"));
                reported_failure = true;
            }
            Err(_) => {}
        }
        // Wait for the next reconnect attempt while still servicing button edges and call timers
        // promptly at `POLL` resolution so offline holds never suffer reconnect-backoff skew.
        let reconnect_at = Instant::now() + RETRY * 4;
        while !shared.stopped() {
            while let Ok(command) = commands.try_recv() {
                let (_, event) = apply_command(&mut telematics, command);
                record(shared, &telematics, event);
            }
            for event in telematics.advance_calls(Instant::now()) {
                record(shared, &telematics, Some(event));
            }
            let remaining = reconnect_at.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match commands.recv_timeout(remaining.min(POLL)) {
                Ok(command) => {
                    let (_, event) = apply_command(&mut telematics, command);
                    record(shared, &telematics, event);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => shared.pause(remaining.min(POLL)),
            }
        }
    }
}

/// How long the broker may take to accept the box.
const CONNACK_TIMEOUT: Duration = Duration::from_secs(10);

/// A connection to the broker that has accepted the box.
struct Broker {
    stream: TcpStream,
}

/// Connects to the broker and has it accept the box; `None` if the box is stopped meanwhile.
fn handshake(shared: &Shared, addr: SocketAddr) -> io::Result<Option<Broker>> {
    let mut stream = match Deadline::after(POLL).with_stop(&shared.stop).connect(addr) {
        Ok(stream) => stream,
        Err(err) if stopped(&err) => return Ok(None),
        Err(err) => return Err(err),
    };
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(POLL))?;
    stream.set_write_timeout(Some(POLL))?;
    let counted = &shared.traffic.mqtt;
    counted.sent.write_all(&mut stream, &mqtt::connect(CLIENT_ID, KEEP_ALIVE.as_secs() as u16))?;
    // MQTT 3.1 CONNACK is exactly four bytes. Leave subsequent packets on the socket.
    let mut buffer = vec![0; 4];
    let deadline = Deadline::after(CONNACK_TIMEOUT).with_stop(&shared.stop);
    match deadline.io(&mut stream).read_exact(&mut buffer) {
        Err(err) if stopped(&err) => return Ok(None),
        Err(err) => return Err(io::Error::new(err.kind(), format!("no CONNACK: {err}"))),
        Ok(()) => counted.received.arrived(buffer.len(), 1),
    }
    match mqtt::decode(&mut buffer).map_err(io::Error::other)? {
        Some(Incoming::ConnAck { code: 0 }) => {
            counted.sent.write_all(&mut stream, &mqtt::subscribe(1, SUBSCRIPTION))?;
            Ok(Some(Broker { stream }))
        }
        Some(Incoming::ConnAck { code }) => {
            Err(io::Error::other(format!("the broker refused the box ({code})")))
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected CONNACK, got {other:?}"),
        )),
    }
}

impl Broker {
    /// The box's session with the broker, until the connection ends (an error) or the box is
    /// stopped.
    fn serve(
        self,
        shared: &Shared,
        commands: &Receiver<Command>,
        telematics: &mut Telematics,
    ) -> io::Result<()> {
        let mut stream = self.stream;
        let mut buffer = Vec::new();
        let mut chunk = vec![0; 16 * 1024];
        let (mut publications, events) = telematics.connected(Instant::now());
        for event in events {
            record(shared, telematics, Some(event));
        }
        let mut last_ping = Instant::now();
        let counted = &shared.traffic.mqtt;
        while !shared.stopped() {
            while let Some(packet) = mqtt::decode(&mut buffer).map_err(io::Error::other)? {
                counted.received.arrived(0, 1);
                if let Incoming::Publish { topic, payload } = packet {
                    let (answer, event) = telematics.message(&topic, &payload);
                    publications.extend(answer);
                    record(shared, telematics, event);
                }
            }
            while let Ok(command) = commands.try_recv() {
                let (answer, event) = apply_command(telematics, command);
                publications.extend(answer);
                record(shared, telematics, event);
            }
            let (due, events) = telematics.tick(Instant::now(), SystemTime::now());
            publications.extend(due);
            for event in events {
                record(shared, telematics, Some(event));
            }
            for Publication { topic, payload } in publications.drain(..) {
                counted.sent.write_all(&mut stream, &mqtt::publish(topic, &payload))?;
            }
            if last_ping.elapsed() >= PING {
                counted.sent.write_all(&mut stream, &mqtt::ping())?;
                last_ping = Instant::now();
            }
            match read_some(&mut stream, &mut chunk)? {
                Some(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the broker closed it",
                    ));
                }
                Some(read) => {
                    buffer.extend_from_slice(&chunk[..read]);
                    counted.received.arrived(read, 0);
                }
                None => {}
            }
        }
        let _ = counted.sent.write_all(&mut stream, &mqtt::disconnect());
        Ok(())
    }
}

/// Logs what the box did (the behaviour reports changes only) and brings its state, which the
/// gate follows, up to date.
fn record(shared: &Shared, telematics: &Telematics, event: Option<Event>) {
    if let Some(event) = event {
        shared.log.line(&format!("box: {event:?}"));
    }
    shared.update(|state| {
        state.data_channel = telematics.data_channel();
        state.call = telematics.call();
    });
}

/// Reads what has arrived within the stream's read timeout: `None` if nothing did, 0 at its end.
fn read_some(stream: &mut TcpStream, buffer: &mut [u8]) -> io::Result<Option<usize>> {
    match stream.read(buffer) {
        Ok(read) => Ok(Some(read)),
        Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// The box's log: lines with the seconds since its start.
#[derive(Debug)]
struct Log(Mutex<Option<File>>, Instant);

impl Log {
    fn line(&self, text: &str) {
        if let Some(file) = lock(&self.0).as_mut() {
            let _ = writeln!(file, "{:9.3} {text}", self.1.elapsed().as_secs_f64());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};

    use super::*;

    /// A packet's type and body, read off QEMU's side of the USB link (`header` bytes of
    /// header: 12 for a hello, 16 with 64-bit ids).
    fn packet(stream: &mut TcpStream, header: usize) -> (u32, Vec<u8>) {
        let mut head = vec![0; header];
        stream.read_exact(&mut head).unwrap();
        let kind = u32::from_le_bytes(head[0..4].try_into().unwrap());
        let length = u32::from_le_bytes(head[4..8].try_into().unwrap());
        let mut body = vec![0; length as usize];
        stream.read_exact(&mut body).unwrap();
        (kind, body)
    }

    /// The next connection to `listener`, within a deadline: a box that doesn't connect fails
    /// the test rather than hanging it.
    fn accept(listener: &TcpListener) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    return stream;
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "the box didn't connect");
                    thread::sleep(Duration::from_millis(20));
                }
                Err(err) => panic!("{err}"),
            }
        }
    }

    /// The box attaches to QEMU's links as they appear, and stops at once with its threads.
    #[test]
    fn attaches_to_fake_qemu_links_and_stops_promptly() {
        let listen = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (usb, network, broker) = (listen(), listen(), listen());
        let links = Links {
            usb: usb.local_addr().unwrap(),
            network: network.local_addr().unwrap(),
            mqtt: broker.local_addr().unwrap(),
        };
        let mut atb = TelematicsBox::start(links, Identity::atb2_eu(), Fix::PARKED, None).unwrap();

        let mut qemu = accept(&usb);
        qemu.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let (kind, _) = packet(&mut qemu, 12);
        assert_eq!(kind, 0, "the box says hello first");
        // QEMU's hello: version, then its capabilities (64-bit ids, 32-bit bulk lengths, …).
        let mut hello = vec![0; 64];
        hello[..4].copy_from_slice(b"qemu");
        hello.extend(0b1111_0110u32.to_le_bytes());
        let mut bytes = 0u32.to_le_bytes().to_vec();
        bytes.extend((hello.len() as u32).to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes.extend(hello);
        qemu.write_all(&bytes).unwrap();
        // ep_info, interface_info, device_connect, in the protocol's order.
        let kinds: Vec<u32> = (0..3).map(|_| packet(&mut qemu, 16).0).collect();
        assert_eq!(kinds, [5, 4, 1]);
        let _frames = accept(&network);
        let mut mqtt = accept(&broker);
        mqtt.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        // A partial CONNACK leaves the box waiting for the rest when stopped.
        mqtt.write_all(&[0x20, 2, 0]).unwrap();
        assert!(atb.control().state().attached);
        // Counted once written: the box's hello and announcement, and QEMU's hello.
        let control = atb.control();
        let usb = &control.traffic().usb;
        let deadline = Instant::now() + Duration::from_secs(5);
        while usb.sent.total().messages < 4 {
            assert!(Instant::now() < deadline, "{:?}", usb.sent.total());
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(usb.received.total().messages, 1);

        let stopping = Instant::now();
        atb.stop();
        assert!(stopping.elapsed() < Duration::from_secs(3), "{:?}", stopping.elapsed());
        assert!(atb.threads.is_empty(), "all joined");
        assert!(!atb.control().state().attached);
    }

    fn read_mqtt_packet(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> Incoming {
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(pkt) = mqtt::decode(buffer).unwrap() {
                return pkt;
            }
            let n = stream.read(&mut chunk).unwrap();
            assert!(n > 0, "unexpected EOF while reading MQTT packet");
            buffer.extend_from_slice(&chunk[..n]);
        }
    }

    #[test]
    fn mqtt_session_uses_car_client_id_and_rejects_oversized_packet() {
        let listen = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (usb, network, broker) = (listen(), listen(), listen());
        let links = Links {
            usb: usb.local_addr().unwrap(),
            network: network.local_addr().unwrap(),
            mqtt: broker.local_addr().unwrap(),
        };
        let mut atb = TelematicsBox::start(links, Identity::atb2_eu(), Fix::PARKED, None).unwrap();

        let mut mqtt = accept(&broker);
        mqtt.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        mqtt.set_write_timeout(Some(Duration::from_secs(5))).unwrap();

        // Read CONNECT packet and verify car client id ("client-id") and 30 s keep-alive.
        let mut connect_raw = vec![0u8; mqtt::connect(CLIENT_ID, 30).len()];
        mqtt.read_exact(&mut connect_raw).unwrap();
        assert_eq!(connect_raw, mqtt::connect("client-id", 30));

        // Reply CONNACK OK; box subscribes and immediately publishes location, status, state.
        mqtt.write_all(&[0x20, 0x02, 0x00, 0x00]).unwrap();
        let mut rx = Vec::new();
        assert_eq!(read_mqtt_packet(&mut mqtt, &mut rx), Incoming::Other(8)); // SUBSCRIBE
        let topics: Vec<String> = (0..3)
            .map(|_| match read_mqtt_packet(&mut mqtt, &mut rx) {
                Incoming::Publish { topic, .. } => topic,
                other => panic!("expected PUBLISH, got {other:?}"),
            })
            .collect();
        assert_eq!(topics, ["atb/location", "atb/telco/status", "atb/state"]);

        // An oversized header from a misbehaving broker drops the session immediately.
        let _ = mqtt.write_all(&[0x30, 0xff, 0xff, 0x07]); // PUBLISH remaining length ~131 KiB
        let deadline = Instant::now() + Duration::from_secs(5);
        while atb.control().state().broker {
            assert!(Instant::now() < deadline, "oversized broker header did not end session");
            thread::sleep(Duration::from_millis(20));
        }
        atb.stop();
    }
}
