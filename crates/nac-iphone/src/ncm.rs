//! CDC NCM (USB's Network Control Model): Ethernet over USB, with frames packed into transfer
//! blocks.
//!
//! The iPhone's and the unit's network functions are both the device's side of NCM, so the bridge
//! is the host of both: it takes each one's blocks apart and packs the frames for the other to
//! the other's rules. Blocks have the 16-bit format, which every device has to take.

use nac_link::usb_descriptor::{BulkPair, Configuration, EndpointDesc};
use nac_link::usbredir::{EndpointType, Setup};

use crate::host::{UsbDevice, UsbError};

const COMMUNICATIONS_CLASS: u8 = 0x02;
const NCM_SUBCLASS: u8 = 0x0d;
const DATA_CLASS: u8 = 0x0a;
const GET_NTB_PARAMETERS: u8 = 0x80;

const HEADER_SIGNATURE: &[u8; 4] = b"NCMH";
const HEADER_LENGTH: usize = 12;
/// The signature of a datagram table without checksums, which is what a device sends unless its
/// host asks for them.
const TABLE_SIGNATURE: &[u8; 4] = b"NCM0";
/// A table of one datagram: its header, the datagram's entry and the closing one.
const TABLE_LENGTH: usize = 16;
/// The largest block the 16-bit format can describe.
const MAX_BLOCK: u32 = 0xffff;
/// The Ethernet header, which the devices' alignment rules leave out of a datagram's payload.
const ETHERNET_HEADER: usize = 14;
/// USB's high-speed bulk packet: a transfer that is a multiple of it doesn't end by itself.
const BULK_PACKET: usize = 512;

/// A device's network function: its interfaces, endpoints and the blocks it takes and sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcmFunction {
    /// The number of its control interface.
    pub control: u8,
    data: u8,
    data_alternate: u8,
    pub bulk: BulkPair,
    /// Where its control interface sends notifications.
    pub status: Option<StatusEndpoint>,
}

/// An interrupt endpoint for notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusEndpoint {
    pub address: u8,
    /// The size of its packets.
    pub packet: u16,
}

impl NcmFunction {
    /// The network functions of `configuration`, in the order of their interfaces.
    pub fn all(configuration: &Configuration) -> Vec<Self> {
        let interfaces = || configuration.interfaces.values();
        let mut controls: Vec<_> = interfaces()
            .filter(|found| (found.class, found.subclass) == (COMMUNICATIONS_CLASS, NCM_SUBCLASS))
            .map(|found| found.number)
            .collect();
        controls.dedup();
        // A control interface's data interface follows it, before the next function's; only one of
        // its alternate settings has the endpoints.
        let ends = controls.iter().skip(1).copied().chain([u8::MAX]);
        let functions = controls.iter().zip(ends).filter_map(|(&control, end)| {
            interfaces()
                .filter(|found| found.class == DATA_CLASS && (control..end).contains(&found.number))
                .find_map(|found| {
                    Some(Self {
                        control,
                        data: found.number,
                        data_alternate: found.alternate,
                        bulk: found.bulk_pair()?,
                        status: status_endpoint(configuration, control),
                    })
                })
        });
        functions.collect()
    }

    /// Brings the device's network up; its configuration has to be set.
    pub fn start(&self, device: &UsbDevice) -> Result<BlockRules, UsbError> {
        let answer = device.control_in(Setup {
            request_type: 0xa1,
            request: GET_NTB_PARAMETERS,
            value: 0,
            index: self.control.into(),
            length: 28,
        })?;
        let rules = BlockRules::parse(&answer)
            .ok_or_else(|| UsbError::Descriptors("unusable NCM parameters".into()))?;
        device.set_interface(self.data, self.data_alternate)?;
        Ok(rules)
    }
}

fn status_endpoint(configuration: &Configuration, control: u8) -> Option<StatusEndpoint> {
    let endpoints = &configuration.interfaces.get(&(control, 0))?.endpoints;
    let is_status =
        |found: &&EndpointDesc| found.kind == EndpointType::Interrupt && found.address & 0x80 != 0;
    let found = endpoints.iter().find(is_status)?;
    Some(StatusEndpoint {
        address: found.address,
        packet: found.effective_max_packet_size().max(1),
    })
}

/// How a device wants the blocks it is sent, and how large its own are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockRules {
    /// The size to ask for when reading a block.
    pub max_in: u32,
    max_out: usize,
    /// A frame starts where its offset modulo this ...
    divisor: usize,
    /// ... is this.
    remainder: usize,
}

impl BlockRules {
    /// From the device's answer to `GET_NTB_PARAMETERS`.
    pub(crate) fn parse(answer: &[u8]) -> Option<Self> {
        let long = |at: usize| Some(u32::from_le_bytes(answer.get(at..at + 4)?.try_into().ok()?));
        let short = |at: usize| {
            Some(usize::from(u16::from_le_bytes(answer.get(at..at + 2)?.try_into().ok()?)))
        };
        let divisor = short(20)?.max(1);
        let rules = Self {
            // Whole packets: a device sends no fraction of one.
            max_in: long(4)?.min(MAX_BLOCK).next_multiple_of(BULK_PACKET as u32),
            max_out: long(16)?.min(MAX_BLOCK) as usize,
            divisor,
            remainder: (short(22)? + divisor * ETHERNET_HEADER - ETHERNET_HEADER) % divisor,
        };
        (rules.max_in > 0).then_some(rules)
    }

    /// Packs `frame` into a block of its own, the `sequence`th. `None` if the device doesn't
    /// take one that large.
    pub fn pack(&self, frame: &[u8], sequence: u16) -> Option<Vec<u8>> {
        let tables_end = HEADER_LENGTH + TABLE_LENGTH;
        let gap = (self.divisor + self.remainder - tables_end % self.divisor) % self.divisor;
        let start = tables_end + gap;
        let mut length = start + frame.len();
        // One more byte ends the transfer without an empty packet.
        if length.is_multiple_of(BULK_PACKET) {
            length += 1;
        }
        if length > self.max_out {
            return None;
        }
        let mut block = Vec::with_capacity(length);
        let short = |value: usize| (value as u16).to_le_bytes();
        block.extend_from_slice(HEADER_SIGNATURE);
        block.extend_from_slice(&short(HEADER_LENGTH));
        block.extend_from_slice(&sequence.to_le_bytes());
        block.extend_from_slice(&short(length));
        block.extend_from_slice(&short(HEADER_LENGTH)); // where the table is
        block.extend_from_slice(TABLE_SIGNATURE);
        block.extend_from_slice(&short(TABLE_LENGTH));
        block.extend_from_slice(&short(0)); // no further table
        block.extend_from_slice(&short(start));
        block.extend_from_slice(&short(frame.len()));
        block.resize(start, 0); // the closing entry, and the gap
        block.extend_from_slice(frame);
        block.resize(length, 0);
        Some(block)
    }
}

/// The block isn't one of the 16-bit format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("malformed NCM block")]
pub struct BlockError;

/// The Ethernet frames in `block`.
pub fn unpack(block: &[u8]) -> Result<Vec<&[u8]>, BlockError> {
    let short = |at: usize| {
        let bytes = block.get(at..at + 2).ok_or(BlockError)?;
        Ok::<_, BlockError>(usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))
    };
    if !block.starts_with(HEADER_SIGNATURE) {
        return Err(BlockError);
    }
    let mut frames = Vec::new();
    let mut table = short(10)?;
    while table != 0 {
        if block.get(table..table + 4) != Some(TABLE_SIGNATURE) {
            return Err(BlockError);
        }
        for entry in (table + 8..table + short(table + 4)?).step_by(4) {
            let (start, length) = (short(entry)?, short(entry + 2)?);
            if start == 0 || length == 0 {
                break;
            }
            frames.push(block.get(start..start + length).ok_or(BlockError)?);
        }
        let next = short(table + 6)?;
        // Tables lie one after the other, so a chain ends.
        if next != 0 && next <= table {
            return Err(BlockError);
        }
        table = next;
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use nac_link::usb_descriptor::parse_configuration;

    use super::*;
    use crate::sim;

    #[test]
    fn each_control_interface_has_the_data_interface_after_it() {
        let network = |first, endpoint_in, endpoint_out| {
            sim::network::interfaces(first, 0x86, endpoint_in, endpoint_out).concat()
        };
        // The second has no data interface.
        let lone = sim::interface(5, 0, 0, [COMMUNICATIONS_CLASS, NCM_SUBCLASS, 0]);
        let descriptors = [network(3, 0x88, 6), lone, network(6, 0x89, 7)];
        let configuration = sim::configuration(6, 5, &descriptors);
        let functions = NcmFunction::all(&parse_configuration(&configuration).unwrap());
        let found: Vec<_> = functions.iter().map(|it| (it.control, it.data, it.bulk)).collect();
        let bulk = |endpoint_in, endpoint_out| BulkPair { endpoint_in, endpoint_out };
        assert_eq!(found, [(3, 4, bulk(0x88, 6)), (6, 7, bulk(0x89, 7))]);
        let status = StatusEndpoint { address: 0x86, packet: sim::network::STATUS_PACKET };
        assert!(functions.iter().all(|function| function.status == Some(status)));
    }

    const RULES: BlockRules =
        BlockRules { max_in: 16384, max_out: 2048, divisor: 32, remainder: 18 };

    #[test]
    fn a_packed_frame_is_unpacked_again_and_lies_where_the_device_wants_it() {
        for length in [1, 60, 466, 1514] {
            let frame: Vec<_> = (0..length).map(|at| at as u8 | 1).collect();
            let block = RULES.pack(&frame, 7).unwrap();
            assert_eq!(unpack(&block).unwrap(), [&frame[..]]);
            let start = usize::from(u16::from_le_bytes([block[20], block[21]]));
            assert_eq!(start % 32, 18);
            assert_eq!(usize::from(u16::from_le_bytes([block[8], block[9]])), block.len());
            assert_ne!(block.len() % BULK_PACKET, 0, "a frame of {length} bytes");
        }
        assert_eq!(RULES.pack(&[0; 2048], 0), None);
    }

    #[test]
    fn a_block_may_have_many_frames_in_several_tables() {
        let mut block = b"NCMH\x0c\0\0\0\0\0\x0c\0".to_vec();
        block.extend(b"NCM0\x14\0\x20\0\x34\0\x02\0\x36\0\x01\0\0\0\0\0");
        block.extend(b"NCM0\x10\0\0\0\x37\0\x03\0\0\0\0\0\0\0\0\0");
        block.extend(b"abcdef");
        assert_eq!(unpack(&block).unwrap(), [&b"ab"[..], b"c", b"def"]);
    }

    #[test]
    fn a_malformed_block_is_refused() {
        let good = RULES.pack(b"frame", 0).unwrap();
        assert_eq!(unpack(&good[..good.len() - 5]), Err(BlockError));
        assert_eq!(unpack(b"NCMH"), Err(BlockError));
        assert_eq!(unpack(b"ncmh\x10\0\0\0\0\0\0\0"), Err(BlockError));
        // A table that points back at itself.
        let mut looping = good;
        looping[18..20].copy_from_slice(&12u16.to_le_bytes());
        assert_eq!(unpack(&looping), Err(BlockError));
    }

    #[test]
    fn the_devices_rules_are_read_from_its_answer() {
        let mut answer = vec![28, 0, 1, 0];
        answer.extend(16384u32.to_le_bytes());
        answer.extend([4, 0, 0, 0, 4, 0, 0, 0]);
        answer.extend(2048u32.to_le_bytes());
        answer.extend([32, 0, 0, 0, 4, 0, 0, 0]);
        assert_eq!(BlockRules::parse(&answer), Some(RULES));
        assert_eq!(BlockRules::parse(&answer[..20]), None);
    }
}
