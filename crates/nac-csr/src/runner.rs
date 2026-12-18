//! The chip at work on the host: it serves the guest's functions over the chip link until the
//! link ends, running the chip's timers in between. It starts afresh on the link, and says so
//! first; each time the driver loads, the chip powers up afresh again, and each time the Wi-Fi
//! driver loads, so does the chip's Wi-Fi.

use std::io::{self, Read, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Instant;

use crate::hydra::{self, Delivery, Hydra};
use crate::link::{Decoder, FromGuest, ToGuest};
use crate::ptap::Request;
use crate::wifi::{self, Wifi};

/// Serves the guest's functions with a chip whose Bluetooth controller has the address
/// `address`: frames arrive through `reader` (read on a thread of its own), the chip's frames go
/// out through `writer`, and `log` hears what the firmware does with the chip. Returns when the
/// link closes, or with the error that ended it (a stream that isn't the link, among others).
pub fn run(
    reader: impl Read + Send + 'static,
    mut writer: impl Write,
    address: [u8; 6],
    mut log: impl FnMut(String),
) -> io::Result<()> {
    let mut chip = Chip { address, hydra: crate::chip(address), wifi: Wifi::new() };
    let (frames, inbox) = mpsc::channel();
    thread::Builder::new().name("chip link".into()).spawn(move || {
        let _ = frames.send(read_frames(reader, &frames));
    })?;
    // What the guest's functions had with an earlier chip is gone.
    send(&mut writer, [ToGuest::ChipReset], &mut log)?;
    loop {
        let next = match chip.hydra.deadline() {
            Some(due) => inbox.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let now = Instant::now();
        let replies = match next {
            Ok(Ok(Some(frame))) => chip.frame(frame, now, &mut log),
            // The guest's end closed the link, or the reader ended.
            Ok(Ok(None)) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(Err(err)) => return Err(err),
            Err(RecvTimeoutError::Timeout) => bluetooth(chip.hydra.timer(now), &mut log),
        };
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
    frames: &mpsc::Sender<io::Result<Option<FromGuest>>>,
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
            if frames.send(Ok(Some(frame))).is_err() {
                return Ok(None);
            }
        }
    }
}

/// The chip: its services behind the packet tap, and its Wi-Fi behind the Wi-Fi driver.
struct Chip {
    address: [u8; 6],
    hydra: Hydra,
    wifi: Wifi,
}

impl Chip {
    /// Passes one frame from the guest to the chip; returns the chip's frames.
    fn frame(
        &mut self,
        frame: FromGuest,
        now: Instant,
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
                self.wifi = Wifi::new();
                Vec::new()
            }
            FromGuest::WifiRemoved => {
                log("Wi-Fi: the driver unloaded".into());
                Vec::new()
            }
            FromGuest::UnifiOpened { client, device } => {
                wifi(self.wifi.opened(client, device), log)
            }
            FromGuest::UnifiWrite { client, bytes } => wifi(self.wifi.write(client, &bytes), log),
            FromGuest::UnifiClosed { client } => wifi(self.wifi.closed(client), log),
            FromGuest::WifiCall { call, request } => wifi(self.wifi.call(call, &request), log),
            // Not emulated yet: the air is empty.
            FromGuest::WifiTransmit { .. } => Vec::new(),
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

/// The frames and log lines of what the Wi-Fi did.
fn wifi(outcome: wifi::Outcome, log: &mut impl FnMut(String)) -> Vec<ToGuest> {
    outcome.notices.into_iter().for_each(|notice| log(format!("Wi-Fi: {notice}")));
    outcome
        .outputs
        .into_iter()
        .map(|output| match output {
            wifi::Output::Read { client, bytes } => ToGuest::UnifiRead { client, bytes },
            wifi::Output::Return { call, status, bytes } => {
                ToGuest::WifiReturn { call, status, bytes }
            }
            wifi::Output::Interface { index, present, address } => {
                ToGuest::WifiInterface { index, present, address }
            }
        })
        .collect()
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
        let mut chip = Chip { address: ADDRESS, hydra: crate::chip(ADDRESS), wifi: Wifi::new() };
        let mut log = |_| {};
        chip.frame(
            FromGuest::UnifiOpened { client: 1, device: crate::link::Device::Unifi },
            Instant::now(),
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
                FromGuest::PtapRequest { client: 1, request: bytes },
            ];
            for frame in frames {
                for reply in chip.frame(frame, Instant::now(), &mut log) {
                    // Every reply fits the link, or the runner drops it.
                    let _ = reply.encode();
                }
            }
        }
    }
}
