//! The chip at work on the host: it serves the guest's functions over the chip link until the
//! link ends, running the chip's timers in between. It starts afresh on the link, and says so
//! first; each time the driver loads, the chip powers up afresh again, and each time the Wi-Fi
//! driver loads, so does the chip's Wi-Fi.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Instant;

use crate::hydra::{self, Delivery, Hydra};
use crate::link::{Decoder, FromGuest, ToGuest};
use crate::ptap::Request;
use crate::wifi::{self, Control, Network, Wifi};

/// Maximum incoming slirp Ethernet frames queued in the chip inbox before dropping new frames.
const MAX_INFLIGHT_NET_FRAMES: usize = 128;

/// Event inbox for [`run_with_wifi`], allowing the caller's network reader thread to deliver
/// bounded Ethernet frames directly without an extra forwarder thread.
pub struct Events {
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    inflight_net: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

impl Events {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            inflight_net: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Bounded handle for delivering incoming host Ethernet frames into this inbox.
    pub fn net_sink(&self) -> NetSink {
        NetSink {
            tx: self.tx.clone(),
            inflight: Arc::clone(&self.inflight_net),
            closed: Arc::clone(&self.closed),
        }
    }
}

/// Bounded sender for host-to-guest Ethernet frames into [`Events`].
#[derive(Clone)]
pub struct NetSink {
    tx: mpsc::Sender<Event>,
    inflight: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
}

impl NetSink {
    /// Queues `frame` if below [`MAX_INFLIGHT_NET_FRAMES`], dropping on overflow. Returns `false`
    /// once the chip loop has exited.
    pub fn send(&self, frame: Vec<u8>) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let prev = self.inflight.try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_INFLIGHT_NET_FRAMES).then_some(n + 1)
        });
        if prev.is_err() {
            return !self.closed.load(Ordering::Acquire);
        }
        if self.tx.send(Event::NetFrame(frame)).is_err() {
            self.inflight.fetch_sub(1, Ordering::Release);
            return false;
        }
        true
    }
}

struct RunnerGuard<'a> {
    control: &'a Control,
    closed: Arc<AtomicBool>,
}

impl Drop for RunnerGuard<'_> {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.control.detach();
    }
}

enum Event {
    Guest(io::Result<Option<FromGuest>>),
    WifiControl(Network),
    NetFrame(Vec<u8>),
}

/// Serves the guest's functions with an idle Wi-Fi air (convenience wrapper over [`run_with_wifi`]).
pub fn run(
    reader: impl Read + Send + 'static,
    writer: impl Write,
    address: [u8; 6],
    log: impl FnMut(String),
) -> io::Result<()> {
    run_with_wifi(reader, writer, address, &Control::default(), Events::new(), None, log)
}

/// Serves the guest's functions with a chip whose Bluetooth controller has `address`, driven live
/// by `wifi_control` and optionally sending authorized Ethernet frames to `net_tx`.
pub fn run_with_wifi(
    reader: impl Read + Send + 'static,
    mut writer: impl Write,
    address: [u8; 6],
    wifi_control: &Control,
    events: Events,
    net_tx: Option<mpsc::SyncSender<Vec<u8>>>,
    mut log: impl FnMut(String),
) -> io::Result<()> {
    let Events { tx: events_tx, rx: inbox, inflight_net, closed } = events;
    let _guard = RunnerGuard { control: wifi_control, closed };
    let initial_network = wifi_control.attach(events_tx.clone(), Event::WifiControl);
    let mut chip = Chip {
        address,
        network: initial_network.clone(),
        hydra: crate::chip(address),
        wifi: Wifi::with_network(initial_network),
    };

    let guest_tx = events_tx;
    thread::Builder::new().name("chip link".into()).spawn(move || {
        let _ = guest_tx.send(Event::Guest(read_frames(reader, &guest_tx)));
    })?;

    // What the guest's functions had with an earlier chip is gone.
    send(&mut writer, [ToGuest::ChipReset], &mut log)?;
    loop {
        let next = match chip.deadline() {
            Some(due) => inbox.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let now = Instant::now();
        let mut replies = match next {
            Ok(Event::Guest(Ok(Some(frame)))) => chip.frame(frame, now, net_tx.as_ref(), &mut log),
            // The guest's end closed the link, or the reader ended.
            Ok(Event::Guest(Ok(None))) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(Event::Guest(Err(err))) => return Err(err),
            Ok(Event::WifiControl(network)) => {
                chip.network = network.clone();
                wifi(chip.wifi.set_network(network), net_tx.as_ref(), &mut log)
            }
            Ok(Event::NetFrame(frame)) => {
                inflight_net.fetch_sub(1, Ordering::Release);
                wifi(chip.wifi.net_receive(frame), net_tx.as_ref(), &mut log)
            }
            Err(RecvTimeoutError::Timeout) => Vec::new(),
        };
        // Always fire due timers even when events are arriving continuously, preventing starvation.
        if chip.deadline().is_some_and(|due| now >= due) {
            replies.extend(bluetooth(chip.hydra.timer(now), &mut log));
            replies.extend(wifi(chip.wifi.timer(now), net_tx.as_ref(), &mut log));
        }
        send(&mut writer, replies, &mut log)?;
    }
}

/// Writes the chip's frames; one too large for the link is logged and dropped.
fn send(
    writer: &mut impl Write,
    frames: impl IntoIterator<Item = ToGuest>,
    log: &mut impl FnMut(String),
) -> io::Result<()> {
    for frame in frames {
        match frame.encode() {
            Ok(bytes) => writer.write_all(&bytes)?,
            Err(err) => log(format!("chip link: {err} dropped")),
        }
    }
    writer.flush()
}

/// Reads frames until the stream ends, passing each on; the last thing sent is the end
/// (`None`) or the error.
fn read_frames(
    mut reader: impl Read,
    events: &mpsc::Sender<Event>,
) -> io::Result<Option<FromGuest>> {
    let mut decoder = Decoder::default();
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => return Ok(None),
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        for frame in decoder.feed(&buffer[..read]).map_err(io::Error::other)? {
            if events.send(Event::Guest(Ok(Some(frame)))).is_err() {
                return Ok(None);
            }
        }
    }
}

/// The chip: its services behind the packet tap, and its Wi-Fi behind the Wi-Fi driver.
struct Chip {
    address: [u8; 6],
    network: Network,
    hydra: Hydra,
    wifi: Wifi,
}

impl Chip {
    fn deadline(&self) -> Option<Instant> {
        match (self.hydra.deadline(), self.wifi.deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Passes one frame from the guest to the chip; returns the chip's frames.
    fn frame(
        &mut self,
        frame: FromGuest,
        now: Instant,
        net_tx: Option<&mpsc::SyncSender<Vec<u8>>>,
        log: &mut impl FnMut(String),
    ) -> Vec<ToGuest> {
        match frame {
            FromGuest::Reset => {
                log("the driver loaded: the chip powers up".into());
                self.hydra = crate::chip(self.address);
                Vec::new()
            }
            FromGuest::PtapOpened { client } => {
                log(format!("/dev/ptap opened ({client})"));
                Vec::new()
            }
            FromGuest::PtapRequest { client, request } => match Request::parse(&request) {
                Ok(request) => {
                    if !matches!(request, Request::Enqueue { .. }) {
                        log(format!("/dev/ptap ({client}): {request:?}"));
                    }
                    bluetooth(self.hydra.request(client, &request, now), log)
                }
                Err(err) => {
                    log(format!("/dev/ptap ({client}): {err}: {request:02x?}"));
                    Vec::new()
                }
            },
            FromGuest::PtapClosed { client } => {
                log(format!("/dev/ptap closed ({client})"));
                self.hydra.closed(client);
                Vec::new()
            }
            FromGuest::WifiProbed => {
                log("Wi-Fi: the driver loaded: the Wi-Fi powers up".into());
                self.wifi = Wifi::with_network(self.network.clone());
                Vec::new()
            }
            FromGuest::WifiRemoved => {
                log("Wi-Fi: the driver unloaded".into());
                Vec::new()
            }
            FromGuest::UnifiOpened { client, device } => {
                wifi(self.wifi.opened(client, device), net_tx, log)
            }
            FromGuest::UnifiWrite { client, bytes } => {
                wifi(self.wifi.write(client, &bytes), net_tx, log)
            }
            FromGuest::UnifiClosed { client } => wifi(self.wifi.closed(client), net_tx, log),
            FromGuest::WifiCall { call, request } => {
                wifi(self.wifi.call_at(call, &request, now), net_tx, log)
            }
            FromGuest::WifiTransmit { index, frame } => {
                wifi(self.wifi.transmit(index, frame, now), net_tx, log)
            }
        }
    }
}

/// The frames and log lines of what the Hydra services did.
fn bluetooth(outcome: hydra::Outcome, log: &mut impl FnMut(String)) -> Vec<ToGuest> {
    outcome.notices.iter().for_each(|notice| log(format!("Bluetooth: {notice}")));
    outcome
        .deliveries
        .into_iter()
        .map(|Delivery { client, message }| ToGuest::PtapMessage {
            client,
            message: message.encode(),
        })
        .collect()
}

/// The frames and log lines of what the Wi-Fi did (routing authorized TX frames to `net_tx`).
fn wifi(
    outcome: wifi::Outcome,
    net_tx: Option<&mpsc::SyncSender<Vec<u8>>>,
    log: &mut impl FnMut(String),
) -> Vec<ToGuest> {
    outcome.notices.into_iter().for_each(|notice| log(format!("Wi-Fi: {notice}")));
    let mut frames = Vec::new();
    for output in outcome.outputs {
        match output {
            wifi::Output::Read { client, bytes } => {
                frames.push(ToGuest::UnifiRead { client, bytes });
            }
            wifi::Output::Return { call, status, bytes } => {
                frames.push(ToGuest::WifiReturn { call, status, bytes });
            }
            wifi::Output::Interface { index, present, address } => {
                frames.push(ToGuest::WifiInterface { index, present, address });
            }
            wifi::Output::Event { index, carrier, event } => {
                frames.push(ToGuest::WifiEvent { index, carrier, event });
            }
            wifi::Output::Receive { index, frame } => {
                frames.push(ToGuest::WifiReceive { index, frame });
            }
            wifi::Output::NetSend { frame } => {
                if let Some(tx) = net_tx {
                    let _ = tx.try_send(frame);
                }
            }
        }
    }
    frames
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};

    use super::*;
    use crate::link::Splitter;
    use crate::ptap::Message;

    const ADDRESS: [u8; 6] = [0x02, 0x01, 0x43, 0x41, 0x4E, 0x02];

    /// A driver's packet tap requests and the chip's answers, over a real socket.
    #[test]
    fn the_chip_answers_over_the_link() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut guest = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (host, _) = listener.accept().unwrap();
        let reader = host.try_clone().unwrap();
        let chip = thread::spawn(move || run(reader, host, ADDRESS, |_| {}));

        let register = [0x50, 0, 1, 0, 0, 0x00, 0x01];
        for frame in [
            FromGuest::Reset,
            FromGuest::PtapOpened { client: 3 },
            FromGuest::PtapRequest { client: 3, request: register.to_vec() },
        ] {
            guest.write_all(&frame.encode().unwrap()).unwrap();
        }
        let mut splitter = Splitter::default();
        let mut received = Vec::new();
        let mut buffer = [0; 256];
        while received.len() < 3 {
            let read = guest.read(&mut buffer).unwrap();
            received.extend(splitter.feed(&buffer[..read]).unwrap());
        }
        let expected = [
            ToGuest::ChipReset,
            ToGuest::PtapMessage {
                client: 3,
                message: Message::Response { request: 1, token: 0, status: 0 }.encode(),
            },
            ToGuest::PtapMessage {
                client: 3,
                message: Message::ServiceEntered { service: 2 }.encode(),
            },
        ];
        assert_eq!(received, expected.map(|frame| frame.encode().unwrap()));
        drop(guest);
        chip.join().unwrap().unwrap();
    }

    /// Whatever the guest sends, the chip doesn't fail: each frame of a random stream, whole or
    /// not, is taken or refused.
    #[test]
    fn no_stream_from_the_guest_brings_the_chip_down() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut chip = Chip {
            address: ADDRESS,
            network: Network::default(),
            hydra: crate::chip(ADDRESS),
            wifi: Wifi::new(),
        };
        let mut log = |_| {};
        chip.frame(
            FromGuest::UnifiOpened { client: 1, device: crate::link::Device::Unifi },
            Instant::now(),
            None,
            &mut log,
        );
        for round in 0..20_000 {
            let length = (random() % 96) as usize;
            let mut bytes: Vec<u8> = (0..length).map(|_| random() as u8).collect();
            // Some primitives of the router's classes, some HIP signals, some anything.
            let prefix: &[u8] = match round % 3 {
                0 => &[0x01, 0x04],
                1 => &[0x53, 0x04, 0, 0, 0, 0],
                _ => &[],
            };
            bytes.splice(0..0, prefix.iter().copied());
            // The stream itself: refused, or frames.
            let _ = crate::link::Decoder::default().feed(&bytes);
            let frames = [
                FromGuest::UnifiWrite { client: 1, bytes: bytes.clone() },
                FromGuest::WifiCall { call: round, request: bytes.clone() },
                FromGuest::WifiTransmit { index: 0, frame: bytes.clone() },
                FromGuest::PtapRequest { client: 1, request: bytes },
            ];
            for frame in frames {
                for reply in chip.frame(frame, Instant::now(), None, &mut log) {
                    // Every reply fits the link, or the runner drops it.
                    let _ = reply.encode();
                }
            }
        }
    }
}
