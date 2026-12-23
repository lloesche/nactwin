//! A network function with one neighbour on it, who answers ARP requests for any address and
//! pings.

use std::collections::VecDeque;

use nac_link::usbredir::Setup;

use crate::ncm::{BlockRules, unpack};

/// The neighbour's Ethernet address.
const ADDRESS: [u8; 6] = [2, 0, 0, 0, 0, 2];
const GET_NTB_PARAMETERS: u8 = 0x80;
const ARP: [u8; 2] = [0x08, 0x06];
const IPV4: [u8; 2] = [0x08, 0x00];
const ICMP: u8 = 1;
const ECHO_REQUEST: u8 = 8;

/// The control interface and both alternate settings of the data interface, from `first` on.
pub(super) fn interfaces(first: u8, endpoint_in: u8, endpoint_out: u8) -> Vec<Vec<u8>> {
    vec![
        super::interface(first, 0, 0, [2, 0x0d, 0]),
        super::interface(first + 1, 0, 0, [0x0a, 0, 1]),
        super::interface(first + 1, 1, 2, [0x0a, 0, 1]),
        super::bulk(endpoint_in),
        super::bulk(endpoint_out),
    ]
}

/// The answer to the network function's control requests.
pub(super) fn control(setup: Setup) -> Option<Vec<u8>> {
    (setup.request == GET_NTB_PARAMETERS).then(parameters)
}

fn parameters() -> Vec<u8> {
    let mut answer = vec![28, 0, 1, 0];
    answer.extend(16384u32.to_le_bytes());
    answer.extend([4, 0, 0, 0, 4, 0, 0, 0]);
    answer.extend(16384u32.to_le_bytes());
    answer.extend([4, 0, 0, 0, 4, 0, 0, 0]);
    answer
}

/// Packs a frame as the simulated devices send it.
pub(super) fn pack(frame: &[u8]) -> Vec<u8> {
    let rules = BlockRules::parse(&parameters()).expect("good parameters");
    rules.pack(frame, 0).expect("a frame of usual size")
}

/// Answers the frames in `block` the neighbour has an answer for.
pub(super) fn answer(block: &[u8], replies: &mut VecDeque<Vec<u8>>) {
    let frames = unpack(block).expect("the bridge sends good blocks");
    replies.extend(frames.into_iter().filter_map(reply).map(|frame| pack(&frame)));
}

fn reply(frame: &[u8]) -> Option<Vec<u8>> {
    let mut reply = frame.to_vec();
    let sender: [u8; 6] = frame.get(6..12)?.try_into().ok()?;
    reply[..6].copy_from_slice(&sender);
    reply[6..12].copy_from_slice(&ADDRESS);
    let kind: [u8; 2] = frame.get(12..14)?.try_into().ok()?;
    if kind == ARP && frame.len() >= 42 && frame[20..22] == [0, 1] {
        reply[21] = 2;
        // The sender's addresses become the target's, and the other way round.
        reply[32..42].copy_from_slice(&frame[22..32]);
        reply[22..28].copy_from_slice(&ADDRESS);
        reply[28..32].copy_from_slice(&frame[38..42]);
        // A request for one's own address asks whether another one has it.
        return (frame[28..32] != frame[38..42]).then_some(reply);
    }
    let ip = frame.get(14..)?;
    let icmp = 14 + usize::from(ip.first()? & 0x0f) * 4;
    let sum = frame.get(icmp + 2..icmp + 4)?;
    if kind == IPV4 && ip[9] == ICMP && frame[icmp] == ECHO_REQUEST {
        reply[26..30].copy_from_slice(&frame[30..34]);
        reply[30..34].copy_from_slice(&frame[26..30]);
        reply[icmp] = 0;
        // The checksum's sum lost the type, 8 in its upper byte.
        let sum = u32::from(u16::from_be_bytes([sum[0], sum[1]])) + 0x0800;
        let sum = (sum & 0xffff) + (sum >> 16);
        reply[icmp + 2..icmp + 4].copy_from_slice(&(sum as u16).to_be_bytes());
        return Some(reply);
    }
    None
}
