//! The packets of iAP2's link layer, cut from a byte stream.
//!
//! A packet has a header with a checksum and, if it carries a session's data, a payload with
//! another. Each packet with data has the number after the last one's; the others repeat it.

/// The start of a packet: this, its length, control bits, sequence number, acknowledged number,
/// session and the header's checksum.
const START: [u8; 2] = [0xff, 0x5a];
/// What both ends say before they negotiate, and when one of them starts afresh.
pub const GREETING: [u8; 6] = [0xff, 0x55, 0x02, 0x00, 0xee, 0x10];
const HEADER: usize = 9;
/// What a packet needs besides its payload.
pub const OVERHEAD: usize = HEADER + 1;

/// Control bits: the packet negotiates the link, ...
pub const SYN: u8 = 0x80;
/// ... acknowledges what has come up to a number, ...
pub const ACK: u8 = 0x40;
/// ... lists in its payload what has come after a gap, ...
pub const EAK: u8 = 0x20;
/// ... or ends the link.
pub const RST: u8 = 0x10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub control: u8,
    pub sequence: u8,
    pub acknowledged: u8,
    pub session: u8,
    pub payload: Option<Vec<u8>>,
}

impl Packet {
    pub fn encode(&self) -> Vec<u8> {
        let payload = self.payload.as_ref();
        let length = payload.map_or(HEADER, |payload| OVERHEAD + payload.len());
        let [high, low] = (length as u16).to_be_bytes();
        let [start, second] = START;
        let Self { control, sequence, acknowledged, session, .. } = *self;
        let mut bytes = vec![start, second, high, low, control, sequence, acknowledged, session];
        bytes.push(sum(&bytes).wrapping_neg());
        if let Some(payload) = payload {
            bytes.extend_from_slice(payload);
            bytes.push(sum(payload).wrapping_neg());
        }
        bytes
    }

    /// From its bytes, whose header is good. `None` if the payload is broken.
    fn decode(bytes: &[u8]) -> Option<Self> {
        let payload = match bytes[HEADER..].split_last() {
            Some((_, payload)) if sum(&bytes[HEADER..]) == 0 => Some(payload.to_vec()),
            Some(_) => return None,
            None => None,
        };
        let [control, sequence, acknowledged, session] = [4, 5, 6, 7].map(|at| bytes[at]);
        Some(Self { control, sequence, acknowledged, session, payload })
    }
}

/// A part of the stream.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Packet(Packet),
    /// [`GREETING`].
    Greeting,
}

/// Cuts a stream into its packets. Bytes that are none, and broken packets, are left out: whoever
/// sent them misses the acknowledgement.
#[derive(Default)]
pub struct PacketReader {
    /// The start of a packet or greeting that isn't there whole yet.
    unread: Vec<u8>,
}

impl PacketReader {
    /// Takes the next bytes. The start of a packet is kept until the rest of it has come, or until
    /// [`Self::flush`].
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Piece> {
        self.unread.extend_from_slice(bytes);
        self.advance(false)
    }

    /// Gives up what is kept, for when the sender has paused: the rest of that packet isn't coming.
    /// Returns the pieces that were hidden in it.
    pub fn flush(&mut self) -> Vec<Piece> {
        self.advance(true)
    }

    fn advance(&mut self, has_ended: bool) -> Vec<Piece> {
        let mut pieces = Vec::new();
        let (mut at, mut left_out) = (0, 0);
        loop {
            let start = piece_start(&self.unread[at..]);
            (at, left_out) = (at + start, left_out + start);
            let rest = &self.unread[at..];
            if rest.is_empty() {
                break;
            }
            let piece = match piece_length(rest) {
                Length::Known(length) if length <= rest.len() => {
                    let piece = if rest.starts_with(&GREETING) {
                        Some(Piece::Greeting)
                    } else {
                        Packet::decode(&rest[..length]).map(Piece::Packet)
                    };
                    piece.map(|piece| (piece, length))
                }
                Length::Known(_) | Length::Unknown if !has_ended => break,
                _ => None,
            };
            if let Some((piece, length)) = piece {
                pieces.push(piece);
                at += length;
            } else {
                // Another packet may start within what turned out to be none, or a broken one.
                let skipped = START.len().min(rest.len());
                (at, left_out) = (at + skipped, left_out + skipped);
            }
        }
        if left_out > 0 {
            log::debug!("iPhone: {left_out} bytes of iAP2 are no packet");
        }
        self.unread.drain(..at);
        pieces
    }
}

/// What the first bytes of a possible packet or greeting say of its length.
enum Length {
    Known(usize),
    /// Not all of the header is there.
    Unknown,
    Neither,
}

/// Where the first packet or greeting in `bytes` may start; their end if none does.
fn piece_start(bytes: &[u8]) -> usize {
    let starts = |at: &usize| {
        let bytes = &bytes[*at..];
        bytes.starts_with(&START) || bytes.starts_with(&GREETING) || GREETING.starts_with(bytes)
    };
    (0..bytes.len()).find(starts).unwrap_or(bytes.len())
}

fn piece_length(bytes: &[u8]) -> Length {
    // One byte may still become either.
    if bytes.len() > 1 && !bytes.starts_with(&START) {
        return Length::Known(GREETING.len());
    }
    let Some(header) = bytes.get(..HEADER) else { return Length::Unknown };
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    if length >= HEADER && sum(header) == 0 { Length::Known(length) } else { Length::Neither }
}

/// Bytes with their checksum have the sum 0.
fn sum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |sum, byte| sum.wrapping_add(*byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::iap2::packet;

    fn read(bytes: &[u8], piece: usize) -> Vec<Piece> {
        let mut reader = PacketReader::default();
        let mut pieces: Vec<_> = bytes.chunks(piece).flat_map(|bytes| reader.push(bytes)).collect();
        pieces.extend(reader.flush());
        pieces
    }

    /// The bytes the pieces were cut from.
    fn joined(pieces: &[Piece]) -> Vec<u8> {
        let bytes = |piece: &Piece| match piece {
            Piece::Packet(packet) => packet.encode(),
            Piece::Greeting => GREETING.to_vec(),
        };
        pieces.iter().flat_map(bytes).collect()
    }

    fn packets(pieces: Vec<Piece>) -> Vec<Packet> {
        let packet = |piece| match piece {
            Piece::Packet(packet) => Some(packet),
            Piece::Greeting => None,
        };
        pieces.into_iter().filter_map(packet).collect()
    }

    #[test]
    fn a_stream_is_cut_into_its_packets_however_it_comes() {
        let sent = [
            &GREETING[..],
            &packet(SYN, 6, 0, 0, &[1, 5]),
            &packet(ACK, 7, 3, 10, &[0; 600]),
            &packet(ACK, 7, 4, 0, &[]),
        ]
        .concat();
        for piece in 1..=sent.len() {
            let pieces = read(&sent, piece);
            assert_eq!(joined(&pieces), sent, "in pieces of {piece}");
            assert_eq!(pieces[0], Piece::Greeting);
            let packets = packets(pieces);
            assert_eq!(packets.len(), 3);
            let Packet { sequence, acknowledged, session, payload, .. } = &packets[1];
            assert_eq!((*sequence, *acknowledged, *session), (7, 3, 10));
            assert_eq!(payload.as_deref(), Some(&[0; 600][..]));
            assert_eq!(packets[2].payload, None);
        }
    }

    #[test]
    fn a_cut_or_broken_packet_doesnt_hide_what_follows() {
        let whole = packet(ACK, 7, 0, 10, &[0; 100]);
        let next = packet(ACK, 8, 0, 10, b"next");
        let mut broken = whole.clone();
        *broken.last_mut().unwrap() ^= 1;
        let cut = (1..whole.len()).map(|cut| whole[..cut].to_vec());
        for damaged in cut.chain([broken]) {
            let sent = [&damaged[..], &GREETING, &next].concat();
            for piece in [1, 7, 512] {
                let pieces = read(&sent, piece);
                let sequences: Vec<_> = packets(pieces).iter().map(|it| it.sequence).collect();
                assert_eq!(sequences, [8], "{} bytes, in pieces of {piece}", damaged.len());
            }
        }
    }

    #[test]
    fn a_pause_ends_the_wait_for_a_packet() {
        let whole = packet(ACK, 7, 0, 10, &[0; 100]);
        let mut reader = PacketReader::default();
        assert!(reader.push(&whole[..HEADER]).is_empty());
        assert!(reader.flush().is_empty());
        assert_eq!(packets(reader.push(&whole)).len(), 1);
    }
}
