//! Network functions, the frames on them, and the iPhone's neighbour, who answers ARP requests for
//! any address and pings, and connects to the head unit's CarPlay service.

use std::collections::VecDeque;
use std::net::Ipv6Addr;
use std::time::{Duration, Instant};

use nac_link::usbredir::Setup;

use crate::carplay::wire::{Segment, announced_port};
use crate::ncm::{BlockRules, unpack};

const EVERYONE: [u8; 6] = [0xff; 6];
const GET_NTB_PARAMETERS: u8 = 0x80;
const ARP: [u8; 2] = [0x08, 0x06];
const IPV4: [u8; 2] = [0x08, 0x00];
const ICMP: u8 = 1;
const ECHO_REQUEST: u8 = 8;
const TCP: u8 = 6;
const UDP: u8 = 17;
const PHONE_PORT: u16 = 50000;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_ACK: u8 = 0x10;

/// The packets of a function's notifications.
pub(crate) const STATUS_PACKET: u16 = 16;

/// What the simulated head unit announces.
pub(crate) const UNIT_ADDRESS: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x10);
pub(crate) const PORT: u16 = 5000;
const PHONE_ADDRESS: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);

/// How often the iPhone asks for the unit's CarPlay service.
const QUESTION_PAUSE: Duration = Duration::from_secs(1);
/// Where names begin in an mDNS message with nothing before them.
const DNS_HEADER: usize = 12;

/// The control interface with its endpoint for notifications, and both alternate settings of the
/// data interface, from `first` on.
pub(crate) fn interfaces(first: u8, status: u8, endpoint_in: u8, endpoint_out: u8) -> Vec<Vec<u8>> {
    vec![
        super::interface(first, 0, 1, [2, 0x0d, 0]),
        super::interrupt(status, STATUS_PACKET),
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

/// A function's notification that it is connected.
pub(super) fn connected() -> Vec<u8> {
    vec![0xa1, 0, 1, 0, 0, 0, 0, 0]
}

/// A frame with an IPv6 packet, between nobody in particular.
pub(crate) fn ipv6(source: Ipv6Addr, target: Ipv6Addr, protocol: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = [&[2; 12][..], &[0x86, 0xdd, 0x60, 0, 0, 0]].concat();
    frame.extend((payload.len() as u16).to_be_bytes());
    frame.extend([protocol, 255]);
    frame.extend(source.octets());
    frame.extend(target.octets());
    frame.extend(payload);
    frame
}

/// An address and a port there.
type Place = (Ipv6Addr, u16);

/// A frame of a TCP connection.
pub(crate) fn tcp(from: Place, to: Place, flags: u8, data: &[u8]) -> Vec<u8> {
    let mut segment = [from.1.to_be_bytes(), to.1.to_be_bytes()].concat();
    segment.extend([0; 8]);
    segment.extend([0x50, flags, 0xff, 0xff, 0, 0, 0, 0]);
    segment.extend(data);
    ipv6(from.0, to.0, TCP, &segment)
}

/// The head unit's announcement of its CarPlay service by mDNS, which lives for `seconds`.
pub(crate) fn announcement(seconds: u32) -> Vec<u8> {
    const SRV: u16 = 33;
    const TXT: u16 = 16;
    // An answer with two records.
    let mut message = vec![0, 0, 0x84, 0, 0, 0, 0, 2, 0, 0, 0, 0];
    let service = ["CarPlay", "_airplay", "_tcp", "local", ""].map(label).concat();
    // The second one's name points to the first one's.
    let name_again = vec![0xc0, DNS_HEADER as u8];
    let target = [label("unit"), name_again.clone()].concat();
    let location = [&[0; 4][..], &PORT.to_be_bytes(), &target].concat();
    let texts = ["flags=0x4", "srcvers=1.2"].map(label).concat();
    for (name, kind, data) in [(service, SRV, location), (name_again, TXT, texts)] {
        message.extend(name);
        message.extend(kind.to_be_bytes());
        message.extend([0x80, 1]);
        message.extend(seconds.to_be_bytes());
        message.extend((data.len() as u16).to_be_bytes());
        message.extend(data);
    }
    mdns(UNIT_ADDRESS, &message)
}

/// The iPhone's question for CarPlay services by mDNS, for an answer to it alone or to everybody.
pub(crate) fn query(is_alone: bool) -> Vec<u8> {
    const PTR: u8 = 12;
    let name = ["_airplay", "_tcp", "local", ""].map(label).concat();
    let kind = [0, PTR, if is_alone { 0x80 } else { 0 }, 1];
    mdns(PHONE_ADDRESS, &[&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0][..], &name, &kind].concat())
}

fn label(text: &str) -> Vec<u8> {
    [&[text.len() as u8], text.as_bytes()].concat()
}

/// A frame with an mDNS message.
fn mdns(source: Ipv6Addr, message: &[u8]) -> Vec<u8> {
    let port = 5353u16.to_be_bytes();
    let length = (message.len() as u16 + 8).to_be_bytes();
    let datagram = [&port[..], &port, &length, &[0; 2], message].concat();
    ipv6(source, Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb), UDP, &datagram)
}

/// The end of the iPhone's connection to the unit's CarPlay service, by the unit.
pub(super) fn end_of_connection() -> Vec<u8> {
    tcp((UNIT_ADDRESS, PORT), (PHONE_ADDRESS, PHONE_PORT), TCP_RST, &[])
}

/// The unit's answer to a frame that asks for a connection to its CarPlay service.
pub(super) fn accept(frame: &[u8]) -> Option<Vec<u8>> {
    let segment = Segment::read(frame)?;
    let (from, to) = ((UNIT_ADDRESS, PORT), (PHONE_ADDRESS, segment.source_port));
    (segment.opens && segment.target_port == PORT).then(|| tcp(from, to, TCP_SYN | TCP_ACK, &[]))
}

/// One of the iPhone's networks.
pub(super) struct Network {
    /// The neighbour's Ethernet address.
    address: [u8; 6],
    replies: VecDeque<Vec<u8>>,
    /// When the iPhone asks for the unit's service again, while it looks for it.
    asks_at: Option<Instant>,
    /// Whether it has asked for a connection to it.
    is_connecting: bool,
    pub is_connected: bool,
}

impl Network {
    pub fn new(address: [u8; 6]) -> Self {
        Self {
            address,
            replies: VecDeque::new(),
            asks_at: None,
            is_connecting: false,
            is_connected: false,
        }
    }

    /// Has the neighbour answer the frames in `block` it has an answer for, and the iPhone connect to
    /// the service it looks for, if it `takes_carplay`. Returns the frames.
    pub fn receive(&mut self, block: &[u8], takes_carplay: bool) -> Vec<Vec<u8>> {
        let frames = unpack(block).expect("the bridge sends good blocks");
        for frame in &frames {
            let is_for_it = frame.starts_with(&self.address) || frame.starts_with(&EVERYONE);
            let reply = if is_for_it { reply(frame, self.address) } else { None };
            self.replies.extend(reply.map(|frame| pack(&frame)));
            if takes_carplay && announced_port(frame).is_some() && self.asks_at.take().is_some() {
                self.is_connecting = true;
                self.send_segment(TCP_SYN, b"");
            }
            // The answer to its attempt: it makes its first request.
            if Segment::read(frame).is_some_and(|segment| segment.opens)
                && std::mem::take(&mut self.is_connecting)
            {
                self.is_connected = true;
                self.send_segment(TCP_ACK, b"POST /auth-setup RTSP/1.0");
            }
        }
        frames.into_iter().map(<[u8]>::to_vec).collect()
    }

    /// Has the iPhone look for the unit's service from now on.
    pub fn search(&mut self, now: Instant) {
        self.asks_at = Some(now + QUESTION_PAUSE);
        self.replies.push_back(pack(&query(true)));
    }

    fn send_segment(&mut self, flags: u8, data: &[u8]) {
        let (from, to) = ((PHONE_ADDRESS, PHONE_PORT), (UNIT_ADDRESS, PORT));
        self.replies.push_back(pack(&tcp(from, to, flags, data)));
    }

    /// The next block for the host.
    pub fn send(&mut self, now: Instant) -> Option<Vec<u8>> {
        if let Some(at) = &mut self.asks_at
            && now >= *at
        {
            *at = now + QUESTION_PAUSE;
            self.replies.push_back(pack(&query(false)));
        }
        self.replies.pop_front()
    }
}

/// What the neighbour at `address` answers to `frame`.
fn reply(frame: &[u8], address: [u8; 6]) -> Option<Vec<u8>> {
    let mut reply = frame.to_vec();
    let sender: [u8; 6] = frame.get(6..12)?.try_into().ok()?;
    reply[..6].copy_from_slice(&sender);
    reply[6..12].copy_from_slice(&address);
    let kind: [u8; 2] = frame.get(12..14)?.try_into().ok()?;
    if kind == ARP && frame.len() >= 42 && frame[20..22] == [0, 1] {
        reply[21] = 2;
        // The sender's addresses become the target's, and the other way round.
        reply[32..42].copy_from_slice(&frame[22..32]);
        reply[22..28].copy_from_slice(&address);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The frames the iPhone sends at `now`.
    fn sent(network: &mut Network, now: Instant) -> Vec<Vec<u8>> {
        let blocks = std::iter::from_fn(|| network.send(now));
        blocks.map(|block| unpack(&block).unwrap()[0].to_vec()).collect()
    }

    #[test]
    fn an_iphone_asks_for_the_service_until_it_can_connect_to_it() {
        let zero = Instant::now();
        let at = |seconds| zero + Duration::from_secs(seconds);
        let mut network = Network::new([2; 6]);
        assert!(sent(&mut network, zero).is_empty());
        network.search(zero);
        assert_eq!(sent(&mut network, zero), [query(true)]);
        for second in [1, 2, 60] {
            assert_eq!(sent(&mut network, at(second)), [query(false)]);
        }
        network.receive(&pack(&announcement(120)), false);
        assert!(sent(&mut network, at(60)).is_empty(), "the unit hasn't logged on");
        network.receive(&pack(&announcement(120)), true);
        let request = sent(&mut network, at(61));
        assert!(request.len() == 1 && !network.is_connected);
        network.receive(&pack(&accept(&request[0]).unwrap()), true);
        assert!(network.is_connected);
    }
}
