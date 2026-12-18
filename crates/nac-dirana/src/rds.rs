//! RDS: the data a station sends with its FM signal, as groups of four 16-bit blocks.
//!
//! A station's programme service name (PS, eight characters) goes out in groups of type 0A,
//! two characters each; its radio text (up to 64 characters) in groups of type 2A, four
//! characters each. Block A of every group is the station's programme identification (PI);
//! block B starts with the group type and carries the programme type (PTY) and the segment
//! address. [`Transmitter`] sends them in turn, as a station does: the whole name, then a part
//! of the text.

/// One group: blocks A, B, C and D.
pub type Group = [u16; 4];

/// Group types (block B's top four bits; version A, bit 11 clear).
const GROUP_0A: u16 = 0 << 12;
const GROUP_2A: u16 = 2 << 12;
/// Block C of a 0A group without alternative frequencies: "no AF" and the filler code.
const NO_ALTERNATIVE_FREQUENCIES: u16 = (224 << 8) | 205;
/// The radio text's end, where it is shorter than 64 characters.
const TEXT_END: u8 = 0x0d;
/// Radio text segments sent after each programme service name.
const TEXT_SEGMENTS_PER_ROUND: usize = 4;

/// What a station sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Programme {
    pub pi: u16,
    /// The programme type (0–31).
    pub pty: u8,
    /// The programme service name, padded with spaces to eight characters.
    pub ps: [u8; 8],
    /// The radio text, at most 64 characters.
    pub text: Vec<u8>,
}

impl Programme {
    /// A programme with the name `ps` (cut or padded to eight characters) and the text `text`
    /// (cut to 64 characters).
    pub fn new(pi: u16, pty: u8, ps: &str, text: &str) -> Self {
        let mut name = [b' '; 8];
        for (slot, byte) in name.iter_mut().zip(ps.bytes()) {
            *slot = byte;
        }
        let text = text.bytes().take(64).collect();
        Programme { pi, pty: pty & 0x1f, ps: name, text }
    }

    /// Block B's common part: the group type, the programme type.
    fn block_b(&self, group_type: u16) -> u16 {
        group_type | u16::from(self.pty) << 5
    }

    /// The 0A group carrying name segment `segment` (0–3).
    fn name_group(&self, segment: usize) -> Group {
        // Music, not speech (M/S = 1); no traffic announcement; decoder identification 0.
        let b = self.block_b(GROUP_0A) | 1 << 3 | segment as u16;
        let chars = [self.ps[2 * segment], self.ps[2 * segment + 1]];
        [self.pi, b, NO_ALTERNATIVE_FREQUENCIES, u16::from_be_bytes(chars)]
    }

    /// The text's segments: four characters each, the last one ending the text if it is short.
    fn text_segments(&self) -> usize {
        if self.text.len() >= 64 { 16 } else { self.text.len() / 4 + 1 }
    }

    /// The 2A group carrying text segment `segment` (0–15).
    fn text_group(&self, segment: usize) -> Group {
        let char_at = |i: usize| match i.cmp(&self.text.len()) {
            std::cmp::Ordering::Less => self.text[i],
            std::cmp::Ordering::Equal => TEXT_END,
            std::cmp::Ordering::Greater => b' ',
        };
        let chars: Vec<u8> = (4 * segment..4 * segment + 4).map(char_at).collect();
        // Text A/B flag 0: the text never changes.
        let b = self.block_b(GROUP_2A) | segment as u16;
        [
            self.pi,
            b,
            u16::from_be_bytes([chars[0], chars[1]]),
            u16::from_be_bytes([chars[2], chars[3]]),
        ]
    }
}

/// Sends a programme's groups in a cycle: the four name groups, then a few text segments.
#[derive(Clone, Debug)]
pub struct Transmitter {
    programme: Programme,
    /// Where in the cycle: name segments are 0–3, text segments follow.
    step: usize,
    /// The next text segment.
    text_segment: usize,
}

impl Transmitter {
    pub fn new(programme: Programme) -> Self {
        Transmitter { programme, step: 0, text_segment: 0 }
    }

    pub fn programme(&self) -> &Programme {
        &self.programme
    }

    /// The next group on air.
    pub fn next_group(&mut self) -> Group {
        let text = !self.programme.text.is_empty();
        let group = if self.step < 4 {
            self.programme.name_group(self.step)
        } else {
            let group = self.programme.text_group(self.text_segment);
            self.text_segment = (self.text_segment + 1) % self.programme.text_segments();
            group
        };
        let round = if text { 4 + TEXT_SEGMENTS_PER_ROUND } else { 4 };
        self.step = (self.step + 1) % round;
        group
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes groups as a receiver does: the name and the text by segment.
    fn receive(groups: &[Group]) -> (String, String) {
        let mut ps = [b'?'; 8];
        let mut text = [b'?'; 64];
        for &[_, b, c, d] in groups {
            match b >> 11 {
                0b00000 => {
                    let segment = usize::from(b & 3);
                    ps[2 * segment..2 * segment + 2].copy_from_slice(&d.to_be_bytes());
                }
                0b00100 => {
                    let segment = usize::from(b & 15);
                    text[4 * segment..4 * segment + 2].copy_from_slice(&c.to_be_bytes());
                    text[4 * segment + 2..4 * segment + 4].copy_from_slice(&d.to_be_bytes());
                }
                other => panic!("group type {other:05b}"),
            }
        }
        let end = text.iter().position(|&byte| byte == TEXT_END).unwrap_or(64);
        (String::from_utf8_lossy(&ps).into(), String::from_utf8_lossy(&text[..end]).into())
    }

    #[test]
    fn the_name_and_the_text_go_out_in_turn() {
        let programme = Programme::new(0xf201, 10, "TWIN FM", "Hello from the twin");
        let mut transmitter = Transmitter::new(programme);
        let groups: Vec<Group> = (0..40).map(|_| transmitter.next_group()).collect();
        assert!(groups.iter().all(|group| group[0] == 0xf201));
        assert!(groups.iter().all(|group| (group[1] >> 5) & 0x1f == 10), "the programme type");
        assert_eq!(receive(&groups), ("TWIN FM ".into(), "Hello from the twin".into()));
        // the name first, in order
        assert_eq!(groups[..4].iter().map(|group| group[1] & 3).collect::<Vec<_>>(), [0, 1, 2, 3]);
    }

    #[test]
    fn a_long_text_fills_all_sixteen_segments() {
        let text = "x".repeat(80);
        let programme = Programme::new(1, 0, "LONG", &text);
        assert_eq!(programme.text.len(), 64);
        assert_eq!(programme.text_segments(), 16);
        assert_eq!(programme.text_group(15)[3], u16::from_be_bytes(*b"xx"));
    }

    #[test]
    fn a_station_without_text_sends_its_name_only() {
        let mut transmitter = Transmitter::new(Programme::new(2, 0, "NAME", ""));
        assert!((0..12).map(|_| transmitter.next_group()).all(|group| group[1] >> 11 == 0));
    }
}
