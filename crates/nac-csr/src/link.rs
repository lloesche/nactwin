//! The chip link: how the chip's functions in the guest and the chip on the host talk, over a
//! virtio serial port (a TCP connection on the host).
//!
//! Frames are a kind byte, an id (little-endian `u32`), the payload's length (little-endian
//! `u32`) and the payload. In the guest the link is a kernel module of ours
//! (`emu/kernel/modules/csr/nac_csr_link.c`, whose header has the same kinds) that the chip's
//! functions use, and `nac-csrd` carries it to the port, a whole frame at a time:
//!
//! - `hydra_core` owns `/dev/ptap`; for each program that opens it, it forwards what the program
//!   does (opens, requests, closes) and delivers the chip's messages to it, the id being the
//!   open's. When the driver loads it says so first: the chip powers up afresh, as when the unit
//!   starts.
//! - `unifi_sdio`, the Wi-Fi driver, forwards the opens, writes and closes of `/dev/unifi0` and
//!   `/dev/unifiudi0` and delivers the chip's reads to them; it asks the chip what its ioctls,
//!   wireless extensions and proc file return (a call, answered by a return of the same id); and
//!   it registers the network interfaces the chip names. It too says when it loads and unloads.
//! - The chip, whenever it connects to the link, says it has started afresh: what the functions
//!   had with it is gone.
//!
//! [`FromGuest`] are the frames the chip reads, [`ToGuest`] those it writes.

use std::borrow::Cow;
use std::fmt;

/// The most a payload carries: well above any packet tap request or message, and any Synergy
/// primitive.
pub const MAX_PAYLOAD: usize = 64 * 1024;
/// A frame's header: its kind, id and payload length.
pub const HEADER: usize = 9;

mod kind {
    pub const PTAP_OPENED: u8 = 1;
    pub const PTAP_REQUEST: u8 = 2;
    pub const PTAP_CLOSED: u8 = 3;
    pub const PTAP_MESSAGE: u8 = 4;
    pub const RESET: u8 = 5;
    pub const CHIP_RESET: u8 = 6;
    pub const WIFI_PROBED: u8 = 16;
    pub const WIFI_REMOVED: u8 = 17;
    pub const UNIFI_OPENED: u8 = 18;
    pub const UNIFI_WRITE: u8 = 19;
    pub const UNIFI_CLOSED: u8 = 20;
    pub const UNIFI_READ: u8 = 21;
    pub const WIFI_CALL: u8 = 22;
    pub const WIFI_RETURN: u8 = 23;
    pub const WIFI_INTERFACE: u8 = 24;
    pub const WIFI_TRANSMIT: u8 = 25;
    pub const WIFI_RECEIVE: u8 = 26;
    pub const WIFI_EVENT: u8 = 27;
}

/// Carrier state change carried by [`ToGuest::WifiEvent`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Carrier {
    #[default]
    Unchanged = 0,
    Off = 1,
    On = 2,
}

/// Wireless extension rtnetlink event carried by [`ToGuest::WifiEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiEvent {
    /// Scan results are ready (`SIOCGIWSCAN`, `0x8B19`).
    ScanComplete,
    /// Associated AP changed (`SIOCGIWAP`, `0x8B15`); all zeroes means disassociated.
    Ap([u8; 6]),
}

/// The Wi-Fi driver's character devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    /// `/dev/unifi0`, the SME's.
    Unifi,
    /// `/dev/unifiudi0`, for debugging clients.
    Udi,
}

/// A frame from the guest's functions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromGuest {
    /// A program opened the packet tap.
    PtapOpened { client: u32 },
    /// A program wrote a request to the packet tap.
    PtapRequest { client: u32, request: Vec<u8> },
    /// A program closed the packet tap.
    PtapClosed { client: u32 },
    /// The driver loaded; nobody has the packet tap open.
    Reset,
    /// The Wi-Fi driver loaded; nobody has its devices open, and it has no interfaces.
    WifiProbed,
    /// The Wi-Fi driver unloaded.
    WifiRemoved,
    /// A program opened a Wi-Fi device.
    UnifiOpened { client: u32, device: Device },
    /// A program wrote to its Wi-Fi device.
    UnifiWrite { client: u32, bytes: Vec<u8> },
    /// A program closed its Wi-Fi device.
    UnifiClosed { client: u32 },
    /// The Wi-Fi driver asks (see [`crate::wifi::call::Call`]).
    WifiCall { call: u32, request: Vec<u8> },
    /// An Ethernet frame sent on an interface (reserved for the data path).
    WifiTransmit { index: u32, frame: Vec<u8> },
}

/// A frame for the guest's functions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToGuest {
    /// A message for a program to read from the packet tap.
    PtapMessage { client: u32, message: Vec<u8> },
    /// The chip has started afresh.
    ChipReset,
    /// Bytes for a program to read from its Wi-Fi device.
    UnifiRead { client: u32, bytes: Vec<u8> },
    /// The answer to a call: a status (a negative errno, or what the request returns), then
    /// bytes.
    WifiReturn { call: u32, status: i32, bytes: Vec<u8> },
    /// The network interface of the SME's interface `index` is registered with this address,
    /// or not.
    WifiInterface { index: u32, present: bool, address: [u8; 6] },
    /// An Ethernet frame received on an interface.
    WifiReceive { index: u32, frame: Vec<u8> },
    /// A carrier change and/or wireless extension event for an interface.
    WifiEvent { index: u32, carrier: Carrier, event: Option<WifiEvent> },
}

/// A payload larger than a frame carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLarge(pub usize);

impl fmt::Display for TooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a chip link payload of {} bytes", self.0)
    }
}

impl std::error::Error for TooLarge {}

impl ToGuest {
    pub fn encode(&self) -> Result<Vec<u8>, TooLarge> {
        let (kind, id, payload): (u8, u32, Cow<[u8]>) = match self {
            ToGuest::PtapMessage { client, message } => {
                (kind::PTAP_MESSAGE, *client, message.into())
            }
            ToGuest::ChipReset => (kind::CHIP_RESET, 0, Cow::default()),
            ToGuest::UnifiRead { client, bytes } => (kind::UNIFI_READ, *client, bytes.into()),
            ToGuest::WifiReturn { call, status, bytes } => {
                (kind::WIFI_RETURN, *call, [&status.to_le_bytes()[..], bytes].concat().into())
            }
            ToGuest::WifiInterface { index, present, address } => {
                let payload = [&[u8::from(*present)][..], address].concat();
                (kind::WIFI_INTERFACE, *index, payload.into())
            }
            ToGuest::WifiReceive { index, frame } => (kind::WIFI_RECEIVE, *index, frame.into()),
            ToGuest::WifiEvent { index, carrier, event } => {
                let mut payload = [0u8; 20];
                payload[0] = *carrier as u8;
                match event {
                    None => {}
                    Some(WifiEvent::ScanComplete) => {
                        payload[2..4].copy_from_slice(&0x8B19u16.to_le_bytes());
                    }
                    Some(WifiEvent::Ap(bssid)) => {
                        payload[2..4].copy_from_slice(&0x8B15u16.to_le_bytes());
                        // `struct sockaddr`: sa_family = ARPHRD_ETHER (1), followed by 6-byte BSSID.
                        payload[4..6].copy_from_slice(&1u16.to_le_bytes());
                        payload[6..12].copy_from_slice(bssid);
                    }
                }
                (kind::WIFI_EVENT, *index, payload.to_vec().into())
            }
        };
        frame(kind, id, &payload)
    }
}

/// The frame of `kind` with `id` and `payload`.
fn frame(kind: u8, id: u32, payload: &[u8]) -> Result<Vec<u8>, TooLarge> {
    if payload.len() > MAX_PAYLOAD {
        return Err(TooLarge(payload.len()));
    }
    let length = u32::try_from(payload.len()).expect("bounded by MAX_PAYLOAD");
    Ok([&[kind][..], &id.to_le_bytes(), &length.to_le_bytes(), payload].concat())
}

impl FromGuest {
    /// The frame, as the guest writes it.
    pub fn encode(&self) -> Result<Vec<u8>, TooLarge> {
        let (kind, id, payload): (u8, u32, &[u8]) = match self {
            FromGuest::PtapOpened { client } => (kind::PTAP_OPENED, *client, &[]),
            FromGuest::PtapRequest { client, request } => (kind::PTAP_REQUEST, *client, request),
            FromGuest::PtapClosed { client } => (kind::PTAP_CLOSED, *client, &[]),
            FromGuest::Reset => (kind::RESET, 0, &[]),
            FromGuest::WifiProbed => (kind::WIFI_PROBED, 0, &[]),
            FromGuest::WifiRemoved => (kind::WIFI_REMOVED, 0, &[]),
            FromGuest::UnifiOpened { client, device: Device::Unifi } => {
                (kind::UNIFI_OPENED, *client, &[0])
            }
            FromGuest::UnifiOpened { client, device: Device::Udi } => {
                (kind::UNIFI_OPENED, *client, &[1])
            }
            FromGuest::UnifiWrite { client, bytes } => (kind::UNIFI_WRITE, *client, bytes),
            FromGuest::UnifiClosed { client } => (kind::UNIFI_CLOSED, *client, &[]),
            FromGuest::WifiCall { call, request } => (kind::WIFI_CALL, *call, request),
            FromGuest::WifiTransmit { index, frame } => (kind::WIFI_TRANSMIT, *index, frame),
        };
        frame(kind, id, payload)
    }

    /// The frame of `kind` with `id` and `payload`.
    fn decode(kind: u8, id: u32, payload: Vec<u8>) -> Result<Self, DecodeError> {
        let malformed = DecodeError::Payload(kind);
        Ok(match kind {
            kind::PTAP_OPENED => FromGuest::PtapOpened { client: id },
            kind::PTAP_REQUEST => FromGuest::PtapRequest { client: id, request: payload },
            kind::PTAP_CLOSED => FromGuest::PtapClosed { client: id },
            kind::RESET => FromGuest::Reset,
            kind::WIFI_PROBED => FromGuest::WifiProbed,
            kind::WIFI_REMOVED => FromGuest::WifiRemoved,
            kind::UNIFI_OPENED => {
                let device = match payload[..] {
                    [0] => Device::Unifi,
                    [1] => Device::Udi,
                    _ => return Err(malformed),
                };
                FromGuest::UnifiOpened { client: id, device }
            }
            kind::UNIFI_WRITE => FromGuest::UnifiWrite { client: id, bytes: payload },
            kind::UNIFI_CLOSED => FromGuest::UnifiClosed { client: id },
            kind::WIFI_CALL => FromGuest::WifiCall { call: id, request: payload },
            kind::WIFI_TRANSMIT => FromGuest::WifiTransmit { index: id, frame: payload },
            other => return Err(DecodeError::Kind(other)),
        })
    }
}

/// Why the stream isn't the chip link: the link can't be resynchronised, so it ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Kind(u8),
    Length(usize),
    /// A frame of this kind whose payload isn't what the kind carries.
    Payload(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Kind(kind) => write!(f, "unknown chip link frame kind {kind}"),
            DecodeError::Length(length) => write!(f, "chip link frame of {length} bytes"),
            DecodeError::Payload(kind) => write!(f, "malformed chip link frame of kind {kind}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Cuts a byte stream into whole frames, as they are, without looking into them: what
/// `nac-csrd` hands the guest's link one at a time.
#[derive(Debug, Default)]
pub struct Splitter {
    buffer: Vec<u8>,
}

impl Splitter {
    /// Feeds bytes; returns the frames they completed. A frame's length beyond
    /// [`MAX_PAYLOAD`] means the stream isn't the link.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, DecodeError> {
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while let Some(header) = self.buffer.get(..HEADER) {
            let length = u32::from_le_bytes(header[5..9].try_into().expect("four bytes")) as usize;
            if length > MAX_PAYLOAD {
                return Err(DecodeError::Length(length));
            }
            if self.buffer.len() < HEADER + length {
                break;
            }
            frames.push(self.buffer.drain(..HEADER + length).collect());
        }
        Ok(frames)
    }

    /// Forgets a frame begun (its sender has gone).
    pub fn reset(&mut self) {
        self.buffer.clear();
    }
}

/// Collects the guest's frames from a byte stream.
#[derive(Debug, Default)]
pub struct Decoder {
    splitter: Splitter,
}

impl Decoder {
    /// Feeds bytes; returns the frames they completed.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<FromGuest>, DecodeError> {
        let frames = self.splitter.feed(bytes)?;
        frames
            .into_iter()
            .map(|mut frame| {
                let id = u32::from_le_bytes(frame[1..5].try_into().expect("four bytes"));
                let payload = frame.split_off(HEADER);
                FromGuest::decode(frame[0], id, payload)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_survive_any_split() {
        let frames = [
            FromGuest::Reset,
            FromGuest::PtapOpened { client: 7 },
            FromGuest::PtapRequest { client: 7, request: vec![0x50, 0, 5] },
            FromGuest::PtapClosed { client: 7 },
            FromGuest::WifiProbed,
            FromGuest::UnifiOpened { client: 2, device: Device::Udi },
            FromGuest::UnifiWrite { client: 2, bytes: vec![1, 4, 0, 0] },
            FromGuest::UnifiClosed { client: 2 },
            FromGuest::WifiCall { call: 5, request: vec![3] },
            FromGuest::WifiTransmit { index: 1, frame: vec![0xFF; 14] },
            FromGuest::WifiRemoved,
        ];
        let bytes: Vec<u8> = frames.iter().flat_map(|frame| frame.encode().unwrap()).collect();
        for split in 0..bytes.len() {
            let mut decoder = Decoder::default();
            let mut decoded = decoder.feed(&bytes[..split]).unwrap();
            decoded.extend(decoder.feed(&bytes[split..]).unwrap());
            assert_eq!(decoded, frames, "split at {split}");
        }
    }

    /// The layouts `unifi_sdio` reads.
    #[test]
    fn frames_for_the_guest_are_the_drivers() {
        let encode = |frame: ToGuest| frame.encode().unwrap();
        assert_eq!(
            encode(ToGuest::WifiReturn { call: 1, status: -95, bytes: vec![7] }),
            [23, 1, 0, 0, 0, 5, 0, 0, 0, 0xA1, 0xFF, 0xFF, 0xFF, 7]
        );
        assert_eq!(
            encode(ToGuest::WifiInterface { index: 1, present: true, address: [2, 3, 4, 5, 6, 7] }),
            [24, 1, 0, 0, 0, 7, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7]
        );
        assert_eq!(encode(ToGuest::ChipReset), [6, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            encode(ToGuest::WifiEvent {
                index: 0,
                carrier: Carrier::On,
                event: Some(WifiEvent::Ap([0x02, 0x4E, 0x41, 0x43, 0x57, 0x01])),
            }),
            [
                27, 0, 0, 0, 0, 20, 0, 0, 0, 2, 0, 0x15, 0x8B, 1, 0, 0x02, 0x4E, 0x41, 0x43, 0x57,
                0x01, 0, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        let huge = ToGuest::UnifiRead { client: 1, bytes: vec![0; MAX_PAYLOAD + 1] };
        assert_eq!(huge.encode(), Err(TooLarge(MAX_PAYLOAD + 1)));
    }

    #[test]
    fn a_foreign_stream_is_refused() {
        assert_eq!(
            Decoder::default().feed(&[9, 0, 0, 0, 0, 0, 0, 0, 0]),
            Err(DecodeError::Kind(9))
        );
        // A frame the guest doesn't send.
        assert_eq!(
            Decoder::default().feed(&[kind::UNIFI_READ, 0, 0, 0, 0, 0, 0, 0, 0]),
            Err(DecodeError::Kind(kind::UNIFI_READ))
        );
        let huge = [&[kind::PTAP_REQUEST, 0, 0, 0, 0][..], &u32::MAX.to_le_bytes()].concat();
        assert!(matches!(Decoder::default().feed(&huge), Err(DecodeError::Length(_))));
        assert_eq!(
            Decoder::default().feed(&[kind::UNIFI_OPENED, 0, 0, 0, 0, 1, 0, 0, 0, 2]),
            Err(DecodeError::Payload(kind::UNIFI_OPENED))
        );
    }

    /// The splitter hands on whole frames and forgets a partial one on reset.
    #[test]
    fn the_splitter_cuts_whole_frames() {
        let frame = ToGuest::UnifiRead { client: 3, bytes: vec![1, 2] }.encode().unwrap();
        let mut splitter = Splitter::default();
        assert_eq!(splitter.feed(&frame[..5]).unwrap(), Vec::<Vec<u8>>::new());
        splitter.reset();
        assert_eq!(splitter.feed(&[&frame[..], &frame[..3]].concat()).unwrap(), [frame]);
    }

    /// The kinds are the guest's: `nac_csr_link.h` names each with the same value.
    #[test]
    fn the_kinds_are_the_guest_links() {
        let header = include_str!("../../../emu/kernel/modules/csr/nac_csr_link.h");
        let kinds = [
            ("NAC_CSR_PTAP_OPENED", kind::PTAP_OPENED),
            ("NAC_CSR_PTAP_REQUEST", kind::PTAP_REQUEST),
            ("NAC_CSR_PTAP_CLOSED", kind::PTAP_CLOSED),
            ("NAC_CSR_PTAP_MESSAGE", kind::PTAP_MESSAGE),
            ("NAC_CSR_RESET", kind::RESET),
            ("NAC_CSR_CHIP_RESET", kind::CHIP_RESET),
            ("NAC_CSR_WIFI_PROBED", kind::WIFI_PROBED),
            ("NAC_CSR_WIFI_REMOVED", kind::WIFI_REMOVED),
            ("NAC_CSR_UNIFI_OPENED", kind::UNIFI_OPENED),
            ("NAC_CSR_UNIFI_WRITE", kind::UNIFI_WRITE),
            ("NAC_CSR_UNIFI_CLOSED", kind::UNIFI_CLOSED),
            ("NAC_CSR_UNIFI_READ", kind::UNIFI_READ),
            ("NAC_CSR_WIFI_CALL", kind::WIFI_CALL),
            ("NAC_CSR_WIFI_RETURN", kind::WIFI_RETURN),
            ("NAC_CSR_WIFI_INTERFACE", kind::WIFI_INTERFACE),
            ("NAC_CSR_WIFI_TRANSMIT", kind::WIFI_TRANSMIT),
            ("NAC_CSR_WIFI_RECEIVE", kind::WIFI_RECEIVE),
            ("NAC_CSR_WIFI_EVENT", kind::WIFI_EVENT),
        ];
        for (name, value) in kinds {
            assert!(header.contains(&format!("\t{name} = {value},\n")), "{name} = {value}");
        }
        assert!(
            header
                .contains(&format!("#define NAC_CSR_MAX_PAYLOAD ({} * 1024)", MAX_PAYLOAD / 1024))
        );
    }
}
