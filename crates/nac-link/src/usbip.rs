//! The USB/IP v1.1.1 wire protocol (client end).
//!
//! Connects to a USB/IP server such as `usbipd-win` on loopback port 3240 ([`DEFAULT_ADDR`]),
//! imports a physical USB device by bus id (`OP_REQ_IMPORT` / `OP_REP_IMPORT`), and exchanges
//! asynchronous URB commands (`USBIP_CMD_SUBMIT`, `USBIP_CMD_UNLINK`) and replies
//! (`USBIP_RET_SUBMIT`, `USBIP_RET_UNLINK`).
//!
//! All multi-byte header fields are big-endian (network byte order); the 8-byte USB setup packet
//! inside `USBIP_CMD_SUBMIT` carries raw USB wire bytes (little-endian `wValue`, `wIndex`,
//! `wLength`). Because USB/IP servers zero `direction` in `USBIP_RET_SUBMIT`, this client encodes
//! transfer direction in bit 0 of the `seqnum` it chooses ([`seqnum_is_in`]: odd = IN, even = OUT).
//!
//! This module is the client's codec; [`import`] and [`read_reply`] use it on a connection. The
//! other end is in [`server`].

mod client;
pub mod server;

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use crate::usbredir::{MAX_TRANSFER_DATA, Speed, Status};

pub use client::{ClientError, import, read_reply};

/// Default loopback endpoint of `usbipd-win`.
pub const DEFAULT_ADDR: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 3240));

/// USB/IP protocol version 1.1.1.
pub const USBIP_VERSION: u16 = 0x0111;

/// The status of an import that is refused because there is no such device.
pub const NO_DEVICE: u32 = 4;
/// The status of one that is refused because the device can't be used.
pub const DEVICE_ERROR: u32 = 3;

/// Wire opcodes (Linux `Documentation/usb/usbip_protocol.rst`).
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;
pub const USBIP_CMD_SUBMIT: u32 = 0x0000_0001;
pub const USBIP_CMD_UNLINK: u32 = 0x0000_0002;
pub const USBIP_RET_SUBMIT: u32 = 0x0000_0003;
pub const USBIP_RET_UNLINK: u32 = 0x0000_0004;

/// Size of an `OP_REP_IMPORT` header before the 312-byte device descriptor struct.
pub const OP_REP_HEADER_LEN: usize = 8;
/// Size of `struct usbip_usb_device` following a successful `OP_REP_IMPORT` header.
pub const USBIP_DEVICE_LEN: usize = 312;
/// Fixed size of every URB command / reply header.
pub const URB_HEADER_LEN: usize = 48;

/// USB/IP transfer direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Direction {
    Out = 0,
    In = 1,
}

/// Whether a client-chosen `seqnum` belongs to a device-to-host (`IN`) submission.
///
/// The client allocates odd `seqnum`s for `IN` submissions and even `seqnum`s for `OUT`
/// submissions so the reply reader can determine payload framing straight from the reply header.
pub fn seqnum_is_in(seqnum: u32) -> bool {
    seqnum & 1 == 1
}

/// Maps a Linux kernel / USB/IP `enum usb_device_speed` wire value directly to `usb-redir`'s
/// [`Speed`].
fn decode_speed(raw: u32) -> Speed {
    match raw {
        1 => Speed::Low,
        2 => Speed::Full,
        3 | 4 => Speed::High,
        5 | 6 => Speed::Super,
        _ => Speed::Unknown,
    }
}

/// [`decode_speed`]'s counterpart.
fn encode_speed(speed: Speed) -> u32 {
    match speed {
        Speed::Unknown => 0,
        Speed::Low => 1,
        Speed::Full => 2,
        Speed::High => 3,
        Speed::Super => 5,
    }
}

/// Metadata returned by `OP_REP_IMPORT` when a device is imported.
#[derive(Clone, PartialEq, Eq)]
pub struct ImportedDevice {
    /// What a server gives its device under, which may be a secret.
    pub bus_id: String,
    pub busnum: u32,
    pub devnum: u32,
    pub speed: Speed,
    pub vendor_id: u16,
    pub product_id: u16,
    pub device_version: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub configuration: u8,
    pub num_configurations: u8,
}

impl fmt::Debug for ImportedDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportedDevice")
            .field("vendor_id", &self.vendor_id)
            .field("product_id", &self.product_id)
            .field("configuration", &self.configuration)
            .field("num_configurations", &self.num_configurations)
            .finish_non_exhaustive()
    }
}

impl ImportedDevice {
    /// Device identifier carried in every `USBIP_CMD_SUBMIT` / `USBIP_CMD_UNLINK`.
    pub fn devid(&self) -> u32 {
        (self.busnum << 16) | (self.devnum & 0xffff)
    }
}

/// A `USBIP_CMD_SUBMIT` request (non-isochronous: Control, Bulk or Interrupt).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdSubmit {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: Direction,
    /// Endpoint number (`0..=15`, without direction bit).
    pub endpoint: u8,
    pub transfer_flags: u32,
    pub transfer_buffer_length: u32,
    pub interval: i32,
    /// Raw 8-byte USB setup packet for endpoint 0 control transfers; zeroes otherwise.
    pub setup: [u8; 8],
    /// Payload bytes for `Direction::Out`; empty for `Direction::In`.
    pub data: Vec<u8>,
}

/// A `USBIP_CMD_UNLINK` request cancelling an in-flight `USBIP_CMD_SUBMIT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CmdUnlink {
    pub seqnum: u32,
    pub devid: u32,
    pub unlink_seqnum: u32,
}

/// A decoded USB/IP URB reply (`USBIP_RET_SUBMIT` or `USBIP_RET_UNLINK`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbIpReply {
    /// Completion of a submitted URB; `data` holds the `IN` payload (empty for `OUT`).
    Submit { seqnum: u32, status: i32, actual_length: u32, data: Vec<u8> },
    /// Completion of a `USBIP_CMD_UNLINK` request.
    Unlink { seqnum: u32, status: i32 },
}

/// Protocol errors while talking to a USB/IP server.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UsbIpError {
    #[error("bus id {0:?} is empty or exceeds 31 ASCII bytes")]
    InvalidBusId(String),
    #[error("unexpected USB/IP version {0:#06x}")]
    BadVersion(u16),
    #[error("unexpected USB/IP reply opcode {0:#06x}")]
    BadOpcode(u16),
    #[error("USB/IP server refused import (status {0})")]
    ImportRefused(u32),
    #[error("truncated USB/IP packet ({got} bytes, expected {expected})")]
    Short { got: usize, expected: usize },
    #[error("unknown USB/IP URB reply command {0:#010x}")]
    UnknownCommand(u32),
    #[error("USB/IP transfer length {0} exceeds limit ({MAX_TRANSFER_DATA})")]
    TooLong(u32),
    #[error(
        "USB/IP OUT payload ({data_len} B) does not match transfer_buffer_length ({declared} B)"
    )]
    LengthMismatch { declared: u32, data_len: usize },
}

/// Encodes an `OP_REQ_IMPORT` packet (40 bytes) for `bus_id`.
pub fn encode_op_req_import(bus_id: &str) -> Result<[u8; 40], UsbIpError> {
    let bytes = bus_id.as_bytes();
    if bytes.is_empty() || bytes.len() >= 32 || bytes.contains(&0) {
        return Err(UsbIpError::InvalidBusId(bus_id.to_owned()));
    }
    let mut packet = [0u8; 40];
    packet[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
    packet[2..4].copy_from_slice(&OP_REQ_IMPORT.to_be_bytes());
    packet[8..8 + bytes.len()].copy_from_slice(bytes);
    Ok(packet)
}

/// Validates the 8-byte `OP_REP_IMPORT` header. Returns `Ok(())` when the server accepted the
/// import and 312 bytes of device info follow.
pub fn check_op_rep_import_header(header: &[u8; OP_REP_HEADER_LEN]) -> Result<(), UsbIpError> {
    let version = u16_be(header, 0);
    if version != USBIP_VERSION {
        return Err(UsbIpError::BadVersion(version));
    }
    let code = u16_be(header, 2);
    if code != OP_REP_IMPORT {
        return Err(UsbIpError::BadOpcode(code));
    }
    let status = u32_be(header, 4);
    if status != 0 {
        return Err(UsbIpError::ImportRefused(status));
    }
    Ok(())
}

/// Decodes the 312-byte `usbip_usb_device` body that follows a successful `OP_REP_IMPORT` header.
pub fn decode_imported_device(body: &[u8]) -> Result<ImportedDevice, UsbIpError> {
    if body.len() < USBIP_DEVICE_LEN {
        return Err(UsbIpError::Short { got: body.len(), expected: USBIP_DEVICE_LEN });
    }
    Ok(ImportedDevice {
        bus_id: c_string(&body[256..288]),
        busnum: u32_be(body, 288),
        devnum: u32_be(body, 292),
        speed: decode_speed(u32_be(body, 296)),
        vendor_id: u16_be(body, 300),
        product_id: u16_be(body, 302),
        device_version: u16_be(body, 304),
        class: body[306],
        subclass: body[307],
        protocol: body[308],
        configuration: body[309],
        num_configurations: body[310],
    })
}

/// Encodes a `USBIP_CMD_SUBMIT` header (48 bytes) plus OUT data (when `direction == Out`).
pub fn encode_cmd_submit(cmd: &CmdSubmit) -> Result<Vec<u8>, UsbIpError> {
    if cmd.transfer_buffer_length > MAX_TRANSFER_DATA {
        return Err(UsbIpError::TooLong(cmd.transfer_buffer_length));
    }
    let out_len = if cmd.direction == Direction::Out {
        if cmd.data.len() != cmd.transfer_buffer_length as usize {
            return Err(UsbIpError::LengthMismatch {
                declared: cmd.transfer_buffer_length,
                data_len: cmd.data.len(),
            });
        }
        cmd.data.len()
    } else {
        0
    };
    let mut bytes = Vec::with_capacity(URB_HEADER_LEN + out_len);
    bytes.extend_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
    bytes.extend_from_slice(&cmd.seqnum.to_be_bytes());
    bytes.extend_from_slice(&cmd.devid.to_be_bytes());
    bytes.extend_from_slice(&(cmd.direction as u32).to_be_bytes());
    bytes.extend_from_slice(&u32::from(cmd.endpoint & 0x0f).to_be_bytes());
    bytes.extend_from_slice(&cmd.transfer_flags.to_be_bytes());
    bytes.extend_from_slice(&cmd.transfer_buffer_length.to_be_bytes());
    bytes.extend_from_slice(&0i32.to_be_bytes()); // start_frame
    // The USB/IP specification mandates 0xffffffff (-1) for non-isochronous transfers.
    bytes.extend_from_slice(&(-1i32).to_be_bytes()); // number_of_packets
    bytes.extend_from_slice(&cmd.interval.to_be_bytes());
    bytes.extend_from_slice(&cmd.setup);
    if cmd.direction == Direction::Out {
        bytes.extend_from_slice(&cmd.data);
    }
    Ok(bytes)
}

/// Encodes a 48-byte `USBIP_CMD_UNLINK` packet.
pub fn encode_cmd_unlink(cmd: &CmdUnlink) -> [u8; URB_HEADER_LEN] {
    let mut bytes = [0u8; URB_HEADER_LEN];
    bytes[0..4].copy_from_slice(&USBIP_CMD_UNLINK.to_be_bytes());
    bytes[4..8].copy_from_slice(&cmd.seqnum.to_be_bytes());
    bytes[8..12].copy_from_slice(&cmd.devid.to_be_bytes());
    bytes[20..24].copy_from_slice(&cmd.unlink_seqnum.to_be_bytes());
    bytes
}

/// Decodes a 48-byte URB reply header into a [`UsbIpReply`] (with empty `data`) and the number of
/// trailing isochronous descriptor bytes to drain if the server included any.
pub fn decode_reply_header(
    header: &[u8; URB_HEADER_LEN],
) -> Result<(UsbIpReply, usize), UsbIpError> {
    let command = u32_be(header, 0);
    let seqnum = u32_be(header, 4);
    let status = i32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    match command {
        USBIP_RET_SUBMIT => {
            let actual_length = u32_be(header, 24);
            if actual_length > MAX_TRANSFER_DATA {
                return Err(UsbIpError::TooLong(actual_length));
            }
            let number_of_packets =
                i32::from_be_bytes([header[32], header[33], header[34], header[35]]);
            let iso_bytes = if number_of_packets > 0 {
                let bytes = (number_of_packets as u64).saturating_mul(16);
                if bytes > u64::from(MAX_TRANSFER_DATA) {
                    return Err(UsbIpError::TooLong(bytes.min(u64::from(u32::MAX)) as u32));
                }
                bytes as usize
            } else {
                0
            };
            Ok((UsbIpReply::Submit { seqnum, status, actual_length, data: Vec::new() }, iso_bytes))
        }
        USBIP_RET_UNLINK => Ok((UsbIpReply::Unlink { seqnum, status }, 0)),
        other => Err(UsbIpError::UnknownCommand(other)),
    }
}

/// Maps a Linux kernel `-errno` URB status returned by USB/IP to a `usb-redir` [`Status`].
pub fn errno_to_status(status: i32) -> Status {
    match status {
        0 => Status::Success,
        -2 | -104 => Status::Cancelled, // -ENOENT, -ECONNRESET
        -22 => Status::Invalid,         // -EINVAL
        -32 => Status::Stall,           // -EPIPE
        -75 => Status::Babble,          // -EOVERFLOW
        -110 => Status::Timeout,        // -ETIMEDOUT
        _ => Status::IoError,
    }
}

fn c_string(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn u16_be(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn u32_be(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_validates_import_handshake() {
        let req = encode_op_req_import("2-4").unwrap();
        assert_eq!(&req[0..4], &[0x01, 0x11, 0x80, 0x03]);
        assert_eq!(&req[8..12], b"2-4\0");

        assert!(matches!(encode_op_req_import(""), Err(UsbIpError::InvalidBusId(_))));
        assert!(matches!(encode_op_req_import(&"a".repeat(32)), Err(UsbIpError::InvalidBusId(_))));
        assert!(matches!(encode_op_req_import("1-2\0"), Err(UsbIpError::InvalidBusId(_))));

        let ok_hdr = [0x01, 0x11, 0x00, 0x03, 0, 0, 0, 0];
        check_op_rep_import_header(&ok_hdr).unwrap();
        let refused = [0x01, 0x11, 0x00, 0x03, 0, 0, 0, 1];
        assert_eq!(check_op_rep_import_header(&refused), Err(UsbIpError::ImportRefused(1)));
        let bad_ver = [0x01, 0x00, 0x00, 0x03, 0, 0, 0, 0];
        assert_eq!(check_op_rep_import_header(&bad_ver), Err(UsbIpError::BadVersion(0x0100)));
    }

    #[test]
    fn decodes_imported_device_descriptor() {
        let mut body = vec![0u8; USBIP_DEVICE_LEN];
        body[256..260].copy_from_slice(b"2-4\0");
        body[288..292].copy_from_slice(&2u32.to_be_bytes());
        body[292..296].copy_from_slice(&7u32.to_be_bytes());
        body[296..300].copy_from_slice(&3u32.to_be_bytes()); // High speed
        body[300..302].copy_from_slice(&0x1209u16.to_be_bytes());
        body[302..304].copy_from_slice(&0x0001u16.to_be_bytes());
        body[304..306].copy_from_slice(&0x0100u16.to_be_bytes());
        body[309] = 1;
        body[310] = 4;

        let dev = decode_imported_device(&body).unwrap();
        assert_eq!(dev.bus_id, "2-4");
        assert_eq!(dev.devid(), (2 << 16) | 7);
        assert_eq!(dev.speed, Speed::High);
        assert_eq!((dev.vendor_id, dev.product_id), (0x1209, 0x0001));
        assert_eq!((dev.configuration, dev.num_configurations), (1, 4));

        assert!(matches!(decode_imported_device(&body[..100]), Err(UsbIpError::Short { .. })));
    }

    #[test]
    fn encodes_cmd_submit_and_decodes_replies() {
        assert!(seqnum_is_in(1));
        assert!(!seqnum_is_in(2));

        let cmd = CmdSubmit {
            seqnum: 42,
            devid: 0x0002_0007,
            direction: Direction::Out,
            endpoint: 0x02,
            transfer_flags: 0,
            transfer_buffer_length: 3,
            interval: 0,
            setup: [0; 8],
            data: vec![1, 2, 3],
        };
        let encoded = encode_cmd_submit(&cmd).unwrap();
        assert_eq!(encoded.len(), URB_HEADER_LEN + 3);
        assert_eq!(u32_be(&encoded, 0), USBIP_CMD_SUBMIT);
        assert_eq!(u32_be(&encoded, 4), 42);
        assert_eq!(i32::from_be_bytes(encoded[32..36].try_into().unwrap()), -1);
        assert_eq!(&encoded[48..], &[1, 2, 3]);

        let huge = CmdSubmit { transfer_buffer_length: MAX_TRANSFER_DATA + 1, ..cmd.clone() };
        assert_eq!(encode_cmd_submit(&huge), Err(UsbIpError::TooLong(MAX_TRANSFER_DATA + 1)));

        let mismatch = CmdSubmit { transfer_buffer_length: 8, ..cmd };
        assert_eq!(
            encode_cmd_submit(&mismatch),
            Err(UsbIpError::LengthMismatch { declared: 8, data_len: 3 })
        );

        let unlink = encode_cmd_unlink(&CmdUnlink { seqnum: 44, devid: 1, unlink_seqnum: 42 });
        assert_eq!(u32_be(&unlink, 0), USBIP_CMD_UNLINK);
        assert_eq!(u32_be(&unlink, 20), 42);

        let mut ret = [0u8; URB_HEADER_LEN];
        ret[0..4].copy_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
        ret[4..8].copy_from_slice(&42u32.to_be_bytes());
        ret[20..24].copy_from_slice(&(-32i32).to_be_bytes());
        ret[24..28].copy_from_slice(&12u32.to_be_bytes());
        assert_eq!(
            decode_reply_header(&ret).unwrap(),
            (
                UsbIpReply::Submit { seqnum: 42, status: -32, actual_length: 12, data: Vec::new() },
                0
            )
        );
        assert_eq!(errno_to_status(-32), Status::Stall);
        assert_eq!(errno_to_status(-110), Status::Timeout);
        assert_eq!(errno_to_status(-75), Status::Babble);
        assert_eq!(errno_to_status(-104), Status::Cancelled);
        assert_eq!(errno_to_status(0), Status::Success);
    }

    #[test]
    fn rejects_unknown_or_oversized_reply_headers() {
        let mut bad = [0u8; URB_HEADER_LEN];
        bad[0..4].copy_from_slice(&99u32.to_be_bytes());
        assert_eq!(decode_reply_header(&bad), Err(UsbIpError::UnknownCommand(99)));

        bad[0..4].copy_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
        bad[24..28].copy_from_slice(&(MAX_TRANSFER_DATA + 1).to_be_bytes());
        assert_eq!(decode_reply_header(&bad), Err(UsbIpError::TooLong(MAX_TRANSFER_DATA + 1)));
    }
}
