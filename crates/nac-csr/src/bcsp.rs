//! BCSP, the BlueCore Serial Protocol: the link between a host and a CSR Bluetooth core, here
//! its chip end.
//!
//! BCSP frames packets with SLIP (`0xC0` delimiters, `0xDB` escapes). Each packet has a
//! four-byte header — sequence and acknowledgement numbers, a reliable flag, an integrity
//! (CRC) flag, a channel and a 12-bit payload length, closed by a header checksum — then the
//! payload and, with the integrity flag, a CRC-16 (CCITT, bit-reversed, big-endian).
//!
//! Reliable packets (BCCMD, HCI commands and events, ACL data) carry a sequence number modulo 8
//! and are acknowledged by the next number the receiver expects, in the header of any packet
//! going the other way (or in an empty one on channel 0); unacknowledged ones are sent again.
//! Before any of that, both ends run the link establishment on channel 1: each sends SYNC until
//! it hears SYNC-RESP, then CONF until it hears CONF-RESP, answering the other's messages all
//! along. A SYNC from a peer whose link is up means the peer restarted.
//!
//! [`Link`] keeps that state and does no I/O: [`Link::receive`] takes bytes from the host,
//! [`Link::send`] queues a packet, and [`Link::take_output`] / [`Link::timer`] give the bytes to
//! write. Retransmission and the establishment's repetitions are driven by [`Link::timer`].

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

/// How often the establishment messages and unacknowledged packets are sent again.
pub const RESEND_INTERVAL: Duration = Duration::from_millis(250);
/// Reliable packets in flight at most (BCSP's window).
const WINDOW: usize = 4;
/// The most a payload carries: twelve bits of length.
const MAX_PAYLOAD: usize = 0xFFF;

const SLIP_END: u8 = 0xC0;
const SLIP_ESC: u8 = 0xDB;
const SLIP_ESC_END: u8 = 0xDC;
const SLIP_ESC_ESC: u8 = 0xDD;

/// BCSP channels.
pub mod channel {
    /// Acknowledgements only (empty packets).
    pub const ACK: u8 = 0;
    /// Link establishment.
    pub const LINK: u8 = 1;
    /// BlueCore commands (BCCMD).
    pub const BCCMD: u8 = 2;
    /// Host Query (HQ): chip-initiated indications and their host responses.
    pub const HQ: u8 = 3;
    /// HCI commands (host to chip) and events (chip to host).
    pub const HCI: u8 = 5;
    /// HCI ACL data.
    pub const ACL: u8 = 6;
    /// HCI SCO data.
    pub const SCO: u8 = 7;
}

/// The link establishment messages (channel 1).
mod establishment {
    pub const SYNC: [u8; 4] = [0xDA, 0xDC, 0xED, 0xED];
    pub const SYNC_RESP: [u8; 4] = [0xAC, 0xAF, 0xEF, 0xEE];
    pub const CONF: [u8; 4] = [0xAD, 0xEF, 0xAC, 0xED];
    pub const CONF_RESP: [u8; 4] = [0xDE, 0xAD, 0xD0, 0xD0];
}

/// A packet's payload as the link delivers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub channel: u8,
    pub payload: Vec<u8>,
}

/// What the link reports besides packets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEvent {
    /// The establishment completed: packets can flow.
    Up,
    /// The host restarted its end (it sent SYNC on a link that was up): the link starts over.
    PeerRestarted,
}

/// What [`Link::receive`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Received {
    pub packets: Vec<Packet>,
    pub events: Vec<LinkEvent>,
}

/// The link establishment's state (BCSP's names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Sending SYNC, waiting for SYNC-RESP.
    Shy,
    /// Sending CONF, waiting for CONF-RESP.
    Curious,
    /// Established.
    Garrulous,
}

/// The chip's end of a BCSP link.
#[derive(Debug)]
pub struct Link {
    state: State,
    decoder: SlipDecoder,
    /// The sequence number of the next reliable packet sent.
    tx_seq: u8,
    /// The oldest unacknowledged reliable packet's sequence number.
    tx_acked: u8,
    /// The sequence number expected from the host next (sent as our acknowledgement).
    rx_seq: u8,
    /// Whether the host is owed an acknowledgement.
    ack_owed: bool,
    /// Reliable packets waiting for the window.
    waiting: VecDeque<Packet>,
    /// Reliable packets sent and not yet acknowledged: sequence number and payload.
    in_flight: VecDeque<(u8, Packet)>,
    /// Encoded bytes ready to be written.
    output: Vec<u8>,
    next_resend: Option<Instant>,
}

impl Link {
    /// A link that starts its establishment at `now`.
    pub fn new(now: Instant) -> Self {
        let mut link = Self {
            state: State::Shy,
            decoder: SlipDecoder::default(),
            tx_seq: 0,
            tx_acked: 0,
            rx_seq: 0,
            ack_owed: false,
            waiting: VecDeque::new(),
            in_flight: VecDeque::new(),
            output: Vec::new(),
            next_resend: None,
        };
        link.restart(now);
        link
    }

    /// Whether the establishment completed.
    pub fn is_up(&self) -> bool {
        self.state == State::Garrulous
    }

    /// Starts the link over, as after a reset of the chip: everything queued is lost.
    pub fn restart(&mut self, now: Instant) {
        self.state = State::Shy;
        self.tx_seq = 0;
        self.tx_acked = 0;
        self.rx_seq = 0;
        self.ack_owed = false;
        self.waiting.clear();
        self.in_flight.clear();
        self.decoder = SlipDecoder::default();
        self.send_unreliable(channel::LINK, &establishment::SYNC);
        self.next_resend = Some(now + RESEND_INTERVAL);
    }

    /// Queues a reliable packet; it goes out once the link is up and the window has room.
    pub fn send(&mut self, channel: u8, payload: Vec<u8>, now: Instant) {
        assert!(payload.len() <= MAX_PAYLOAD, "BCSP payload of {} bytes", payload.len());
        self.waiting.push_back(Packet { channel, payload });
        self.pump(now);
    }

    /// Takes the bytes to write to the host.
    pub fn take_output(&mut self) -> Vec<u8> {
        if self.ack_owed {
            self.ack_owed = false;
            self.send_unreliable(channel::ACK, &[]);
        }
        std::mem::take(&mut self.output)
    }

    /// When [`timer`](Self::timer) wants to run next.
    pub fn deadline(&self) -> Option<Instant> {
        self.next_resend
    }

    /// Repeats the establishment's message or the unacknowledged packets, when due.
    pub fn timer(&mut self, now: Instant) {
        let Some(due) = self.next_resend else { return };
        if now < due {
            return;
        }
        match self.state {
            State::Shy => self.send_unreliable(channel::LINK, &establishment::SYNC),
            State::Curious => self.send_unreliable(channel::LINK, &establishment::CONF),
            State::Garrulous => {
                let resend: Vec<_> = self.in_flight.iter().cloned().collect();
                for (seq, packet) in resend {
                    self.encode(true, seq, &packet);
                }
            }
        }
        self.schedule(now);
    }

    /// Takes bytes from the host.
    pub fn receive(&mut self, bytes: &[u8], now: Instant) -> Received {
        let mut received = Received::default();
        for frame in self.decoder.feed(bytes) {
            if let Some(header) = Header::parse(&frame) {
                self.accept(header, &frame[4..4 + header.length], now, &mut received);
            }
        }
        received
    }

    fn accept(&mut self, header: Header, payload: &[u8], now: Instant, received: &mut Received) {
        if header.channel == channel::LINK {
            self.establish(payload, now, received);
            return;
        }
        if self.state != State::Garrulous {
            return;
        }
        self.acknowledged(header.ack, now);
        if header.reliable {
            // Out of order: dropped, and the expected number acknowledged again.
            self.ack_owed = true;
            if header.seq != self.rx_seq {
                return;
            }
            self.rx_seq = (self.rx_seq + 1) % 8;
        }
        if header.channel != channel::ACK {
            received.packets.push(Packet { channel: header.channel, payload: payload.to_vec() });
        }
    }

    fn establish(&mut self, message: &[u8], now: Instant, received: &mut Received) {
        match message {
            m if m == establishment::SYNC => {
                if self.state == State::Garrulous {
                    received.events.push(LinkEvent::PeerRestarted);
                    self.restart(now);
                } else if self.state == State::Shy {
                    // The host is (re)starting its end: our SYNC goes again at once, ahead of
                    // the answer, so that both ends leave Shy together instead of a resend
                    // interval apart (the host's transport manager allows half a second).
                    self.send_unreliable(channel::LINK, &establishment::SYNC);
                }
                self.send_unreliable(channel::LINK, &establishment::SYNC_RESP);
            }
            m if m == establishment::SYNC_RESP && self.state == State::Shy => {
                self.state = State::Curious;
                self.send_unreliable(channel::LINK, &establishment::CONF);
                self.schedule(now);
            }
            m if m == establishment::CONF => {
                if self.state != State::Shy {
                    self.send_unreliable(channel::LINK, &establishment::CONF_RESP);
                }
            }
            m if m == establishment::CONF_RESP && self.state == State::Curious => {
                self.state = State::Garrulous;
                self.next_resend = None;
                received.events.push(LinkEvent::Up);
                self.pump(now);
            }
            _ => {}
        }
    }

    /// Releases the packets the host acknowledged (it expects `ack` next).
    fn acknowledged(&mut self, ack: u8, now: Instant) {
        let mut released = false;
        while self.tx_acked != ack && !self.in_flight.is_empty() {
            self.in_flight.pop_front();
            self.tx_acked = (self.tx_acked + 1) % 8;
            released = true;
        }
        if released {
            self.next_resend = None;
            self.pump(now);
            if !self.in_flight.is_empty() {
                self.schedule(now);
            }
        }
    }

    /// Sends waiting packets while the window has room.
    fn pump(&mut self, now: Instant) {
        if self.state != State::Garrulous {
            return;
        }
        while self.in_flight.len() < WINDOW {
            let Some(packet) = self.waiting.pop_front() else { break };
            let seq = self.tx_seq;
            self.tx_seq = (self.tx_seq + 1) % 8;
            self.encode(true, seq, &packet);
            self.in_flight.push_back((seq, packet));
            if self.next_resend.is_none() {
                self.schedule(now);
            }
        }
    }

    fn schedule(&mut self, now: Instant) {
        self.next_resend = Some(now + RESEND_INTERVAL);
    }

    fn send_unreliable(&mut self, channel: u8, payload: &[u8]) {
        self.encode(false, 0, &Packet { channel, payload: payload.to_vec() });
    }

    /// Appends a packet, SLIP-framed, to the output; it carries the current acknowledgement.
    fn encode(&mut self, reliable: bool, seq: u8, packet: &Packet) {
        let length = packet.payload.len();
        let mut bytes = Vec::with_capacity(length + 6);
        bytes.push(seq | (self.rx_seq << 3) | 0x40 | if reliable { 0x80 } else { 0 });
        bytes.push(((length << 4) as u8) | packet.channel);
        bytes.push((length >> 4) as u8);
        bytes.push(!(bytes[0].wrapping_add(bytes[1]).wrapping_add(bytes[2])));
        bytes.extend_from_slice(&packet.payload);
        bytes.extend_from_slice(&crc(&bytes).to_be_bytes());
        // Every packet carries the acknowledgement.
        self.ack_owed = false;
        slip_encode(&bytes, &mut self.output);
    }
}

/// A packet header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) seq: u8,
    pub(crate) ack: u8,
    pub(crate) reliable: bool,
    pub(crate) channel: u8,
    pub(crate) length: usize,
}

impl Header {
    /// The header of an unescaped frame, if the frame is a well-formed packet (header
    /// checksum, length, and CRC where present).
    fn parse(frame: &[u8]) -> Option<Self> {
        let [b0, b1, b2, b3, ..] = *frame else { return None };
        if !(b0.wrapping_add(b1).wrapping_add(b2)) != b3 {
            return None;
        }
        let length = usize::from(b1 >> 4) | (usize::from(b2) << 4);
        let integrity = b0 & 0x40 != 0;
        let expected = 4 + length + if integrity { 2 } else { 0 };
        if frame.len() != expected {
            return None;
        }
        if integrity {
            let sent = u16::from_be_bytes([frame[expected - 2], frame[expected - 1]]);
            if crc(&frame[..expected - 2]) != sent {
                return None;
            }
        }
        Some(Self {
            seq: b0 & 7,
            ack: (b0 >> 3) & 7,
            reliable: b0 & 0x80 != 0,
            channel: b1 & 0x0F,
            length,
        })
    }
}

impl fmt::Display for Packet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "channel {}:", self.channel)?;
        self.payload.iter().try_for_each(|byte| write!(f, " {byte:02x}"))
    }
}

/// BCSP's CRC: CCITT, computed least significant bit first from 0xFFFF, sent bit-reversed.
fn crc(bytes: &[u8]) -> u16 {
    const TABLE: [u16; 16] = [
        0x0000, 0x1081, 0x2102, 0x3183, 0x4204, 0x5285, 0x6306, 0x7387, 0x8408, 0x9489, 0xA50A,
        0xB58B, 0xC60C, 0xD68D, 0xE70E, 0xF78F,
    ];
    let mut register: u16 = 0xFFFF;
    for &byte in bytes {
        register = (register >> 4) ^ TABLE[usize::from((register ^ u16::from(byte)) & 0x0F)];
        register = (register >> 4) ^ TABLE[usize::from((register ^ u16::from(byte >> 4)) & 0x0F)];
    }
    register.reverse_bits()
}

fn slip_encode(bytes: &[u8], output: &mut Vec<u8>) {
    output.push(SLIP_END);
    for &byte in bytes {
        match byte {
            SLIP_END => output.extend_from_slice(&[SLIP_ESC, SLIP_ESC_END]),
            SLIP_ESC => output.extend_from_slice(&[SLIP_ESC, SLIP_ESC_ESC]),
            _ => output.push(byte),
        }
    }
    output.push(SLIP_END);
}

/// Collects SLIP frames from a byte stream.
#[derive(Debug, Default)]
struct SlipDecoder {
    frame: Vec<u8>,
    escaped: bool,
}

impl SlipDecoder {
    /// Feeds bytes; returns the frames they completed (empty ones skipped).
    fn feed(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for &byte in bytes {
            match (byte, self.escaped) {
                (SLIP_END, _) => {
                    self.escaped = false;
                    if !self.frame.is_empty() {
                        frames.push(std::mem::take(&mut self.frame));
                    }
                }
                (SLIP_ESC, false) => self.escaped = true,
                (_, true) => {
                    self.escaped = false;
                    self.frame.push(match byte {
                        SLIP_ESC_END => SLIP_END,
                        SLIP_ESC_ESC => SLIP_ESC,
                        other => other,
                    });
                }
                (_, false) => self.frame.push(byte),
            }
            if self.frame.len() > 4 + MAX_PAYLOAD + 2 {
                // No packet is this long: resynchronise on the next delimiter.
                self.frame.clear();
            }
        }
        frames
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The host's end, as a test drives it: encodes and decodes packets.
    pub(crate) struct Host {
        pub seq: u8,
        pub ack: u8,
        decoder: SlipDecoder,
    }

    impl Host {
        pub fn new() -> Self {
            Self { seq: 0, ack: 0, decoder: SlipDecoder::default() }
        }

        /// A packet from the host; reliable ones take the next sequence number.
        pub fn packet(&mut self, reliable: bool, channel: u8, payload: &[u8]) -> Vec<u8> {
            let seq = if reliable { self.seq } else { 0 };
            if reliable {
                self.seq = (self.seq + 1) % 8;
            }
            let mut bytes = vec![
                seq | (self.ack << 3) | if reliable { 0x80 } else { 0 },
                ((payload.len() << 4) as u8) | channel,
                (payload.len() >> 4) as u8,
            ];
            bytes.push(!(bytes[0].wrapping_add(bytes[1]).wrapping_add(bytes[2])));
            bytes.extend_from_slice(payload);
            let mut framed = Vec::new();
            slip_encode(&bytes, &mut framed);
            framed
        }

        /// The packets in `bytes` from the chip; acknowledges the reliable ones.
        pub fn decode(&mut self, bytes: &[u8]) -> Vec<(Header, Vec<u8>)> {
            let packets: Vec<_> = self
                .decoder
                .feed(bytes)
                .into_iter()
                .map(|frame| {
                    let header = Header::parse(&frame).expect("a well-formed packet");
                    (header, frame[4..4 + header.length].to_vec())
                })
                .collect();
            for (header, _) in &packets {
                if header.reliable {
                    self.ack = (header.seq + 1) % 8;
                }
            }
            packets
        }

        /// Runs the establishment with `link`; returns the time it completed.
        pub fn establish(&mut self, link: &mut Link, now: Instant) -> Instant {
            let sync = self.decode(&link.take_output());
            assert_eq!(sync[0].1, establishment::SYNC);
            link.receive(&self.packet(false, channel::LINK, &establishment::SYNC), now);
            link.receive(&self.packet(false, channel::LINK, &establishment::SYNC_RESP), now);
            let replies = self.decode(&link.take_output());
            let payloads: Vec<_> = replies.iter().map(|(_, payload)| payload.clone()).collect();
            assert_eq!(
                payloads,
                [establishment::SYNC, establishment::SYNC_RESP, establishment::CONF]
            );
            link.receive(&self.packet(false, channel::LINK, &establishment::CONF), now);
            let up =
                link.receive(&self.packet(false, channel::LINK, &establishment::CONF_RESP), now);
            assert_eq!(up.events, [LinkEvent::Up]);
            assert_eq!(self.decode(&link.take_output())[0].1, establishment::CONF_RESP);
            now
        }
    }

    #[test]
    fn crc_matches_bluez() {
        // A SYNC packet with the integrity flag, as BlueZ's BCSP driver sends it.
        let bytes = [0x40, 0x41, 0x00, 0x7E, 0xDA, 0xDC, 0xED, 0xED];
        assert_eq!(crc(&bytes), 0xA97A);
    }

    #[test]
    fn slip_escapes_and_resynchronises() {
        let mut out = Vec::new();
        slip_encode(&[1, SLIP_END, SLIP_ESC, 2], &mut out);
        assert_eq!(out, [SLIP_END, 1, SLIP_ESC, SLIP_ESC_END, SLIP_ESC, SLIP_ESC_ESC, 2, SLIP_END]);
        let mut decoder = SlipDecoder::default();
        assert!(decoder.feed(&out[..3]).is_empty(), "a frame split across writes");
        assert_eq!(decoder.feed(&out[3..]), [vec![1, SLIP_END, SLIP_ESC, 2]]);
    }

    #[test]
    fn the_chip_syncs_until_answered() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let mut host = Host::new();
        assert_eq!(host.decode(&link.take_output())[0].1, establishment::SYNC);
        link.timer(start + Duration::from_millis(100));
        assert!(link.take_output().is_empty(), "not due yet");
        link.timer(start + RESEND_INTERVAL);
        assert_eq!(host.decode(&link.take_output())[0].1, establishment::SYNC);
        assert!(!link.is_up());
    }

    #[test]
    fn establishment_then_reliable_packets_both_ways() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let mut host = Host::new();
        let now = host.establish(&mut link, start);
        assert!(link.is_up());

        let command = [0x03, 0x0C, 0x00];
        let received = link.receive(&host.packet(true, channel::HCI, &command), now);
        assert_eq!(received.packets, [Packet { channel: channel::HCI, payload: command.to_vec() }]);
        link.send(channel::HCI, vec![0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00], now);
        let sent = host.decode(&link.take_output());
        let (header, payload) = &sent[0];
        assert!(header.reliable && header.seq == 0 && header.ack == 1, "{header:?}");
        assert_eq!(payload, &[0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00]);
    }

    #[test]
    fn unacknowledged_packets_are_sent_again_until_acknowledged() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let mut host = Host::new();
        let now = host.establish(&mut link, start);
        link.send(channel::BCCMD, vec![1, 2], now);
        host.decode(&link.take_output());
        link.timer(now + RESEND_INTERVAL);
        let again = host.decode(&link.take_output());
        assert_eq!((again[0].0.seq, again[0].1.as_slice()), (0, &[1, 2][..]));
        // An empty acknowledgement releases it.
        link.receive(&host.packet(false, channel::ACK, &[]), now + RESEND_INTERVAL);
        link.timer(now + RESEND_INTERVAL * 3);
        assert!(link.take_output().is_empty());
    }

    #[test]
    fn the_window_holds_back_the_fifth_packet() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let mut host = Host::new();
        let now = host.establish(&mut link, start);
        for i in 0..5 {
            link.send(channel::HCI, vec![i], now);
        }
        let first = link.take_output();
        let first: Vec<_> = Host::new().decode(&first).into_iter().map(|(h, _)| h.seq).collect();
        assert_eq!(first, [0, 1, 2, 3]);
        host.ack = 2;
        link.receive(&host.packet(false, channel::ACK, &[]), now);
        let rest: Vec<_> =
            Host::new().decode(&link.take_output()).into_iter().map(|(h, p)| (h.seq, p)).collect();
        assert_eq!(rest, [(4, vec![4])]);
    }

    #[test]
    fn a_repeated_packet_is_acknowledged_not_delivered_twice() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let mut host = Host::new();
        let now = host.establish(&mut link, start);
        let packet = host.packet(true, channel::HCI, &[1]);
        assert_eq!(link.receive(&packet, now).packets.len(), 1);
        assert!(link.receive(&packet, now).packets.is_empty());
        let acks = host.decode(&link.take_output());
        assert_eq!((acks[0].0.channel, acks[0].0.ack), (channel::ACK, 1));
    }

    #[test]
    fn a_sync_on_an_established_link_is_a_peer_restart() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let mut host = Host::new();
        let now = host.establish(&mut link, start);
        let received = link.receive(&host.packet(false, channel::LINK, &establishment::SYNC), now);
        assert_eq!(received.events, [LinkEvent::PeerRestarted]);
        assert!(!link.is_up());
        let replies: Vec<_> =
            Host::new().decode(&link.take_output()).into_iter().map(|(_, p)| p).collect();
        assert_eq!(replies, [establishment::SYNC.to_vec(), establishment::SYNC_RESP.to_vec()]);
    }

    #[test]
    fn corrupt_packets_are_ignored() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let mut host = Host::new();
        let now = host.establish(&mut link, start);
        // The header checksum catches a damaged header (the test host sends no CRC).
        let mut packet = host.packet(true, channel::HCI, &[1, 2, 3]);
        packet[2] ^= 0x10;
        assert!(link.receive(&packet, now).packets.is_empty());
        // The CRC catches a damaged payload.
        let mut chip = Link::new(now);
        let mut framed = Vec::new();
        let mut bytes = vec![0x40, 0x41, 0x00, 0x7E, 0xDA, 0xDC, 0xED, 0xED];
        bytes.extend_from_slice(&crc(&bytes).to_be_bytes());
        bytes[5] ^= 1;
        slip_encode(&bytes, &mut framed);
        chip.take_output();
        chip.receive(&framed, now);
        assert!(chip.take_output().is_empty(), "the damaged SYNC isn't answered");
    }
}
