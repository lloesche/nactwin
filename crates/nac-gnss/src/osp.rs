//! The framing of SiRF's binary protocol (One Socket Protocol, OSP).
//!
//! A message travels as `A0 A2`, the payload's length (two bytes, big-endian, 15 bits), the
//! payload, its checksum (the sum of the payload's bytes in 15 bits, big-endian) and `B0 B3`.
//! The payload's first byte is the message id (MID); some messages add a sub-id (SID) after it.
//! Fields are big-endian.

/// The bytes that start and end every message.
pub const START: [u8; 2] = [0xa0, 0xa2];
pub const END: [u8; 2] = [0xb0, 0xb3];

/// The longest payload the protocol carries.
pub const MAX_PAYLOAD: usize = 1023;

/// The 15-bit checksum of `payload`.
fn checksum(payload: &[u8]) -> u16 {
    payload.iter().fold(0u16, |sum, &byte| sum.wrapping_add(u16::from(byte))) & 0x7fff
}

/// `payload` framed as a message.
///
/// # Panics
///
/// If the payload is empty or longer than [`MAX_PAYLOAD`]: the messages are this crate's own.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    assert!(
        !payload.is_empty() && payload.len() <= MAX_PAYLOAD,
        "OSP payload of {} bytes",
        payload.len()
    );
    let len = payload.len() as u16;
    let mut message = Vec::with_capacity(payload.len() + 8);
    message.extend_from_slice(&START);
    message.extend_from_slice(&len.to_be_bytes());
    message.extend_from_slice(payload);
    message.extend_from_slice(&checksum(payload).to_be_bytes());
    message.extend_from_slice(&END);
    message
}

/// Finds the messages in a byte stream, skipping what isn't one (noise, a damaged message,
/// text such as NMEA sentences).
#[derive(Debug, Default)]
pub struct Deframer {
    pending: Vec<u8>,
}

impl Deframer {
    /// Adds received bytes; returns the payloads of the messages they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(bytes);
        let mut payloads = Vec::new();
        let mut at = 0;
        loop {
            let Some(start) = find_start(&self.pending[at..]) else {
                // Keep a trailing A0 that may start the next message.
                at = self.pending.len() - usize::from(self.pending.last() == Some(&START[0]));
                break;
            };
            at += start;
            let message = &self.pending[at..];
            if message.len() < 4 {
                break;
            }
            let len = usize::from(u16::from_be_bytes([message[2], message[3]]) & 0x7fff);
            if len == 0 || len > MAX_PAYLOAD {
                at += 1;
                continue;
            }
            let total = len + 8;
            if message.len() < total {
                break;
            }
            let payload = &message[4..4 + len];
            let sum = u16::from_be_bytes([message[4 + len], message[5 + len]]);
            if sum == checksum(payload) && message[6 + len..total] == END {
                payloads.push(payload.to_vec());
                at += total;
            } else {
                at += 1;
            }
        }
        self.pending.drain(..at);
        payloads
    }
}

fn find_start(bytes: &[u8]) -> Option<usize> {
    bytes.windows(2).position(|pair| pair == START)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_framed_with_length_and_checksum() {
        // Poll Software Version, as in SiRF's manuals.
        assert_eq!(
            frame(&[0x84, 0x00]),
            [0xa0, 0xa2, 0x00, 0x02, 0x84, 0x00, 0x00, 0x84, 0xb0, 0xb3]
        );
        let long = frame(&[0xff; 300]);
        assert_eq!(&long[2..4], &[0x01, 0x2c]);
        assert_eq!(&long[304..306], &((300 * 255) as u16 & 0x7fff).to_be_bytes());
    }

    #[test]
    fn messages_are_found_across_reads_and_noise() {
        let mut deframer = Deframer::default();
        let first = frame(&[0x84, 0x00]);
        let second = frame(&[0xa6, 0x00, 0x29, 0x01, 0, 0, 0, 0]);
        let stream = [b"$PSRF100,0,57600,8,1,0*37\r\n\xa0".as_slice(), &first, &second].concat();
        let (head, tail) = stream.split_at(30);
        assert!(deframer.push(head).is_empty());
        assert_eq!(
            deframer.push(tail),
            [vec![0x84, 0x00], vec![0xa6, 0x00, 0x29, 0x01, 0, 0, 0, 0]]
        );
    }

    #[test]
    fn a_damaged_message_is_skipped() {
        let mut deframer = Deframer::default();
        let mut damaged = frame(&[0x84, 0x00]);
        damaged[5] = 0x01;
        let good = frame(&[0x80, 0x01]);
        assert_eq!(deframer.push(&[damaged, good].concat()), [vec![0x80, 0x01]]);
        // A length beyond any message doesn't stall the stream.
        assert_eq!(
            deframer.push(&[&[0xa0, 0xa2, 0x7f, 0xff][..], &frame(&[0x06])].concat()),
            [vec![0x06]]
        );
    }
}
