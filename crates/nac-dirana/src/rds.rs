//! RDS: the data a station sends with its FM signal, as groups of four 16-bit blocks.
//!
//! A station's programme service name (PS, eight characters) goes out in groups of type 0A,
//! two characters each, whose block C carries its list of alternative frequencies (AF, method
//! A: the count first, then the frequencies two a block); its radio text (up to 64 characters)
//! in groups of type 2A, four characters each. Block A of every group is the station's
//! programme identification (PI); block B starts with the group type and carries the
//! programme type (PTY) and the segment address. [`Transmitter`] sends them in turn, as a
//! station does: the whole name, then a part of the text.

/// One group: blocks A, B, C and D.
pub type Group = [u16; 4];

/// Group types (block B's top four bits; version A, bit 11 clear).
const GROUP_0A: u16 = 0 << 12;
const GROUP_2A: u16 = 2 << 12;
/// AF codes: "no AF exists", the filler, and the count of a list (224 + n).
const NO_AF: u8 = 224;
const AF_FILLER: u8 = 205;
const AF_COUNT_BASE: u8 = 224;
/// The longest AF list method A carries.
pub const MAX_AF: usize = 25;
/// The FM frequencies AF codes 1 to 204 name: 87.6 to 107.9 MHz in 100 kHz steps (kHz).
const AF_BASE_KHZ: u32 = 87_500;
const AF_STEP_KHZ: u32 = 100;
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
    /// The alternative frequencies of the same programme (kHz, FM), at most [`MAX_AF`].
    pub af: Vec<u32>,
}

impl Programme {
    /// A programme with the name `ps` (cut or padded to eight characters) and the text `text`
    /// (cut to 64 characters), without alternative frequencies.
    pub fn new(pi: u16, pty: u8, ps: &str, text: &str) -> Self {
        let mut name = [b' '; 8];
        for (slot, byte) in name.iter_mut().zip(ps.bytes()) {
            *slot = byte;
        }
        let text = text.bytes().take(64).collect();
        Programme { pi, pty: pty & 0x1f, ps: name, text, af: Vec::new() }
    }

    /// The same, with the alternative frequencies `af` (kHz): those RDS can name (87.6 to
    /// 107.9 MHz on the 100 kHz raster), the first [`MAX_AF`] of them.
    pub fn with_af(mut self, af: impl IntoIterator<Item = u32>) -> Self {
        self.af = af.into_iter().filter(|&khz| af_code(khz).is_some()).take(MAX_AF).collect();
        self
    }

    /// Block B's common part: the group type, the programme type.
    fn block_b(&self, group_type: u16) -> u16 {
        group_type | u16::from(self.pty) << 5
    }

    /// The 0A group carrying name segment `segment` (0–3) and AF block `af` (`af_blocks`).
    fn name_group(&self, segment: usize, af: u16) -> Group {
        // Music, not speech (M/S = 1); no traffic announcement; decoder identification 0.
        let b = self.block_b(GROUP_0A) | 1 << 3 | segment as u16;
        let chars = [self.ps[2 * segment], self.ps[2 * segment + 1]];
        [self.pi, b, af, u16::from_be_bytes(chars)]
    }

    /// The AF list as 0A groups' blocks C, method A: the count and the first frequency, then
    /// two frequencies a block, the last padded with the filler; "no AF" without a list.
    fn af_blocks(&self) -> Vec<u16> {
        let mut codes: Vec<u8> = self.af.iter().filter_map(|&khz| af_code(khz)).collect();
        if codes.is_empty() {
            return vec![u16::from_be_bytes([NO_AF, AF_FILLER])];
        }
        codes.insert(0, AF_COUNT_BASE + codes.len() as u8);
        if codes.len() % 2 == 1 {
            codes.push(AF_FILLER);
        }
        codes.chunks(2).map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect()
    }

    /// The text's segments: four characters each, the last one ending the text if it is short.
    fn text_segments(&self) -> usize {
        if self.text.len() >= 64 { 16 } else { self.text.len() / 4 + 1 }
    }

    /// The 2A group carrying text segment `segment` (0–15), with text A/B flag `ab`.
    fn text_group(&self, segment: usize, ab: bool) -> Group {
        let char_at = |i: usize| match i.cmp(&self.text.len()) {
            std::cmp::Ordering::Less => self.text[i],
            std::cmp::Ordering::Equal => TEXT_END,
            std::cmp::Ordering::Greater => b' ',
        };
        let chars: Vec<u8> = (4 * segment..4 * segment + 4).map(char_at).collect();
        let b = self.block_b(GROUP_2A) | u16::from(ab) << 4 | segment as u16;
        [
            self.pi,
            b,
            u16::from_be_bytes([chars[0], chars[1]]),
            u16::from_be_bytes([chars[2], chars[3]]),
        ]
    }
}

/// The AF code of an FM frequency (kHz), if RDS can name it.
fn af_code(khz: u32) -> Option<u8> {
    let steps = khz.checked_sub(AF_BASE_KHZ)?;
    let code = steps / AF_STEP_KHZ;
    (steps % AF_STEP_KHZ == 0 && (1..=204).contains(&code)).then_some(code as u8)
}

/// Sends a programme's groups in a cycle: the four name groups (each with the next block of
/// the AF list), then a few text segments.
#[derive(Clone, Debug)]
pub struct Transmitter {
    programme: Programme,
    af: Vec<u16>,
    /// Where in the cycle: name segments are 0–3, text segments follow.
    step: usize,
    /// The next text segment and AF block.
    text_segment: usize,
    af_block: usize,
    /// The text A/B flag: it changes whenever the text does, telling receivers to clear it.
    text_ab: bool,
}

impl Transmitter {
    pub fn new(programme: Programme) -> Self {
        let af = programme.af_blocks();
        Transmitter { programme, af, step: 0, text_segment: 0, af_block: 0, text_ab: false }
    }

    pub fn programme(&self) -> &Programme {
        &self.programme
    }

    /// The station goes on with `programme` (the same station, with a new text or AF list):
    /// a new text starts from its first segment, with the A/B flag turned.
    pub fn update(&mut self, programme: Programme) {
        if programme.text != self.programme.text {
            self.text_ab = !self.text_ab;
            self.text_segment = 0;
        }
        if programme.af != self.programme.af {
            self.af = programme.af_blocks();
            self.af_block = 0;
        }
        self.programme = programme;
    }

    /// The next group on air.
    pub fn next_group(&mut self) -> Group {
        let text = !self.programme.text.is_empty();
        let group = if self.step < 4 {
            let af = self.af[self.af_block];
            self.af_block = (self.af_block + 1) % self.af.len();
            self.programme.name_group(self.step, af)
        } else {
            let group = self.programme.text_group(self.text_segment, self.text_ab);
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

    /// What a receiver decodes from groups: the name, the text and the AF list.
    struct Received {
        ps: String,
        text: String,
        af: Vec<u32>,
    }

    fn receive(groups: &[Group]) -> Received {
        let mut ps = [b'?'; 8];
        let mut text = [b'?'; 64];
        let mut af_codes = Vec::new();
        for &[_, b, c, d] in groups {
            match b >> 11 {
                0b00000 => {
                    let segment = usize::from(b & 3);
                    ps[2 * segment..2 * segment + 2].copy_from_slice(&d.to_be_bytes());
                    af_codes.extend(c.to_be_bytes());
                }
                0b00100 => {
                    let segment = usize::from(b & 15);
                    text[4 * segment..4 * segment + 2].copy_from_slice(&c.to_be_bytes());
                    text[4 * segment + 2..4 * segment + 4].copy_from_slice(&d.to_be_bytes());
                }
                other => panic!("group type {other:05b}"),
            }
        }
        // the list from its count on, as long as the count says
        let start = af_codes.iter().position(|&code| code > AF_COUNT_BASE);
        let af = start.map_or_else(Vec::new, |start| {
            let count = usize::from(af_codes[start] - AF_COUNT_BASE);
            let codes = af_codes[start + 1..].iter().take(count);
            codes.map(|&code| AF_BASE_KHZ + u32::from(code) * AF_STEP_KHZ).collect()
        });
        let end = text.iter().position(|&byte| byte == TEXT_END).unwrap_or(64);
        Received {
            ps: String::from_utf8_lossy(&ps).into(),
            text: String::from_utf8_lossy(&text[..end]).into(),
            af,
        }
    }

    #[test]
    fn the_name_and_the_text_go_out_in_turn() {
        let programme = Programme::new(0xf201, 10, "TWIN FM", "Hello from the twin");
        let mut transmitter = Transmitter::new(programme);
        let groups: Vec<Group> = (0..40).map(|_| transmitter.next_group()).collect();
        assert!(groups.iter().all(|group| group[0] == 0xf201));
        assert!(groups.iter().all(|group| (group[1] >> 5) & 0x1f == 10), "the programme type");
        let received = receive(&groups);
        assert_eq!(
            (received.ps.as_str(), received.text.as_str()),
            ("TWIN FM ", "Hello from the twin")
        );
        assert!(received.af.is_empty());
        assert!(groups.iter().filter(|g| g[1] >> 11 == 0).all(|g| g[2] == 0xe0cd), "no AF");
        // the name first, in order
        assert_eq!(groups[..4].iter().map(|group| group[1] & 3).collect::<Vec<_>>(), [0, 1, 2, 3]);
    }

    #[test]
    fn the_af_list_goes_out_with_the_name() {
        let af = [89_500, 92_300, 99_200, 107_950, 87_500, 88_700];
        let programme = Programme::new(0xd451, 0, "NDR 90,3", "").with_af(af);
        assert_eq!(programme.af, [89_500, 92_300, 99_200, 88_700], "off the raster or band");
        let mut transmitter = Transmitter::new(programme);
        let groups: Vec<Group> = (0..8).map(|_| transmitter.next_group()).collect();
        // the count (224 + 4) and the first, then pairs; the last padded
        assert_eq!(groups[0][2], u16::from_be_bytes([228, 20]));
        assert_eq!(groups[2][2], u16::from_be_bytes([12, AF_FILLER]));
        assert_eq!(groups[3][2], groups[0][2], "and round again");
        assert_eq!(receive(&groups).af, [89_500, 92_300, 99_200, 88_700]);
        let long = Programme::new(1, 0, "MANY", "").with_af((0..40).map(|i| 88_000 + i * 100));
        assert_eq!(long.af.len(), MAX_AF);
    }

    #[test]
    fn a_new_text_turns_the_ab_flag_and_starts_over() {
        let programme = Programme::new(2, 0, "NAME", "first text");
        let mut transmitter = Transmitter::new(programme.clone());
        let ab = |group: Group| group[1] >> 4 & 1;
        let first: Vec<Group> = (0..16).map(|_| transmitter.next_group()).collect();
        assert!(first.iter().filter(|g| g[1] >> 11 == 0b00100).all(|&g| ab(g) == 0));
        transmitter.update(Programme { text: b"second".to_vec(), ..programme.clone() });
        let second: Vec<Group> = (0..16).map(|_| transmitter.next_group()).collect();
        let texts: Vec<Group> = second.into_iter().filter(|g| g[1] >> 11 == 0b00100).collect();
        assert!(texts.iter().all(|&g| ab(g) == 1));
        assert_eq!(texts[0][1] & 15, 0, "from the first segment");
        assert_eq!(receive(&texts).text, "second");
        // the same text again changes nothing
        transmitter.update(Programme { text: b"second".to_vec(), ..programme });
        assert_eq!(ab(transmitter.programme().text_group(0, transmitter.text_ab)), 1);
    }

    #[test]
    fn a_long_text_fills_all_sixteen_segments() {
        let text = "x".repeat(80);
        let programme = Programme::new(1, 0, "LONG", &text);
        assert_eq!(programme.text.len(), 64);
        assert_eq!(programme.text_segments(), 16);
        assert_eq!(programme.text_group(15, false)[3], u16::from_be_bytes(*b"xx"));
    }

    #[test]
    fn a_station_without_text_sends_its_name_only() {
        let mut transmitter = Transmitter::new(Programme::new(2, 0, "NAME", ""));
        assert!((0..12).map(|_| transmitter.next_group()).all(|group| group[1] >> 11 == 0));
    }
}
