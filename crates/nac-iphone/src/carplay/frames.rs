//! What the bridge reads in the frames on CarPlay's network: that the head unit's CarPlay service is
//! there, and the connections to it.

use std::net::Ipv6Addr;

const IPV6: [u8; 2] = [0x86, 0xdd];
const ETHERNET_HEADER: usize = 14;
const IPV6_HEADER: usize = 40;
const TCP: u8 = 6;
const UDP: u8 = 17;
const UDP_HEADER: usize = 8;
const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;

const MDNS_PORT: u16 = 5353;
const DNS_HEADER: usize = 12;
const DNS_RESPONSE: u8 = 0x80;
const DNS_SRV: u16 = 33;
/// What the names of AirPlay services end with; CarPlay is one.
const SERVICE: &str = "._airplay._tcp.local";

/// The port of the CarPlay service that `frame`, one of the unit's, announces by mDNS, if it does. The
/// unit's firewall lets that through only once the unit has logged on, and the service listens by then.
pub fn announced_port(frame: &[u8]) -> Option<u16> {
    let Packet { source, protocol: UDP, payload } = Packet::read(frame)? else { return None };
    if short(payload, 0)? != MDNS_PORT || !source.is_unicast_link_local() {
        return None;
    }
    service_port(payload.get(UDP_HEADER..)?)
}

/// The port in an mDNS message's record of an AirPlay service.
fn service_port(message: &[u8]) -> Option<u16> {
    if message.get(2)? & DNS_RESPONSE == 0 {
        return None;
    }
    let count = |at| short(message, at).map(u32::from);
    let mut at = DNS_HEADER;
    for _ in 0..count(4)? {
        at = name(message, at)?.1 + 4;
    }
    // The answers, authorities and additional records.
    for _ in 0..count(6)? + count(8)? + count(10)? {
        let (owner, start) = name(message, at)?;
        let (kind, length) = (short(message, start)?, short(message, start + 8)?);
        // A record that ends has no time to live.
        let is_alive = message.get(start + 4..start + 8)? != [0; 4];
        let data = start + 10..start + 10 + usize::from(length);
        at = data.end;
        let data = message.get(data)?;
        if kind == DNS_SRV && is_alive && owner.ends_with(SERVICE) {
            // After its priority and weight.
            return short(data, 4);
        }
    }
    None
}

/// A frame of a TCP connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub source_port: u16,
    pub target_port: u16,
    /// Opens the connection, or accepts it.
    pub opens: bool,
    /// Ends it, in either way.
    pub ends: bool,
    pub has_data: bool,
}

impl Segment {
    pub fn read(frame: &[u8]) -> Option<Self> {
        let Packet { protocol: TCP, payload, .. } = Packet::read(frame)? else { return None };
        let flags = *payload.get(13)?;
        Some(Self {
            source_port: short(payload, 0)?,
            target_port: short(payload, 2)?,
            opens: flags & TCP_SYN != 0,
            ends: flags & (TCP_FIN | TCP_RST) != 0,
            has_data: payload.len() > usize::from(payload[12] >> 4) * 4,
        })
    }
}

/// An IPv6 packet. Extension headers aren't followed: nothing that is read here has any.
struct Packet<'a> {
    source: Ipv6Addr,
    protocol: u8,
    payload: &'a [u8],
}

impl<'a> Packet<'a> {
    fn read(frame: &'a [u8]) -> Option<Self> {
        if frame.get(12..14)? != IPV6 {
            return None;
        }
        let (header, payload) = frame[ETHERNET_HEADER..].split_at_checked(IPV6_HEADER)?;
        let source: [u8; 16] = header[8..24].try_into().ok()?;
        // Ethernet may pad a frame.
        let payload = payload.get(..short(header, 4)?.into())?;
        Some(Self { source: source.into(), protocol: header[6], payload })
    }
}

/// The name at `at`, in lower case, and where it ends.
fn name(message: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut name = String::new();
    let mut end = None;
    // A name has at most 127 labels, and a pointer may lead back to itself.
    for _ in 0..256 {
        let length = usize::from(*message.get(at)?);
        if length == 0 {
            return Some((name, end.unwrap_or(at + 1)));
        }
        if length & 0xc0 == 0xc0 {
            end.get_or_insert(at + 2);
            at = usize::from(short(message, at)? & 0x3fff);
            continue;
        }
        let label = message.get(at + 1..at + 1 + length)?;
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(label).to_ascii_lowercase());
        at += 1 + length;
    }
    None
}

/// The big-endian number at `at`, if it is there whole.
fn short(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::network::{self, UNIT_ADDRESS};

    #[test]
    fn the_units_announcement_has_the_port() {
        assert_eq!(announced_port(&network::announcement(120)), Some(network::PORT));
        assert_eq!(announced_port(&network::query(false)), None);
    }

    #[test]
    fn a_service_that_ends_and_a_cut_frame_are_no_announcement() {
        assert_eq!(announced_port(&network::announcement(0)), None);
        let whole = network::announcement(120);
        for cut in 0..whole.len() {
            assert_eq!(announced_port(&whole[..cut]), None, "cut at {cut}");
        }
        // A name that points to itself.
        assert_eq!(name(&[0xc0, 0], 0), None);
    }

    #[test]
    fn a_segment_says_what_it_does_to_its_connection() {
        const ACK: u8 = 0x10;
        for (flags, data, [opens, ends, has_data]) in [
            (TCP_SYN, &b""[..], [true, false, false]),
            (TCP_SYN | ACK, b"", [true, false, false]),
            (ACK, b"", [false; 3]),
            (ACK, b"data", [false, false, true]),
            (TCP_FIN | ACK, b"", [false, true, false]),
            (TCP_RST, b"", [false, true, false]),
        ] {
            let frame = network::tcp((UNIT_ADDRESS, 7), (UNIT_ADDRESS, 9), flags, data);
            let expected = Segment { source_port: 7, target_port: 9, opens, ends, has_data };
            assert_eq!(Segment::read(&frame), Some(expected));
        }
        assert_eq!(Segment::read(&network::announcement(120)), None);
    }
}
