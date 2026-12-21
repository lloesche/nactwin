//! Frame-level traffic gate for QEMU user-mode (slirp) network links.
//!
//! QEMU's user-mode network answers DHCP, DNS and gateway ping on its configured subnet, but hands
//! any other connection to its gateway or subnet addresses to the host's loopback interface (where
//! emulator control ports and host services listen). A [`Policy`] lets through only ARP, the
//! link's own services (DHCP, DNS, gateway ping, and any explicitly forwarded server ports), and
//! public internet destinations when `internet` is enabled — refusing private, loopback,
//! link-local, multicast, reserved, non-IPv4 and fragmented bypass traffic.

use std::net::Ipv4Addr;

/// Address and forwarding configuration for one QEMU user-mode (slirp) subnet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub subnet: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Ipv4Addr,
    pub dns: Ipv4Addr,
    /// Guest TCP server ports allowed to answer forwarded connections through `gateway`
    /// (never opening a new outbound SYN).
    pub forwarded_ports: &'static [u16],
}

/// How an Ethernet frame from the guest counts under a [`Policy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Traffic {
    /// The link's own services: ARP, DHCP, DNS, ping to `gateway`, and replies from
    /// `forwarded_ports`.
    Link,
    /// Publicly routable internet traffic.
    Internet,
    /// Anything else: other addresses in the subnet, loopback, private LANs, broadcast/multicast,
    /// VLAN-tagged, IPv6, or malformed frames.
    Refused,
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

impl Policy {
    /// Classifies an Ethernet frame from the guest.
    pub fn classify(&self, frame: &[u8]) -> Traffic {
        const ETHERTYPE_IPV4: [u8; 2] = [0x08, 0x00];
        const ETHERTYPE_ARP: [u8; 2] = [0x08, 0x06];
        match frame.get(12..14) {
            Some(ethertype) if ethertype == ETHERTYPE_ARP => Traffic::Link,
            Some(ethertype) if ethertype == ETHERTYPE_IPV4 => match ipv4(&frame[14..]) {
                Some(packet) => self.classify_ipv4(packet),
                None => Traffic::Refused,
            },
            _ => Traffic::Refused,
        }
    }

    /// Whether a frame from the guest may pass to slirp (`internet` controls public destinations).
    pub fn passes(&self, frame: &[u8], internet: bool) -> bool {
        match self.classify(frame) {
            Traffic::Link => true,
            Traffic::Internet => internet,
            Traffic::Refused => false,
        }
    }

    fn classify_ipv4(&self, packet: Packet) -> Traffic {
        let Packet { destination, protocol, ports, tcp_flags } = packet;
        let dhcp = protocol == ip::UDP && ports == Some((DHCP_CLIENT_PORT, DHCP_SERVER_PORT));
        if destination.is_broadcast() {
            return if dhcp { Traffic::Link } else { Traffic::Refused };
        }
        if self.within_subnet(destination) {
            let to_dns = matches!(protocol, ip::UDP | ip::TCP)
                && destination == self.dns
                && ports.is_some_and(|(_, port)| port == DNS_PORT);
            // The guest's side of a connection opened through a forwarded port: never a new SYN.
            let forwarded = protocol == ip::TCP
                && destination == self.gateway
                && ports.is_some_and(|(port, _)| self.forwarded_ports.contains(&port))
                && tcp_flags & (TCP_SYN | TCP_ACK) != TCP_SYN;
            let to_gateway = destination == self.gateway && (dhcp || protocol == ip::ICMP);
            return if to_dns || forwarded || to_gateway {
                Traffic::Link
            } else {
                Traffic::Refused
            };
        }
        if is_public(destination) { Traffic::Internet } else { Traffic::Refused }
    }

    fn within_subnet(&self, address: Ipv4Addr) -> bool {
        let mask = if self.prefix == 0 { 0 } else { u32::MAX << (32 - self.prefix) };
        u32::from(address) & mask == u32::from(self.subnet) & mask
    }
}

/// An address on the internet: never the LANs around the host or the host itself.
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
