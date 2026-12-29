//! usbmux: TCP-like connections to an iPhone's services over a pair of USB bulk endpoints.
//!
//! The iPhone is a USB device; what listens on its ports is reached through its multiplexor
//! interface. After an exchange of versions, each packet on it is a header (the protocol, the
//! length, a magic number and running counters, all big-endian) and, for a connection, a TCP
//! header and data. The cable neither loses nor reorders anything, so of TCP only the opening, the
//! closing and the window matter.

use std::collections::HashMap;
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use nac_link::usb_descriptor::{BulkPair, Configuration};

use crate::host::{Transfer, UsbDevice, UsbError, lock};

/// The class of an iPhone's multiplexor interface: class, subclass and protocol.
pub const MUX_INTERFACE: (u8, u8, u8) = (0xff, 0xfe, 0x02);

const PROTOCOL_VERSION: u32 = 0;
const PROTOCOL_TEXT: u32 = 1;
const PROTOCOL_SETUP: u32 = 2;
const PROTOCOL_TCP: u32 = 6;
const VERSION: u32 = 2;
const MAGIC: u32 = 0xfeed_face;
/// The header before the versions are agreed: protocol and length.
const SHORT_HEADER: usize = 8;
const HEADER: usize = 16;
const TCP_HEADER: usize = 20;
const MAX_PACKET: usize = 64 * 1024;
/// Some versions of iOS send that many bytes more after a packet.
const EXTRA: usize = 4;

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const ACK: u8 = 0x10;

/// The window the bridge gives the iPhone, and the unit both sides count theirs in.
const WINDOW: u32 = 128 * 1024;
const WINDOW_UNIT: u32 = 256;
/// The data of one packet at most.
const MAX_SEGMENT: usize = 16 * 1024;
const READ_LENGTH: u32 = 16 * 1024;
/// High-speed USB's bulk packet: a transfer of a multiple of it ends with an empty packet.
const BULK_PACKET: usize = 512;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(200);
/// How long the iPhone may leave a connection's window full.
const WINDOW_LIMIT: Duration = Duration::from_secs(10);

/// An iPhone's multiplexor interface in a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MuxInterface(BulkPair);

impl MuxInterface {
    pub fn find(configuration: &Configuration) -> Option<Self> {
        let mut interfaces = configuration.interfaces.values();
        interfaces
            .find(|found| (found.class, found.subclass, found.protocol) == MUX_INTERFACE)?
            .bulk_pair()
            .map(Self)
    }
}

/// The multiplexor of an iPhone, ready for connections. It ends when the last connection and the
/// last clone of it are gone, or the iPhone is.
#[derive(Clone)]
pub struct Mux(Arc<Shared>);

struct Shared {
    device: UsbDevice,
    endpoint_out: u8,
    state: Mutex<State>,
    /// A connection's window has grown, or it has ended.
    window: Condvar,
}

#[derive(Default)]
struct State {
    /// The counters of the packets sent and received.
    sent: u16,
    received: u16,
    last_port: u16,
    /// By the bridge's port. `None` once the multiplexor has ended.
    connections: Option<HashMap<u16, Connection>>,
}

/// The bridge's end of a connection.
struct Connection {
    /// What the iPhone sends. Dropped when it closes the connection.
    data: Option<Sender<Vec<u8>>>,
    remote_port: u16,
    open: bool,
    /// The bytes sent, those the iPhone has taken, and how many may be under way.
    sent: u32,
    taken: u32,
    window: u32,
    received: u32,
}

impl Mux {
    /// Agrees on the protocol's version with the iPhone, whose configuration is set.
    pub fn open(device: &UsbDevice, MuxInterface(bulk): MuxInterface) -> io::Result<Self> {
        let mut packets = Packets::new(device.clone(), bulk.endpoint_in);
        let version = [PROTOCOL_VERSION, (SHORT_HEADER + 12) as u32, VERSION, 0, 0];
        let sent = device.write(bulk.endpoint_out, words(&version));
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        let answer = loop {
            // What is left of an earlier conversation comes first.
            let packet = packets.next(deadline)?;
            if word(&packet, 0) == PROTOCOL_VERSION {
                break packet;
            }
        };
        sent.wait(HANDSHAKE_TIMEOUT).map_err(gone)?;
        if answer.len() < SHORT_HEADER + 4 || word(&answer, SHORT_HEADER) != VERSION {
            return Err(io::Error::other("the iPhone speaks another version of usbmux"));
        }
        let state =
            State { received: 0xffff, connections: Some(HashMap::new()), ..State::default() };
        let mux = Self(Arc::new(Shared {
            device: device.clone(),
            endpoint_out: bulk.endpoint_out,
            state: Mutex::new(state),
            window: Condvar::new(),
        }));
        mux.0.send(&mut lock(&mux.0.state), PROTOCOL_SETUP, &[7])?;
        let shared = Arc::downgrade(&mux.0);
        thread::Builder::new().name("usbmux".into()).spawn(move || receive(packets, &shared))?;
        Ok(mux)
    }

    /// Connects to a port of the iPhone.
    pub fn connect(&self, remote_port: u16) -> io::Result<MuxStream> {
        let (sender, data) = mpsc::channel();
        let mut state = lock(&self.0.state);
        state.last_port = state.last_port.checked_add(1).unwrap_or(1);
        let port = state.last_port;
        let connection = Connection {
            data: Some(sender),
            remote_port,
            open: false,
            sent: 0,
            taken: 0,
            window: 0,
            received: 0,
        };
        state.connections()?.insert(port, connection);
        // From here on, dropping the stream forgets the connection.
        let stream = MuxStream { mux: self.0.clone(), port, data: Mutex::new(data) };
        self.0.send_segment(&mut state, port, SYN, &[])?;
        let (mut state, waited) = self
            .0
            .window
            .wait_timeout_while(state, HANDSHAKE_TIMEOUT, |state| {
                state.connection(port).is_ok_and(|connection| !connection.open)
            })
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let refused = state.connection(port).is_err();
        drop(state);
        if refused {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        if waited.timed_out() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(stream)
    }
}

/// A connection to a service on the iPhone. Dropping it closes the connection.
pub struct MuxStream {
    mux: Arc<Shared>,
    port: u16,
    data: Mutex<Receiver<Vec<u8>>>,
}

impl MuxStream {
    /// Sends `bytes`, waiting while the iPhone's window is full, but not for good.
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let mut rest = bytes;
        while !rest.is_empty() {
            let mut state = lock(&self.mux.state);
            let deadline = Instant::now() + WINDOW_LIMIT;
            let room = loop {
                let connection = state.connection(self.port)?;
                let under_way = connection.sent.wrapping_sub(connection.taken);
                match connection.window.saturating_sub(under_way) as usize {
                    0 => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "the iPhone doesn't take any more data",
                            ));
                        }
                        let waited = self.mux.window.wait_timeout(state, left);
                        state = waited.unwrap_or_else(|poisoned| poisoned.into_inner()).0;
                    }
                    room => break room,
                }
            };
            let (now, later) = rest.split_at(rest.len().min(room).min(MAX_SEGMENT));
            self.mux.send_segment(&mut state, self.port, ACK, now)?;
            rest = later;
        }
        Ok(())
    }

    /// What the iPhone sent next: `None` if nothing came within `timeout`, nothing at all once it
    /// has closed the connection.
    pub fn receive(&self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        match lock(&self.data).recv_timeout(timeout) {
            Ok(data) => {
                // Its window opens again as its data is taken.
                let mut state = lock(&self.mux.state);
                if state.connection(self.port).is_ok() {
                    self.mux.send_segment(&mut state, self.port, ACK, &[])?;
                }
                Ok(Some(data))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Ok(Some(Vec::new())),
        }
    }
}

impl Drop for MuxStream {
    fn drop(&mut self) {
        let mut state = lock(&self.mux.state);
        if state.connection(self.port).is_ok() {
            let _ = self.mux.send_segment(&mut state, self.port, RST, &[]);
        }
        if let Some(connections) = &mut state.connections {
            connections.remove(&self.port);
        }
    }
}

impl State {
    fn connections(&mut self) -> io::Result<&mut HashMap<u16, Connection>> {
        self.connections.as_mut().ok_or_else(|| io::ErrorKind::ConnectionAborted.into())
    }

    fn connection(&mut self, port: u16) -> io::Result<&mut Connection> {
        self.connections()?.get_mut(&port).ok_or_else(|| io::ErrorKind::ConnectionReset.into())
    }
}

impl Shared {
    fn send_segment(&self, state: &mut State, port: u16, flags: u8, data: &[u8]) -> io::Result<()> {
        let connection = state.connection(port)?;
        let mut segment = Vec::with_capacity(TCP_HEADER + data.len());
        segment.extend_from_slice(&port.to_be_bytes());
        segment.extend_from_slice(&connection.remote_port.to_be_bytes());
        segment.extend_from_slice(&connection.sent.to_be_bytes());
        segment.extend_from_slice(&connection.received.to_be_bytes());
        segment.extend_from_slice(&[(TCP_HEADER as u8 / 4) << 4, flags]);
        segment.extend_from_slice(&((WINDOW / WINDOW_UNIT) as u16).to_be_bytes());
        segment.extend_from_slice(&[0; 4]); // no checksum, nothing urgent
        segment.extend_from_slice(data);
        // The opening counts as one byte.
        let counted = data.len() as u32 + u32::from(flags & SYN != 0);
        connection.sent = connection.sent.wrapping_add(counted);
        self.send(state, PROTOCOL_TCP, &segment)
    }

    fn send(&self, state: &mut State, protocol: u32, payload: &[u8]) -> io::Result<()> {
        let length = HEADER + payload.len();
        let mut packet = words(&[protocol, length as u32, MAGIC]);
        packet.extend_from_slice(&state.sent.to_be_bytes());
        packet.extend_from_slice(&state.received.to_be_bytes());
        packet.extend_from_slice(payload);
        state.sent = state.sent.wrapping_add(1);
        // USB carries the transfers of an endpoint in order; if one fails, the iPhone is gone,
        // which the reading end finds out.
        let _ = self.device.write(self.endpoint_out, packet);
        if length.is_multiple_of(BULK_PACKET) {
            let _ = self.device.write(self.endpoint_out, Vec::new());
        }
        if self.device.is_gone() { Err(io::ErrorKind::ConnectionAborted.into()) } else { Ok(()) }
    }

    /// Takes a packet from the iPhone.
    fn take(&self, packet: &[u8]) {
        let mut state = lock(&self.state);
        if packet.len() < HEADER {
            return;
        }
        state.received = u16::from_be_bytes([packet[12], packet[13]]);
        let segment = &packet[HEADER..];
        if word(packet, 0) != PROTOCOL_TCP || segment.len() < TCP_HEADER {
            return;
        }
        let port = u16::from_be_bytes([segment[2], segment[3]]);
        let (flags, header) = (segment[13], usize::from(segment[12] >> 4) * 4);
        let data = segment.get(header..).unwrap_or_default();
        let Ok(connection) = state.connection(port) else { return };
        connection.taken = word(segment, 8);
        connection.window = u32::from(u16::from_be_bytes([segment[14], segment[15]])) * WINDOW_UNIT;
        if flags & RST != 0 {
            let _ = state.connections().map(|connections| connections.remove(&port));
        } else if flags & SYN != 0 {
            connection.open = true;
            connection.received = word(segment, 4).wrapping_add(1);
            let _ = self.send_segment(&mut state, port, ACK, &[]);
        } else {
            connection.received = connection.received.wrapping_add(data.len() as u32);
            if let Some(sender) = connection.data.as_ref().filter(|_| !data.is_empty()) {
                // Nobody there to read it: the stream is being dropped.
                let _ = sender.send(data.to_vec());
            }
            if flags & FIN != 0 {
                connection.data = None;
            }
        }
        self.window.notify_all();
    }
}

/// Hands the iPhone's packets to their connections until it is gone or nobody needs it.
fn receive(mut packets: Packets, shared: &Weak<Shared>) {
    loop {
        let packet = packets.next(Instant::now() + POLL);
        let Some(shared) = shared.upgrade() else { return };
        match packet {
            Ok(packet) => shared.take(&packet),
            Err(err) if err.kind() == io::ErrorKind::TimedOut => {}
            Err(err) => {
                log::debug!("usbmux: {err}");
                // Every connection's reader and writer finds its end.
                lock(&shared.state).connections = None;
                shared.window.notify_all();
                return;
            }
        }
    }
}

/// The iPhone's packets, cut from its transfers.
struct Packets {
    device: UsbDevice,
    endpoint: u8,
    transfer: Transfer,
    buffer: Vec<u8>,
}

impl Packets {
    fn new(device: UsbDevice, endpoint: u8) -> Self {
        let transfer = device.read(endpoint, READ_LENGTH);
        Self { device, endpoint, transfer, buffer: Vec::new() }
    }

    /// The next packet, whole, or an error of kind `TimedOut` at `deadline`.
    fn next(&mut self, deadline: Instant) -> io::Result<Vec<u8>> {
        loop {
            if let Some((start, length)) = next_packet(&self.buffer)?
                && self.buffer.len() >= start + length
            {
                self.buffer.drain(..start);
                return Ok(self.buffer.drain(..length).collect());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let data = self.transfer.wait(left).map_err(gone)?;
            self.buffer.extend(data.ok_or(io::ErrorKind::TimedOut)?);
            self.transfer = self.device.read(self.endpoint, READ_LENGTH);
        }
    }
}

/// Where in `bytes`, which follow a packet, the next one starts, and its length; `None` if they are
/// too few to tell.
fn next_packet(bytes: &[u8]) -> io::Result<Option<(usize, usize)>> {
    let length_at = |start: usize| {
        let header = bytes.get(start..start + SHORT_HEADER)?;
        let length = word(header, 4) as usize;
        let is_known = matches!(
            word(header, 0),
            PROTOCOL_VERSION | PROTOCOL_TEXT | PROTOCOL_SETUP | PROTOCOL_TCP
        );
        Some((is_known && (SHORT_HEADER..=MAX_PACKET).contains(&length)).then_some(length))
    };
    for start in [0, EXTRA] {
        match length_at(start) {
            None => return Ok(None),
            Some(Some(length)) => return Ok(Some((start, length))),
            Some(None) => {}
        }
    }
    Err(io::Error::other("the iPhone's usbmux packets can't be followed"))
}

fn gone(err: UsbError) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, err)
}

fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_be_bytes()).collect()
}

/// The word at `at`, which the caller knows to be there.
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_extra_bytes_are_skipped_only_before_a_packet() {
        let packet = words(&[PROTOCOL_TCP, 40, MAGIC]);
        let after = |extra: &[u8]| [extra, &packet].concat();
        assert_eq!(next_packet(&packet).unwrap(), Some((0, 40)));
        for extra in [[0; 4], [0xff; 4], [0, 0, 0, 6]] {
            assert_eq!(next_packet(&after(&extra)).unwrap(), Some((4, 40)));
            // The rest is still to come.
            assert_eq!(next_packet(&after(&extra)[..11]).unwrap(), None);
        }
        for broken in [after(&[0; 5]), after(&[0; 8]), words(&[9, 40, 40])] {
            assert!(next_packet(&broken).is_err(), "{broken:?}");
        }
    }
}
