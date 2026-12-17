//! The box's side of the network: what it lets through between the head unit and the mobile
//! network.
//!
//! The box's IP side is QEMU's user-mode network (slirp), configured as the box's subnet: it
//! answers DHCP with the head unit's address, is the gateway and DNS, and reaches the internet
//! through the host. Frames travel to it over a QEMU `stream` netdev: each frame preceded by
//! its length, a 32-bit big-endian number ([`FrameBuffer`]).
//!
//! What the head unit sends passes the box's [`Gate`], frame by frame. The user-mode network
//! answers a few services on the link itself (DHCP, DNS, ping to the box) but hands any other
//! connection to an address in its subnet to the host's loopback interface, where the
//! emulator's own control ports and whatever else runs on the PC listen: the gate lets only
//! the link's services and the MQTT control channel into the subnet, and the head unit's
//! internet traffic out only while the head unit has the box's data channel open.

use std::net::Ipv4Addr;

/// The link's addresses, as the firmware's ATB scripts configure them: the head unit `.254`,
/// the box `.253` (its gateway), in `172.31.254.0/24`.
pub const SUBNET: Ipv4Addr = Ipv4Addr::new(172, 31, 254, 0);
pub const PREFIX: u8 = 24;
pub const BOX_ADDRESS: Ipv4Addr = Ipv4Addr::new(172, 31, 254, 253);
pub const HEAD_UNIT_ADDRESS: Ipv4Addr = Ipv4Addr::new(172, 31, 254, 254);
/// The DNS server the box hands out: within the link, but not the box's own address, which the
/// user-mode network keeps for itself.
pub const DNS_ADDRESS: Ipv4Addr = Ipv4Addr::new(172, 31, 254, 252);
/// The head unit's MQTT broker, which the box connects to.
pub const BROKER_PORT: u16 = 1883;

/// The largest frame accepted from the stream.
const MAX_STREAM_FRAME: usize = 65_536;

/// Splits the netdev stream into frames.
#[derive(Debug, Default)]
pub struct FrameBuffer {
    bytes: Vec<u8>,
}

/// A frame length the stream can't carry: the stream is out of step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("netdev stream frame of {0} bytes")]
pub struct BadFrame(pub usize);

impl FrameBuffer {
    pub fn extend(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// The next complete frame, if there is one.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, BadFrame> {
        if self.bytes.len() < 4 {
            return Ok(None);
        }
        let length = u32::from_be_bytes(self.bytes[..4].try_into().expect("four bytes")) as usize;
        if length == 0 || length > MAX_STREAM_FRAME {
            return Err(BadFrame(length));
        }
        if self.bytes.len() < 4 + length {
            return Ok(None);
        }
        let frame = self.bytes[4..4 + length].to_vec();
        self.bytes.drain(..4 + length);
        Ok(Some(frame))
    }
}

/// A frame as the stream carries it.
pub fn stream_frame(frame: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4 + frame.len());
    bytes.extend((frame.len() as u32).to_be_bytes());
    bytes.extend_from_slice(frame);
    bytes
}

/// What the head unit may send through the box: the link's own services and the control
/// channel always, the internet while the data channel is open, nothing else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gate {
    pub data_channel: bool,
}

/// How a frame from the head unit counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Traffic {
    /// The link's own: ARP, DHCP, DNS, ping to the box, the head unit's side of the MQTT
    /// connection the box opened.
    Link,
    /// To the internet, through the box's modem.
    Internet,
    /// Anything else: a connection to another address in the subnet (which the user-mode
    /// network would hand to the host), to loopback, broadcast or multicast, other protocols.
    Refused,
}

impl Gate {
    /// Whether a frame from the head unit goes on.
    pub fn passes(&self, frame: &[u8]) -> bool {
        match classify(frame) {
            Traffic::Link => true,
            Traffic::Internet => self.data_channel,
            Traffic::Refused => false,
        }
    }
}

mod ip {
    pub const ICMP: u8 = 1;
    pub const TCP: u8 = 6;
    pub const UDP: u8 = 17;
}

const DHCP_SERVER_PORT: u16 = 67;
const DHCP_CLIENT_PORT: u16 = 68;
const DNS_PORT: u16 = 53;
const TCP_SYN: u8 = 0x02;
const TCP_ACK: u8 = 0x10;

/// The parts of an IPv4 packet the gate looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Packet {
    destination: Ipv4Addr,
    protocol: u8,
    /// Source and destination port of a TCP or UDP packet that carries its header (not a later
    /// fragment).
    ports: Option<(u16, u16)>,
    /// A TCP segment's flags.
    tcp_flags: u8,
}

fn classify(frame: &[u8]) -> Traffic {
    const ETHERTYPE_IPV4: [u8; 2] = [0x08, 0x00];
    const ETHERTYPE_ARP: [u8; 2] = [0x08, 0x06];
    match frame.get(12..14) {
        Some(ethertype) if ethertype == ETHERTYPE_ARP => Traffic::Link,
        Some(ethertype) if ethertype == ETHERTYPE_IPV4 => match ipv4(&frame[14..]) {
            Some(packet) => classify_ipv4(packet),
            None => Traffic::Refused,
        },
        _ => Traffic::Refused,
    }
}

fn classify_ipv4(packet: Packet) -> Traffic {
    let Packet { destination, protocol, ports, tcp_flags } = packet;
    let dhcp = protocol == ip::UDP && ports == Some((DHCP_CLIENT_PORT, DHCP_SERVER_PORT));
    if destination.is_broadcast() {
        return if dhcp { Traffic::Link } else { Traffic::Refused };
    }
    if within_subnet(destination) {
        let to_dns = matches!(protocol, ip::UDP | ip::TCP)
            && destination == DNS_ADDRESS
            && ports.is_some_and(|(_, port)| port == DNS_PORT);
        // The broker's side of the connection the box opened through the forwarded port: never
        // the opening of a new one.
        let broker = protocol == ip::TCP
            && destination == BOX_ADDRESS
            && ports.is_some_and(|(port, _)| port == BROKER_PORT)
            && tcp_flags & (TCP_SYN | TCP_ACK) != TCP_SYN;
        let to_box = destination == BOX_ADDRESS && (dhcp || protocol == ip::ICMP);
        return if to_dns || broker || to_box { Traffic::Link } else { Traffic::Refused };
    }
    if is_public(destination) { Traffic::Internet } else { Traffic::Refused }
}

/// An address on the internet: what a mobile network reaches, never the LANs around the PC or
/// the PC itself.
fn is_public(address: Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();
    let this_network = first == 0;
    let shared = first == 100 && second & 0xc0 == 64; // 100.64.0.0/10, carrier-grade NAT
    let reserved = first >= 240;
    !(this_network
        || shared
        || reserved
        || address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_multicast())
}

fn within_subnet(address: Ipv4Addr) -> bool {
    let mask = u32::MAX << (32 - PREFIX);
    u32::from(address) & mask == u32::from(SUBNET)
}

/// The IPv4 packet at the start of `bytes`, if its header is whole.
fn ipv4(bytes: &[u8]) -> Option<Packet> {
    let version_and_length = *bytes.first()?;
    let header = usize::from(version_and_length & 0x0f) * 4;
    if version_and_length >> 4 != 4 || header < 20 || bytes.len() < header {
        return None;
    }
    let protocol = bytes[9];
    let destination = Ipv4Addr::new(bytes[16], bytes[17], bytes[18], bytes[19]);
    let fragment_offset = u16::from_be_bytes([bytes[6], bytes[7]]) & 0x1fff;
    let transport = &bytes[header..];
    let port = |at: usize| Some(u16::from_be_bytes([*transport.get(at)?, *transport.get(at + 1)?]));
    let ports = match protocol {
        ip::TCP | ip::UDP if fragment_offset == 0 => port(0).zip(port(2)),
        _ => None,
    };
    let tcp_flags = match protocol {
        ip::TCP if fragment_offset == 0 => transport.get(13).copied().unwrap_or(0),
        _ => 0,
    };
    Some(Packet { destination, protocol, ports, tcp_flags })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An Ethernet frame with an IPv4 packet (header of 20 bytes, or `options` more) of
    /// `protocol` to `destination`, with ports and TCP flags where they apply.
    fn frame(
        protocol: u8,
        destination: Ipv4Addr,
        ports: (u16, u16),
        tcp_flags: u8,
        options: usize,
    ) -> Vec<u8> {
        let header = 20 + options;
        let mut frame = vec![0; 14 + header + 20];
        frame[12..14].copy_from_slice(&[0x08, 0x00]);
        let ip = &mut frame[14..];
        ip[0] = 0x40 | (header / 4) as u8;
        ip[9] = protocol;
        ip[12..16].copy_from_slice(&HEAD_UNIT_ADDRESS.octets());
        ip[16..20].copy_from_slice(&destination.octets());
        let transport = &mut ip[header..];
        transport[0..2].copy_from_slice(&ports.0.to_be_bytes());
        transport[2..4].copy_from_slice(&ports.1.to_be_bytes());
        transport[13] = tcp_flags;
        frame
    }

    fn tcp(destination: Ipv4Addr, ports: (u16, u16), flags: u8) -> Vec<u8> {
        frame(ip::TCP, destination, ports, flags, 0)
    }

    fn udp(destination: Ipv4Addr, ports: (u16, u16)) -> Vec<u8> {
        frame(ip::UDP, destination, ports, 0, 0)
    }

    const OPEN: Gate = Gate { data_channel: true };
    const CLOSED: Gate = Gate { data_channel: false };
    const INTERNET: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);

    #[test]
    fn the_stream_carries_length_prefixed_frames() {
        let mut buffer = FrameBuffer::default();
        let mut bytes = stream_frame(&[1, 2, 3]);
        bytes.extend(stream_frame(&[4]));
        buffer.extend(&bytes[..5]);
        assert_eq!(buffer.next_frame(), Ok(None));
        buffer.extend(&bytes[5..]);
        assert_eq!(buffer.next_frame(), Ok(Some(vec![1, 2, 3])));
        assert_eq!(buffer.next_frame(), Ok(Some(vec![4])));
        assert_eq!(buffer.next_frame(), Ok(None));
        buffer.extend(&[0, 0, 0, 0]);
        assert_eq!(buffer.next_frame(), Err(BadFrame(0)));
    }

    #[test]
    fn the_links_services_always_pass() {
        let arp = {
            let mut frame = vec![0; 42];
            frame[12..14].copy_from_slice(&[0x08, 0x06]);
            frame
        };
        let dhcp = (DHCP_CLIENT_PORT, DHCP_SERVER_PORT);
        for gate in [OPEN, CLOSED] {
            assert!(gate.passes(&arp));
            assert!(gate.passes(&udp(Ipv4Addr::BROADCAST, dhcp)));
            assert!(gate.passes(&udp(BOX_ADDRESS, dhcp)), "a lease renewed");
            assert!(gate.passes(&udp(DNS_ADDRESS, (40000, DNS_PORT))));
            assert!(gate.passes(&frame(ip::ICMP, BOX_ADDRESS, (0x0800, 0), 0, 0)), "ping");
            // The broker answering the box, even with IP options in the header.
            let answer = frame(ip::TCP, BOX_ADDRESS, (BROKER_PORT, 50000), TCP_ACK, 8);
            assert!(gate.passes(&answer));
            assert!(gate.passes(&tcp(BOX_ADDRESS, (BROKER_PORT, 50000), TCP_SYN | TCP_ACK)));
        }
    }

    /// The user-mode network would hand these to the host's loopback interface.
    #[test]
    fn nothing_else_reaches_into_the_subnet_or_the_hosts_loopback() {
        let first = Ipv4Addr::new(172, 31, 254, 1);
        for gate in [OPEN, CLOSED] {
            for destination in [BOX_ADDRESS, first, DNS_ADDRESS] {
                assert!(!gate.passes(&tcp(destination, (40000, 4444), TCP_SYN)), "{destination}");
                assert!(!gate.passes(&tcp(destination, (40000, 4444), TCP_ACK)), "{destination}");
                assert!(!gate.passes(&udp(destination, (40000, 4444))), "{destination}");
            }
            // A connection opened from the broker's port is still a new one.
            assert!(!gate.passes(&tcp(BOX_ADDRESS, (BROKER_PORT, 4444), TCP_SYN)));
            assert!(!gate.passes(&udp(BOX_ADDRESS, (BROKER_PORT, 4444))));
            assert!(!gate.passes(&tcp(Ipv4Addr::LOCALHOST, (40000, 4444), TCP_SYN)));
            assert!(!gate.passes(&udp(Ipv4Addr::BROADCAST, (40000, 4444))));
            assert!(!gate.passes(&udp(Ipv4Addr::new(224, 0, 0, 251), (5353, 5353))));
            assert!(!gate.passes(&[0; 60]), "not IPv4 or ARP");
            assert!(!gate.passes(&tcp(INTERNET, (1, 2), 0)[..30]), "a truncated header");
        }
    }

    #[test]
    fn fragments_carry_no_exception() {
        // A later fragment has no ports to show it belongs to the box's MQTT connection.
        let mut later = tcp(BOX_ADDRESS, (BROKER_PORT, 50000), TCP_ACK);
        later[14 + 6..14 + 8].copy_from_slice(&0x0010u16.to_be_bytes());
        // A first fragment (more fragments follow) opening a connection from the broker's port.
        let mut first = tcp(BOX_ADDRESS, (BROKER_PORT, 4444), TCP_SYN);
        first[14 + 6..14 + 8].copy_from_slice(&0x2000u16.to_be_bytes());
        for gate in [OPEN, CLOSED] {
            assert!(!gate.passes(&later));
            assert!(!gate.passes(&first));
        }
    }

    #[test]
    fn frames_other_than_plain_ipv4_and_arp_are_refused() {
        // 802.1Q: the IPv4 packet behind a VLAN tag.
        let mut vlan = tcp(INTERNET, (40000, 443), TCP_SYN);
        vlan.splice(12..12, [0x81, 0x00, 0x00, 0x01]);
        let mut ipv6 = vec![0; 60];
        ipv6[12..14].copy_from_slice(&[0x86, 0xdd]);
        ipv6[14] = 0x60;
        for gate in [OPEN, CLOSED] {
            assert!(!gate.passes(&vlan));
            assert!(!gate.passes(&ipv6));
        }
    }

    #[test]
    fn the_mobile_network_reaches_no_private_or_local_range() {
        for destination in [
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(0, 1, 2, 3),
            Ipv4Addr::new(169, 254, 1, 1),
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(240, 0, 0, 1),
        ] {
            assert!(!OPEN.passes(&tcp(destination, (40000, 443), TCP_SYN)), "{destination}");
        }
        assert!(OPEN.passes(&tcp(Ipv4Addr::new(100, 128, 0, 1), (40000, 443), TCP_SYN)));
    }

    #[test]
    fn the_internet_only_with_the_data_channel_open() {
        let web = tcp(INTERNET, (40000, 443), TCP_SYN);
        assert!(OPEN.passes(&web));
        assert!(!CLOSED.passes(&web));
        let dns = udp(Ipv4Addr::new(8, 8, 8, 8), (40000, DNS_PORT));
        assert!(OPEN.passes(&dns) && !CLOSED.passes(&dns));
    }
}
