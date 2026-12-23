//! The USB redirection protocol (usbredir, version 0.7), the device's end of it.
//!
//! QEMU's `usb-redir` device puts a USB device on the emulated machine's bus and tunnels every
//! transfer to it over a byte stream; the other end *is* the device (either an emulated device
//! such as `nac-atb` or a host bridge for physical USB devices such as `nac-usb`). The protocol
//! is documented by the usbredir project (`docs/usb-redirection-protocol.md`); the names follow
//! it: QEMU is the *usb-guest*, this end the *usb-host*.
//!
//! Every packet is a header (type, length of what follows, an id that pairs a reply with its
//! request) and a type-specific header, then data for transfers. Integers are little endian,
//! structures packed. Both sides start with `hello`, which names their capabilities; the header's
//! id is 64 bits wide once both have [`Capability::Ids64`]. This end announces a fixed set
//! ([`CAPABILITIES`]) and adapts to what the peer has.

use std::fmt;

pub use crate::usbredir_link::{UsbRedirDevice, UsbRedirHandle, UsbRedirLink, UsbRedirObserver};

/// Capabilities of the protocol, by bit number in `hello`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Capability {
    /// `device_connect` carries the device's release number.
    ConnectDeviceVersion = 1,
    /// `ep_info` carries each endpoint's maximum packet size.
    EpInfoMaxPacketSize = 4,
    /// Packet ids are 64 bits wide.
    Ids64 = 5,
    /// Bulk packets carry a 32-bit length.
    BulkLength32 = 6,
}

/// What this end announces: all four, none of which it can do without (the maximum packet size
/// is needed for high-speed bulk endpoints).
pub const CAPABILITIES: [Capability; 4] = [
    Capability::ConnectDeviceVersion,
    Capability::EpInfoMaxPacketSize,
    Capability::Ids64,
    Capability::BulkLength32,
];

/// The capability bits of a `hello`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities(u32);

impl Capabilities {
    /// Builds a capability bitmask from `capabilities`.
    pub fn of(capabilities: &[Capability]) -> Self {
        Self(capabilities.iter().fold(0, |bits, &cap| bits | (1 << cap as u32)))
    }

    /// Whether `capability` is set in this bitmask.
    pub fn has(self, capability: Capability) -> bool {
        self.0 & (1 << capability as u32) != 0
    }

    /// What both ends have: what the packets after `hello` use.
    pub fn common(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// The status of a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Success = 0,
    Cancelled = 1,
    Invalid = 2,
    IoError = 3,
    Stall = 4,
    Timeout = 5,
    Babble = 6,
}

/// Endpoint transfer types, as in USB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EndpointType {
    Control = 0,
    Iso = 1,
    Bulk = 2,
    Interrupt = 3,
}

/// The device's bus speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Speed {
    Low = 0,
    Full = 1,
    High = 2,
    Super = 3,
    Unknown = 255,
}

/// Packet types, as numbered by the protocol.
mod kind {
    pub const HELLO: u32 = 0;
    pub const DEVICE_CONNECT: u32 = 1;
    pub const DEVICE_DISCONNECT: u32 = 2;
    pub const RESET: u32 = 3;
    pub const INTERFACE_INFO: u32 = 4;
    pub const EP_INFO: u32 = 5;
    pub const SET_CONFIGURATION: u32 = 6;
    pub const GET_CONFIGURATION: u32 = 7;
    pub const CONFIGURATION_STATUS: u32 = 8;
    pub const SET_ALT_SETTING: u32 = 9;
    pub const GET_ALT_SETTING: u32 = 10;
    pub const ALT_SETTING_STATUS: u32 = 11;
    pub const START_ISO_STREAM: u32 = 12;
    pub const STOP_ISO_STREAM: u32 = 13;
    pub const ISO_STREAM_STATUS: u32 = 14;
    pub const START_INTERRUPT_RECEIVING: u32 = 15;
    pub const STOP_INTERRUPT_RECEIVING: u32 = 16;
    pub const INTERRUPT_RECEIVING_STATUS: u32 = 17;
    pub const CANCEL_DATA_PACKET: u32 = 21;
    pub const CONTROL_PACKET: u32 = 100;
    pub const BULK_PACKET: u32 = 101;
    pub const INTERRUPT_PACKET: u32 = 103;
}

/// A USB control request (the setup stage), as a control packet carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl Setup {
    /// Device to host.
    pub fn is_in(&self) -> bool {
        self.request_type & 0x80 != 0
    }

    /// Encodes the 8-byte standard USB setup packet (little-endian fields).
    pub fn to_wire(self) -> [u8; 8] {
        let value = self.value.to_le_bytes();
        let index = self.index.to_le_bytes();
        let length = self.length.to_le_bytes();
        [
            self.request_type,
            self.request,
            value[0],
            value[1],
            index[0],
            index[1],
            length[0],
            length[1],
        ]
    }

    /// Decodes the 8-byte standard USB setup packet.
    pub fn from_wire(wire: [u8; 8]) -> Self {
        let short = |at: usize| u16::from_le_bytes([wire[at], wire[at + 1]]);
        Self {
            request_type: wire[0],
            request: wire[1],
            value: short(2),
            index: short(4),
            length: short(6),
        }
    }
}

/// A packet from the usb-guest (QEMU).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestPacket {
    /// Initial capability exchange from QEMU.
    Hello { version: String, capabilities: Capabilities },
    /// USB bus reset of the device.
    Reset,
    /// Select a device configuration (`SET_CONFIGURATION`).
    SetConfiguration { id: u64, configuration: u8 },
    /// Query the active device configuration (`GET_CONFIGURATION`).
    GetConfiguration { id: u64 },
    /// Select an interface alternate setting (`SET_INTERFACE`).
    SetAltSetting { id: u64, interface: u8, alt: u8 },
    /// Query an interface's active alternate setting (`GET_INTERFACE`).
    GetAltSetting { id: u64, interface: u8 },
    /// Start an isochronous stream on `endpoint`.
    StartIsoStream { id: u64, endpoint: u8 },
    /// Stop an isochronous stream on `endpoint`.
    StopIsoStream { id: u64, endpoint: u8 },
    /// Begin continuous polling on an interrupt IN `endpoint`.
    StartInterruptReceiving { id: u64, endpoint: u8 },
    /// Stop continuous polling on an interrupt IN `endpoint`.
    StopInterruptReceiving { id: u64, endpoint: u8 },
    /// Cancel a previously submitted data packet by `id`.
    CancelDataPacket { id: u64 },
    /// A control transfer; `data` is what an OUT transfer sends.
    Control { id: u64, endpoint: u8, setup: Setup, data: Vec<u8> },
    /// A bulk transfer: for an OUT endpoint `data` is what it sends; an IN endpoint asks for up
    /// to `length` bytes.
    Bulk { id: u64, endpoint: u8, length: u32, data: Vec<u8> },
    /// A single interrupt transfer: for an OUT endpoint `data` is what it sends; an IN endpoint
    /// asks for up to `length` bytes.
    Interrupt { id: u64, endpoint: u8, length: u16, data: Vec<u8> },
    /// A packet this end doesn't model.
    Other { kind: u32, id: u64 },
}

/// What a device says of its endpoints: type, polling interval, interface and maximum packet
/// size, for endpoint addresses `0x00`–`0x0f` (out) and `0x80`–`0x8f` (in).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointInfo {
    pub endpoints: Vec<Endpoint>,
}

/// One endpoint entry in [`EndpointInfo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub address: u8,
    pub kind: EndpointType,
    pub interval: u8,
    pub interface: u8,
    pub max_packet_size: u16,
}

/// The device's interfaces in their current alternate settings: number, class, subclass,
/// protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceInfo {
    pub interfaces: Vec<[u8; 4]>,
}

/// The device's identity as `device_connect` announces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceConnect {
    pub speed: Speed,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub device_version: u16,
}

/// A packet from this end (the device) to the usb-guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostPacket {
    /// Initial handshake carrying a version string (at most 63 ASCII bytes).
    Hello { version: &'static str },
    /// Announce the USB device on QEMU's virtual port.
    DeviceConnect(DeviceConnect),
    /// Announce that the USB device was unplugged from the host.
    DeviceDisconnect,
    /// Announce the active configuration's interfaces.
    InterfaceInfo(InterfaceInfo),
    /// Announce the active configuration's endpoints.
    EpInfo(EndpointInfo),
    /// Reply to `SetConfiguration` or `GetConfiguration`.
    ConfigurationStatus { id: u64, status: Status, configuration: u8 },
    /// Reply to `SetAltSetting` or `GetAltSetting`.
    AltSettingStatus { id: u64, status: Status, interface: u8, alt: u8 },
    /// Reply to `StartIsoStream` or `StopIsoStream`.
    IsoStreamStatus { id: u64, status: Status, endpoint: u8 },
    /// Reply to `StartInterruptReceiving` or `StopInterruptReceiving`.
    InterruptReceivingStatus { id: u64, status: Status, endpoint: u8 },
    /// The reply to a control transfer: `length` is what was transferred, `data` what an IN
    /// transfer returns.
    Control { id: u64, endpoint: u8, setup: Setup, status: Status, length: u16, data: Vec<u8> },
    /// The reply to a bulk transfer: `length` is what was transferred, `data` what an IN
    /// transfer returns.
    Bulk { id: u64, endpoint: u8, status: Status, length: u32, data: Vec<u8> },
    /// Data from an interrupt IN endpoint (sent with `id = 0` once receiving was started) or the
    /// reply to a one-shot interrupt transfer (paired by `id`).
    Interrupt { id: u64, endpoint: u8, status: Status, length: u16, data: Vec<u8> },
}

/// A packet that breaks the protocol: the connection can't go on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("usbredir packet of type {kind} is too short ({length} bytes)")]
    Short { kind: u32, length: usize },
    #[error("usbredir packet of {0} bytes is implausibly long")]
    TooLong(u32),
    #[error("the usb-guest's first packet isn't hello (type {0})")]
    NoHello(u32),
    #[error("the usb-guest sent a second hello after negotiation")]
    DuplicateHello,
}

/// Maximum transfer payload accepted in a single data packet (1 MiB).
pub const MAX_TRANSFER_DATA: u32 = 1 << 20;
/// The longest packet body accepted: a full [`MAX_TRANSFER_DATA`] bulk transfer plus room for its
/// type-specific header (at most 10 bytes for bulk, 64 bytes of headroom).
pub const MAX_PACKET: u32 = MAX_TRANSFER_DATA + 64;

/// One end's view of a connection: the common capabilities once both hellos are known.
#[derive(Clone, Copy, Debug, Default)]
pub struct Codec {
    /// `None` until the peer's `hello` has been read.
    common: Option<Capabilities>,
}

impl Codec {
    /// The common capabilities, once the peer's `hello` is known.
    pub fn capabilities(&self) -> Option<Capabilities> {
        self.common
    }

    /// Negotiates common capabilities from the peer's `hello` capabilities.
    pub fn accept_peer(&mut self, capabilities: Capabilities) {
        self.common = Some(Capabilities::of(&CAPABILITIES).common(capabilities));
    }

    fn has(&self, capability: Capability) -> bool {
        self.common.is_some_and(|common| common.has(capability))
    }

    /// The header's size: 12 bytes, or 16 with 64-bit ids. A `hello` always has a 12-byte
    /// header, sent before either end knows the other's capabilities.
    fn header_size(&self) -> usize {
        if self.has(Capability::Ids64) { 16 } else { 12 }
    }

    /// Takes the first complete packet off the front of `buffer`: `None` until one is there.
    pub fn decode(&mut self, buffer: &mut Vec<u8>) -> Result<Option<GuestPacket>, ProtocolError> {
        let header_size = self.header_size();
        if buffer.len() < header_size {
            return Ok(None);
        }
        let kind = u32_at(buffer, 0);
        let length = u32_at(buffer, 4);
        if length > MAX_PACKET {
            return Err(ProtocolError::TooLong(length));
        }
        let total = header_size + length as usize;
        if buffer.len() < total {
            return Ok(None);
        }
        let id = if header_size == 16 { u64_at(buffer, 8) } else { u64::from(u32_at(buffer, 8)) };
        let result = if self.common.is_none() && kind != kind::HELLO {
            Err(ProtocolError::NoHello(kind))
        } else if self.common.is_some() && kind == kind::HELLO {
            Err(ProtocolError::DuplicateHello)
        } else {
            self.parse(kind, id, &buffer[header_size..total]).map(Some)
        };
        buffer.drain(..total);
        result
    }

    fn parse(&mut self, kind: u32, id: u64, body: &[u8]) -> Result<GuestPacket, ProtocolError> {
        let need = |n: usize| {
            if body.len() < n {
                Err(ProtocolError::Short { kind, length: body.len() })
            } else {
                Ok(())
            }
        };
        let packet = match kind {
            kind::HELLO => {
                need(64)?;
                let version = &body[..64];
                let end = version.iter().position(|&b| b == 0).unwrap_or(64);
                let capabilities =
                    Capabilities(if body.len() >= 68 { u32_at(body, 64) } else { 0 });
                self.accept_peer(capabilities);
                GuestPacket::Hello {
                    version: String::from_utf8_lossy(&version[..end]).into_owned(),
                    capabilities,
                }
            }
            kind::RESET => GuestPacket::Reset,
            kind::SET_CONFIGURATION => {
                need(1)?;
                GuestPacket::SetConfiguration { id, configuration: body[0] }
            }
            kind::GET_CONFIGURATION => GuestPacket::GetConfiguration { id },
            kind::SET_ALT_SETTING => {
                need(2)?;
                GuestPacket::SetAltSetting { id, interface: body[0], alt: body[1] }
            }
            kind::GET_ALT_SETTING => {
                need(1)?;
                GuestPacket::GetAltSetting { id, interface: body[0] }
            }
            kind::START_ISO_STREAM => {
                need(1)?;
                GuestPacket::StartIsoStream { id, endpoint: body[0] }
            }
            kind::STOP_ISO_STREAM => {
                need(1)?;
                GuestPacket::StopIsoStream { id, endpoint: body[0] }
            }
            kind::START_INTERRUPT_RECEIVING => {
                need(1)?;
                GuestPacket::StartInterruptReceiving { id, endpoint: body[0] }
            }
            kind::STOP_INTERRUPT_RECEIVING => {
                need(1)?;
                GuestPacket::StopInterruptReceiving { id, endpoint: body[0] }
            }
            kind::CANCEL_DATA_PACKET => GuestPacket::CancelDataPacket { id },
            kind::CONTROL_PACKET => {
                need(10)?;
                let setup = Setup {
                    request: body[1],
                    request_type: body[2],
                    value: u16_at(body, 4),
                    index: u16_at(body, 6),
                    length: u16_at(body, 8),
                };
                GuestPacket::Control { id, endpoint: body[0], setup, data: body[10..].to_vec() }
            }
            kind::BULK_PACKET => {
                let size = self.bulk_header_size();
                need(size)?;
                let mut length = u32::from(u16_at(body, 2));
                if size == 10 {
                    length |= u32::from(u16_at(body, 8)) << 16;
                }
                GuestPacket::Bulk { id, endpoint: body[0], length, data: body[size..].to_vec() }
            }
            kind::INTERRUPT_PACKET => {
                need(4)?;
                let length = u16_at(body, 2);
                GuestPacket::Interrupt { id, endpoint: body[0], length, data: body[4..].to_vec() }
            }
            _ => GuestPacket::Other { kind, id },
        };
        Ok(packet)
    }

    /// Endpoint, status, length, stream id, and the length's high half where both ends have
    /// 32-bit bulk lengths.
    fn bulk_header_size(&self) -> usize {
        if self.has(Capability::BulkLength32) { 10 } else { 8 }
    }

    /// The bytes of `packet`.
    pub fn encode(&self, packet: &HostPacket) -> Vec<u8> {
        let (kind, id, body) = match packet {
            HostPacket::Hello { version } => {
                let mut body = vec![0; 64];
                let bytes = version.as_bytes();
                let copy_len = bytes.len().min(63);
                body[..copy_len].copy_from_slice(&bytes[..copy_len]);
                body.extend(Capabilities::of(&CAPABILITIES).0.to_le_bytes());
                // A hello always has the short header, whatever was agreed before.
                return frame(kind::HELLO, 0, &body, 12);
            }
            HostPacket::DeviceConnect(device) => {
                let mut body =
                    vec![device.speed as u8, device.class, device.subclass, device.protocol];
                body.extend(device.vendor_id.to_le_bytes());
                body.extend(device.product_id.to_le_bytes());
                if self.has(Capability::ConnectDeviceVersion) {
                    body.extend(device.device_version.to_le_bytes());
                }
                (kind::DEVICE_CONNECT, 0, body)
            }
            HostPacket::DeviceDisconnect => (kind::DEVICE_DISCONNECT, 0, Vec::new()),
            HostPacket::InterfaceInfo(info) => {
                let mut body = vec![0; 4 + 4 * 32];
                let count = info.interfaces.len().min(32) as u32;
                body[..4].copy_from_slice(&count.to_le_bytes());
                for (i, fields) in info.interfaces.iter().enumerate().take(32) {
                    for (column, &value) in fields.iter().enumerate() {
                        body[4 + column * 32 + i] = value;
                    }
                }
                (kind::INTERFACE_INFO, 0, body)
            }
            HostPacket::EpInfo(info) => (kind::EP_INFO, 0, self.ep_info(info)),
            &HostPacket::ConfigurationStatus { id, status, configuration } => {
                (kind::CONFIGURATION_STATUS, id, vec![status as u8, configuration])
            }
            &HostPacket::AltSettingStatus { id, status, interface, alt } => {
                (kind::ALT_SETTING_STATUS, id, vec![status as u8, interface, alt])
            }
            &HostPacket::IsoStreamStatus { id, status, endpoint } => {
                (kind::ISO_STREAM_STATUS, id, vec![status as u8, endpoint])
            }
            &HostPacket::InterruptReceivingStatus { id, status, endpoint } => {
                (kind::INTERRUPT_RECEIVING_STATUS, id, vec![status as u8, endpoint])
            }
            HostPacket::Control { id, endpoint, setup, status, length, data } => {
                let mut body = vec![*endpoint, setup.request, setup.request_type, *status as u8];
                body.extend(setup.value.to_le_bytes());
                body.extend(setup.index.to_le_bytes());
                body.extend(length.to_le_bytes());
                body.extend(data);
                (kind::CONTROL_PACKET, *id, body)
            }
            HostPacket::Bulk { id, endpoint, status, length, data } => {
                // QEMU always negotiates BulkLength32, so the 16-bit clamp below is only a
                // framing-safety fallback if a peer omits that capability.
                let bulk32 = self.has(Capability::BulkLength32);
                let wire_length = if bulk32 { *length } else { (*length).min(u32::from(u16::MAX)) };
                let wire_data = if bulk32 {
                    data.as_slice()
                } else {
                    &data[..data.len().min(u16::MAX as usize)]
                };
                let mut body = vec![*endpoint, *status as u8];
                body.extend((wire_length as u16).to_le_bytes());
                body.extend(0u32.to_le_bytes()); // stream id
                if bulk32 {
                    body.extend(((wire_length >> 16) as u16).to_le_bytes());
                }
                body.extend(wire_data);
                (kind::BULK_PACKET, *id, body)
            }
            HostPacket::Interrupt { id, endpoint, status, length, data } => {
                let mut body = vec![*endpoint, *status as u8];
                body.extend(length.to_le_bytes());
                body.extend(data);
                (kind::INTERRUPT_PACKET, *id, body)
            }
        };
        frame(kind, id, &body, self.header_size())
    }

    /// Type, interval and interface per endpoint (out 0–15, then in 0–15), and the maximum
    /// packet sizes where both ends have that capability. Unused endpoints are of type 255.
    fn ep_info(&self, info: &EndpointInfo) -> Vec<u8> {
        let mut kinds = [255u8; 32];
        let mut intervals = [0u8; 32];
        let mut interfaces = [0u8; 32];
        let mut sizes = [0u16; 32];
        for endpoint in &info.endpoints {
            let i = usize::from(endpoint.address & 0x0f)
                + if endpoint.address & 0x80 != 0 { 16 } else { 0 };
            kinds[i] = endpoint.kind as u8;
            intervals[i] = endpoint.interval;
            interfaces[i] = endpoint.interface;
            sizes[i] = endpoint.max_packet_size;
        }
        let mut body = [kinds, intervals, interfaces].concat();
        if self.has(Capability::EpInfoMaxPacketSize) {
            body.extend(sizes.iter().flat_map(|size| size.to_le_bytes()));
        }
        body
    }
}

fn frame(kind: u32, id: u64, body: &[u8], header_size: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(header_size + body.len());
    bytes.extend(kind.to_le_bytes());
    bytes.extend((body.len() as u32).to_le_bytes());
    if header_size == 16 {
        bytes.extend(id.to_le_bytes());
    } else {
        bytes.extend((id as u32).to_le_bytes());
    }
    bytes.extend(body);
    bytes
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

impl fmt::Display for Setup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02x} {:02x} value {:04x} index {:04x} length {}",
            self.request_type, self.request, self.value, self.index, self.length
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// QEMU's hello: version string and its capability bits (as QEMU 11 announces them:
    /// device version, filter, max packet size, 64-bit ids, 32-bit bulk length, bulk
    /// receiving).
    fn qemu_hello() -> Vec<u8> {
        let mut body = vec![0; 64];
        body[..9].copy_from_slice(b"qemu 11.2");
        body.extend(0b1111_0110u32.to_le_bytes());
        frame(kind::HELLO, 0, &body, 12)
    }

    fn agreed() -> Codec {
        let mut codec = Codec::default();
        let mut buffer = qemu_hello();
        codec.decode(&mut buffer).unwrap().unwrap();
        codec
    }

    #[test]
    fn hello_agrees_on_the_common_capabilities() {
        let mut codec = Codec::default();
        let mut buffer = qemu_hello();
        let hello = codec.decode(&mut buffer).unwrap().unwrap();
        assert!(matches!(hello, GuestPacket::Hello { ref version, .. } if version == "qemu 11.2"));
        let common = codec.capabilities().unwrap();
        for cap in CAPABILITIES {
            assert!(common.has(cap), "{cap:?}");
        }
        assert!(buffer.is_empty());
    }

    #[test]
    fn our_hello_has_the_short_header_and_our_capabilities() {
        let bytes = agreed().encode(&HostPacket::Hello { version: "nactwin-atb 1" });
        assert_eq!(u32_at(&bytes, 0), kind::HELLO);
        assert_eq!(u32_at(&bytes, 4), 68);
        assert_eq!(&bytes[12..12 + 13], b"nactwin-atb 1");
        assert_eq!(u32_at(&bytes, 76), 0b0111_0010);
    }

    #[test]
    fn packets_wait_until_complete_and_reject_missing_or_duplicate_hello() {
        let mut codec = Codec::default();
        let mut buffer = qemu_hello();
        let rest = buffer.split_off(20);
        assert_eq!(codec.decode(&mut buffer), Ok(None));
        buffer.extend(rest);
        assert!(codec.decode(&mut buffer).unwrap().is_some());

        let mut second = frame(kind::HELLO, 0, &[0; 68], 16);
        assert_eq!(codec.decode(&mut second), Err(ProtocolError::DuplicateHello));

        let mut fresh = Codec::default();
        let mut reset = frame(kind::RESET, 0, &[], 12);
        assert_eq!(fresh.decode(&mut reset), Err(ProtocolError::NoHello(kind::RESET)));
    }

    #[test]
    fn decodes_control_bulk_interrupt_and_iso_transfers_with_64_bit_ids() {
        let mut codec = agreed();
        let control = [0, 6, 0x80, 0, 0x00, 0x01, 0, 0, 18, 0];
        let mut bulk = vec![0x02, 0, 3, 0, 0, 0, 0, 0, 0, 0];
        bulk.extend([1, 2, 3]);
        let mut buffer = frame(kind::CONTROL_PACKET, 7, &control, 16);
        buffer.extend(frame(kind::BULK_PACKET, 1 << 40, &bulk, 16));
        buffer.extend(frame(kind::INTERRUPT_PACKET, 99, &[0x03, 0, 2, 0, 0xaa, 0xbb], 16));
        buffer.extend(frame(kind::START_ISO_STREAM, 100, &[0x84, 1, 1], 16));

        let setup = Setup { request_type: 0x80, request: 6, value: 0x100, index: 0, length: 18 };
        assert_eq!(
            codec.decode(&mut buffer).unwrap(),
            Some(GuestPacket::Control { id: 7, endpoint: 0, setup, data: vec![] })
        );
        assert_eq!(
            codec.decode(&mut buffer).unwrap(),
            Some(GuestPacket::Bulk { id: 1 << 40, endpoint: 2, length: 3, data: vec![1, 2, 3] })
        );
        assert_eq!(
            codec.decode(&mut buffer).unwrap(),
            Some(GuestPacket::Interrupt {
                id: 99,
                endpoint: 0x03,
                length: 2,
                data: vec![0xaa, 0xbb]
            })
        );
        assert_eq!(
            codec.decode(&mut buffer).unwrap(),
            Some(GuestPacket::StartIsoStream { id: 100, endpoint: 0x84 })
        );
    }

    #[test]
    fn refuses_short_and_huge_packets() {
        let mut codec = agreed();
        let mut short = frame(kind::SET_ALT_SETTING, 1, &[1], 16);
        assert_eq!(
            codec.decode(&mut short),
            Err(ProtocolError::Short { kind: kind::SET_ALT_SETTING, length: 1 })
        );
        let mut huge = frame(kind::BULK_PACKET, 1, &[], 16);
        huge[4..8].copy_from_slice(&(MAX_PACKET + 1).to_le_bytes());
        assert_eq!(codec.decode(&mut huge), Err(ProtocolError::TooLong(MAX_PACKET + 1)));
    }

    #[test]
    fn unknown_packets_are_kept_by_type_and_id() {
        let mut codec = agreed();
        let mut buffer = frame(22, 5, &[0x01], 16);
        assert_eq!(
            codec.decode(&mut buffer).unwrap(),
            Some(GuestPacket::Other { kind: 22, id: 5 })
        );
    }

    #[test]
    fn encodes_endpoint_info_by_direction_and_number() {
        let info = EndpointInfo {
            endpoints: vec![Endpoint {
                address: 0x82,
                kind: EndpointType::Bulk,
                interval: 0,
                interface: 1,
                max_packet_size: 512,
            }],
        };
        let bytes = agreed().encode(&HostPacket::EpInfo(info));
        let body = &bytes[16..];
        assert_eq!(body.len(), 32 * 3 + 64);
        assert_eq!(body[18], EndpointType::Bulk as u8);
        assert_eq!(body[2], 255);
        assert_eq!(body[64 + 18], 1);
        assert_eq!(u16_at(body, 96 + 36), 512);
    }

    #[test]
    fn encodes_bulk_replies_with_their_length_and_data() {
        let reply = HostPacket::Bulk {
            id: 9,
            endpoint: 0x82,
            status: Status::Success,
            length: 3,
            data: vec![7, 8, 9],
        };
        let bytes = agreed().encode(&reply);
        assert_eq!(u32_at(&bytes, 0), kind::BULK_PACKET);
        assert_eq!(u32_at(&bytes, 4), 13);
        assert_eq!(u64_at(&bytes, 8), 9);
        assert_eq!(&bytes[16..], &[0x82, 0, 3, 0, 0, 0, 0, 0, 0, 0, 7, 8, 9]);
    }

    #[test]
    fn device_connect_carries_identity_and_version() {
        let device = DeviceConnect {
            speed: Speed::High,
            class: 2,
            subclass: 0,
            protocol: 0,
            vendor_id: 0x114f,
            product_id: 0x0201,
            device_version: 0x0100,
        };
        let bytes = agreed().encode(&HostPacket::DeviceConnect(device));
        assert_eq!(&bytes[16..], &[2, 2, 0, 0, 0x4f, 0x11, 0x01, 0x02, 0x00, 0x01]);
    }

    #[test]
    fn setup_to_wire_encodes_little_endian_fields() {
        let setup =
            Setup { request_type: 0x80, request: 0x06, value: 0x0200, index: 0x0409, length: 9 };
        assert_eq!(setup.to_wire(), [0x80, 0x06, 0x00, 0x02, 0x09, 0x04, 0x09, 0x00]);
        assert_eq!(Setup::from_wire(setup.to_wire()), setup);
    }

    #[test]
    fn decodes_full_one_mib_bulk_packet_and_clamps_bulk_without_bulk_length_32() {
        let mut codec = agreed();
        let payload = vec![0x5a; MAX_TRANSFER_DATA as usize];
        let mut body = vec![0x02, 0, 0, 0, 0, 0, 0, 0, 0x10, 0x00]; // 1 MiB (0x0010_0000)
        body.extend(&payload);
        let mut wire = frame(kind::BULK_PACKET, 42, &body, 16);
        let packet = codec.decode(&mut wire).unwrap().unwrap();
        assert_eq!(
            packet,
            GuestPacket::Bulk { id: 42, endpoint: 0x02, length: MAX_TRANSFER_DATA, data: payload }
        );

        let mut narrow = Codec::default();
        narrow.accept_peer(Capabilities::of(&[Capability::Ids64]));
        let reply = HostPacket::Bulk {
            id: 7,
            endpoint: 0x81,
            status: Status::Success,
            length: 70_000,
            data: vec![0xcc; 70_000],
        };
        let encoded = narrow.encode(&reply);
        // Without BulkLength32: 8-byte bulk header + u16::MAX bytes of data.
        assert_eq!(u32_at(&encoded, 4), 8 + u32::from(u16::MAX));
        assert_eq!(u16_at(&encoded, 18), u16::MAX);
    }
}
