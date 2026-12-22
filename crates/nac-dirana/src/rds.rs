//! RDS: the data a station sends with its FM signal, as groups of four 16-bit blocks.
//!
//! A station's programme service name (PS, eight characters) goes out in groups of type 0A,
//! two characters each, whose block C carries its list of alternative frequencies (AF, method
//! A: the count first, then the frequencies two a block); its radio text (up to 64 characters)
//! in groups of type 2A, four characters each. Block A of every group is the station's
//! programme identification (PI); block B starts with the group type and carries the
//! programme type (PTY) and the segment address. [`Transmitter`] interleaves them at standard
//! broadcast proportions (IEC 62106 / EN 50067 for 0A and 2A; ISO 14819-1 for 3A application
//! information and paired 8A ALERT-C traffic messages).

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
/// The four two-character segments of a programme service name.
const NAME_SEGMENTS: usize = 4;
/// What one slot in a station's group schedule sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Name,
    Text,
    System,
    Traffic,
}
/// Group mix without traffic (11.4 groups/s total): 75% 0A (~8.6/s, above EN 50067 Table 4 /
/// IEC 62106's nominal 4/s PS rate) and 25% 2A (~2.9/s, near IEC 62106's 0.2 full 64-character
/// RadioText messages/s).
const NO_TRAFFIC: &[Slot] = &[Slot::Name, Slot::Name, Slot::Name, Slot::Text];
/// Group mix with ALERT-C traffic (16 groups, ~1.40 s): 62.5% 0A (~7.1/s, above IEC 62106's
/// 4/s nominal PS rate), 12.5% 2A (~1.4/s, about half the IEC 62106 text rate to make room for
/// traffic), 12.5% 3A (~1.4/s, alternating the two ISO 14819-1 system variants every 8 groups /
/// ~700 ms so a scanning tuner catches 3A within its dwell window), and 12.5% 8A (~1.4/s, sent
/// in consecutive pairs so receivers can confirm the message). Each cycle carries the next of
/// the station's messages, so more of them only take longer to come round.
#[rustfmt::skip]
const WITH_TRAFFIC: &[Slot] = &[
    Slot::Name,   Slot::Name, Slot::Name,    Slot::Name,
    Slot::System, Slot::Text, Slot::Name,    Slot::Name,
    Slot::Name,   Slot::Name, Slot::Name,    Slot::Text,
    Slot::System, Slot::Name, Slot::Traffic, Slot::Traffic,
];
/// RDS 3A announces the open data application carried on 8A.
const GROUP_3A: u16 = (3 << 12) | (8 << 1);
/// RDS 8A single-group message with duration code 0: no duration given, so that a receiver soon
/// forgets a message it no longer hears.
const GROUP_8A: u16 = (8 << 12) | (1 << 3);
/// ALERT-C application identifier from the RDS ODA register.
const ALERT_C: u16 = 0xcd46;
/// German location table number.
const LTN: u16 = 1;
/// Regional coverage in ISO 14819-1.
const REGIONAL: u16 = 2;
/// Public service identifier chosen for the emulator.
const SID: u16 = 0;
/// ISO 14819-1 gap code 0 (three groups).
const GAP: u16 = 0;
/// The two 3A block C variants in basic mode (ISO 14819-1).
const SYSTEM: [u16; 2] = [(LTN << 6) | REGIONAL, (1 << 14) | (GAP << 12) | (SID << 6)];

/// Direction of travel along the location table's chain of points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Travel follows the next-point links.
    Positive,
    /// Travel follows the previous-point links.
    Negative,
}

/// One ALERT-C traffic message for the German location table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Traffic {
    /// The event code from ISO 14819-2 (11 bits).
    pub(crate) event: u16,
    /// The point at the downstream end of the affected road.
    pub(crate) location: u16,
    /// The number of steps back to the other end (3 bits).
    pub(crate) extent: u8,
    /// The affected traffic's direction.
    pub(crate) direction: Direction,
}

impl Traffic {
    /// Checks the fields of a single-group ALERT-C message.
    pub const fn new(
        event: u16,
        location: u16,
        extent: u8,
        direction: Direction,
    ) -> Result<Self, &'static str> {
        if event == 0 || event > 2047 {
            return Err("traffic event must be 1 to 2047");
        }
        if location == 0 {
            return Err("traffic location must be 1 to 65535");
        }
        if extent > 7 {
            return Err("traffic extent must be 0 to 7");
        }
        Ok(Self { event, location, extent, direction })
    }
}

/// What a station sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Programme {
    pub pi: u16,
    /// The programme type (0–31).
    pub pty: u8,
    /// Traffic programme flag: the station carries spoken traffic announcements.
    pub tp: bool,
    /// The programme service name, padded with spaces to eight characters.
    pub ps: [u8; 8],
    /// The radio text, at most 64 characters.
    pub text: Vec<u8>,
    /// The alternative frequencies of the same programme (kHz, FM), at most [`MAX_AF`].
    pub af: Vec<u32>,
    /// The traffic messages repeated in turn alongside the name and text.
    pub traffic: Vec<Traffic>,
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
        Programme {
            pi,
            pty: pty & 0x1f,
            tp: false,
            ps: name,
            text,
            af: Vec::new(),
            traffic: Vec::new(),
        }
    }

    /// The same, with the alternative frequencies `af` (kHz): those RDS can name (87.6 to
    /// 107.9 MHz on the 100 kHz raster), the first [`MAX_AF`] of them.
    pub fn with_af(mut self, af: impl IntoIterator<Item = u32>) -> Self {
        self.af = af.into_iter().filter(|&khz| af_code(khz).is_some()).take(MAX_AF).collect();
        self
    }

    /// Block B's group type, traffic programme flag and programme type.
    fn block_b(&self, group_type: u16) -> u16 {
        group_type | u16::from(self.tp) << 10 | u16::from(self.pty) << 5
    }

    /// Single-group ALERT-C message, without a diversion recommended.
    fn traffic_group(&self, traffic: Traffic) -> Group {
        // The sign points from the downstream end back to the start, against travel.
        let details = u16::from(traffic.direction == Direction::Positive) << 14
            | u16::from(traffic.extent) << 11
            | traffic.event;
        [self.pi, self.block_b(GROUP_8A), details, traffic.location]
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

/// Sends a programme's groups following IEC 62106 / EN 50067 (PS/AF on 0A, RadioText on 2A)
/// and ISO 14819-1 (ODA system information on 3A, paired ALERT-C messages on 8A) repetition
/// proportions.
#[derive(Clone, Debug)]
pub struct Transmitter {
    programme: Programme,
    af: Vec<u16>,
    /// Position in the active group schedule ([`NO_TRAFFIC`] or [`WITH_TRAFFIC`]).
    step: usize,
    /// The next PS segment (0–3), text segment and AF block.
    name_segment: usize,
    text_segment: usize,
    af_block: usize,
    /// The traffic message this cycle carries.
    message: usize,
    /// Which of the two 3A system variants (`SYSTEM[0]` or `SYSTEM[1]`) goes out next.
    system_variant: bool,
    /// The text A/B flag: it changes whenever the text does, telling receivers to clear it.
    text_ab: bool,
}

impl Transmitter {
    pub fn new(programme: Programme) -> Self {
        let af = programme.af_blocks();
        Transmitter {
            programme,
            af,
            step: 0,
            name_segment: 0,
            text_segment: 0,
            af_block: 0,
            message: 0,
            system_variant: false,
            text_ab: false,
        }
    }

    pub fn programme(&self) -> &Programme {
        &self.programme
    }

    /// The station goes on with `programme` (the same station with updated text, AF or traffic):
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
        if programme.traffic != self.programme.traffic {
            // a message goes out as a pair, never as half of one
            self.step = 0;
            self.message = 0;
        }
        self.programme = programme;
    }

    fn schedule(&self) -> &'static [Slot] {
        if self.programme.traffic.is_empty() { NO_TRAFFIC } else { WITH_TRAFFIC }
    }

    /// The next group on air.
    pub fn next_group(&mut self) -> Group {
        let schedule = self.schedule();
        let slot = schedule[self.step];
        self.step = (self.step + 1) % schedule.len();
        match slot {
            Slot::System => {
                let info = SYSTEM[usize::from(self.system_variant)];
                self.system_variant = !self.system_variant;
                [self.programme.pi, self.programme.block_b(GROUP_3A), info, ALERT_C]
            }
            Slot::Traffic => {
                let group = self.programme.traffic_group(self.programme.traffic[self.message]);
                if self.step == 0 {
                    self.message = (self.message + 1) % self.programme.traffic.len();
                }
                group
            }
            Slot::Text if !self.programme.text.is_empty() => {
                let group = self.programme.text_group(self.text_segment, self.text_ab);
                self.text_segment = (self.text_segment + 1) % self.programme.text_segments();
                group
            }
            Slot::Name | Slot::Text => self.next_name(),
        }
    }

    fn next_name(&mut self) -> Group {
        let segment = self.name_segment;
        self.name_segment = (self.name_segment + 1) % NAME_SEGMENTS;
        let af = self.af[self.af_block];
        self.af_block = (self.af_block + 1) % self.af.len();
        self.programme.name_group(segment, af)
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
    fn traffic_mix_alternates_system_variants_and_pairs_messages() {
        let mut programme = Programme::new(0xd123, 10, "ROAD", "Driving");
        programme.traffic = vec![Traffic::new(401, 42, 2, Direction::Positive).unwrap()];
        let mut transmitter = Transmitter::new(programme);
        let groups: Vec<_> = (0..32).map(|_| transmitter.next_group()).collect();
        assert!(groups.iter().all(|group| group[0] == 0xd123));
        // Over two 16-group cycles: 20x 0A (62.5%), 4x 2A (12.5%), 4x 3A (12.5%), 4x 8A (12.5%).
        let count = |kind: u16| groups.iter().filter(|g| g[1] >> 11 == kind).count();
        assert_eq!(count(0b00000), 20);
        assert_eq!(count(0b00100), 4);
        assert_eq!(count(0b00110), 4);
        assert_eq!(count(0b10000), 4);
        // Both 3A system variants alternate every 8 groups (~700 ms); paired 8A groups end each cycle.
        assert_eq!(groups[4], [0xd123, 0x3150, 0x0042, 0xcd46]);
        assert_eq!(groups[12], [0xd123, 0x3150, 0x4000, 0xcd46]);
        assert_eq!(groups[20], groups[4]);
        assert_eq!(groups[28], groups[12]);
        let system_positions: Vec<usize> = groups
            .iter()
            .enumerate()
            .filter_map(|(i, g)| (g[1] >> 11 == 0b00110).then_some(i))
            .collect();
        assert!(
            system_positions.windows(2).all(|w| w[1] - w[0] <= 8),
            "3A interval must stay within 8 groups (~701 ms): {system_positions:?}"
        );
        assert_eq!(groups[14], [0xd123, 0x8148, 0x5191, 42]);
        assert_eq!(groups[15], groups[14]);
        assert_eq!(groups[30..32], groups[14..16]);
        // PS segments cycle 0..4 continuously across the TMC burst and cycle wrap.
        let segments: Vec<u16> =
            groups.iter().filter(|g| g[1] >> 11 == 0).map(|g| g[1] & 3).collect();
        let expected: Vec<u16> = (0..20).map(|i| (i % 4) as u16).collect();
        assert_eq!(segments, expected);
    }

    #[test]
    fn messages_take_turns_in_pairs() {
        let mut programme = Programme::new(0xd123, 0, "ROAD", "Driving");
        let message = |at| Traffic::new(108, at, 1, Direction::Negative).unwrap();
        programme.traffic = [7, 8, 9].map(message).to_vec();
        let mut transmitter = Transmitter::new(programme);
        let groups: Vec<_> = (0..4 * 16).map(|_| transmitter.next_group()).collect();
        let on_air: Vec<u16> =
            groups.iter().filter(|g| g[1] >> 11 == 0b10000).map(|g| g[3]).collect();
        assert_eq!(on_air, [7, 7, 8, 8, 9, 9, 7, 7]);
        let names = groups.iter().filter(|g| g[1] >> 11 == 0).count();
        assert_eq!(names, 4 * 10, "more messages take nothing from the name");
    }

    #[test]
    fn traffic_without_text_uses_text_slots_for_name() {
        let mut programme = Programme::new(0xd123, 10, "ROAD", "");
        programme.traffic = vec![Traffic::new(401, 42, 2, Direction::Positive).unwrap()];
        let mut transmitter = Transmitter::new(programme);
        let groups: Vec<_> = (0..16).map(|_| transmitter.next_group()).collect();
        let count = |kind: u16| groups.iter().filter(|g| g[1] >> 11 == kind).count();
        assert_eq!(count(0b00000), 12);
        assert_eq!(count(0b00100), 0);
        assert_eq!(count(0b00110), 2);
        assert_eq!(count(0b10000), 2);
    }

    #[test]
    fn spoken_announcements_do_not_require_a_traffic_message() {
        let mut programme = Programme::new(0xd123, 0, "ROAD", "");
        programme.tp = true;
        assert_eq!(Transmitter::new(programme).next_group()[1], 0x0408);
    }

    #[test]
    fn the_name_and_the_text_follow_standard_group_mix() {
        let programme = Programme::new(0xf201, 10, "TWIN FM", "Hello from the twin");
        let mut transmitter = Transmitter::new(programme);
        let groups: Vec<Group> = (0..40).map(|_| transmitter.next_group()).collect();
        assert!(groups.iter().all(|group| group[0] == 0xf201));
        assert!(groups.iter().all(|group| (group[1] >> 5) & 0x1f == 10), "the programme type");
        // Without traffic: 75% 0A (30/40) and 25% 2A (10/40).
        let names: Vec<Group> = groups.iter().copied().filter(|g| g[1] >> 11 == 0).collect();
        let texts: Vec<Group> = groups.iter().copied().filter(|g| g[1] >> 11 == 0b00100).collect();
        assert_eq!(names.len(), 30);
        assert_eq!(texts.len(), 10);
        let received = receive(&groups);
        assert_eq!(
            (received.ps.as_str(), received.text.as_str()),
            ("TWIN FM ", "Hello from the twin")
        );
        assert!(received.af.is_empty());
        assert!(names.iter().all(|g| g[2] == 0xe0cd), "no AF");
        // PS segments advance in order 0, 1, 2, 3 across 0A groups.
        assert_eq!(
            names[..8].iter().map(|group| group[1] & 3).collect::<Vec<_>>(),
            [0, 1, 2, 3, 0, 1, 2, 3]
        );
    }

    #[test]
    fn updating_traffic_resets_schedule_and_keeps_messages_paired() {
        let base = Programme::new(0xd123, 0, "ROAD", "Text");
        let msg_a = Traffic::new(401, 42, 2, Direction::Positive).unwrap();
        let msg_b = Traffic::new(402, 99, 1, Direction::Negative).unwrap();
        let mut with_a = base.clone();
        with_a.traffic = vec![msg_a];
        let mut with_b = base.clone();
        with_b.traffic = vec![msg_b];

        // Replacing traffic mid-pair (at step == 15, after the first 8A of msg_a) must restart
        // the schedule so msg_b goes out as a full pair, never a lone unpaired 8A.
        let mut transmitter = Transmitter::new(with_a.clone());
        let before: Vec<Group> = (0..15).map(|_| transmitter.next_group()).collect();
        assert_eq!(before[14][1] >> 11, 0b10000);
        transmitter.update(with_b);
        let replaced: Vec<Group> = (0..16).map(|_| transmitter.next_group()).collect();
        assert_eq!(replaced[0][1] >> 11, 0b00000, "restarted at slot 0, not lone 8A");
        assert_eq!(replaced[14][3], 99);
        assert_eq!(replaced[15], replaced[14], "new traffic message goes out paired");

        // Dropping traffic restores the 75% 0A / 25% 2A schedule without panicking.
        for _ in 0..15 {
            transmitter.next_group();
        }
        transmitter.update(base);
        let without: Vec<Group> = (0..8).map(|_| transmitter.next_group()).collect();
        assert_eq!(without.iter().filter(|g| g[1] >> 11 == 0b00000).count(), 6);
        assert_eq!(without.iter().filter(|g| g[1] >> 11 == 0b00100).count(), 2);

        // Turning traffic back on resumes 3A and paired 8A.
        transmitter.update(with_a);
        let resumed: Vec<Group> = (0..16).map(|_| transmitter.next_group()).collect();
        assert_eq!(resumed[4][1] >> 11, 0b00110);
        assert_eq!(resumed[12][1] >> 11, 0b00110);
        assert_eq!(resumed[14][3], 42);
        assert_eq!(resumed[15], resumed[14]);
    }

    #[test]
    fn clearing_and_restoring_text_toggles_2a_cleanly() {
        let mut programme = Programme::new(2, 0, "NAME", "hello");
        let mut transmitter = Transmitter::new(programme.clone());
        let first: Vec<Group> = (0..8).map(|_| transmitter.next_group()).collect();
        assert!(first.iter().any(|g| g[1] >> 11 == 0b00100));

        programme.text.clear();
        transmitter.update(programme.clone());
        let cleared: Vec<Group> = (0..8).map(|_| transmitter.next_group()).collect();
        assert!(cleared.iter().all(|g| g[1] >> 11 == 0b00000));

        programme.text = b"back".to_vec();
        transmitter.update(programme);
        let restored: Vec<Group> = (0..8).map(|_| transmitter.next_group()).collect();
        let texts: Vec<Group> = restored.into_iter().filter(|g| g[1] >> 11 == 0b00100).collect();
        assert_eq!(texts.len(), 2);
        assert_eq!(texts[0][1] & 15, 0, "starts from segment 0");
        assert_eq!(texts[0][1] >> 4 & 1, 0, "A/B toggled twice (0 -> 1 -> 0)");
        assert_eq!(receive(&texts).text, "back");
    }

    #[test]
    fn af_blocks_advance_on_0a_only_when_interleaved_with_text() {
        let af = [89_500, 92_300, 99_200, 88_700];
        let programme = Programme::new(0xd451, 0, "NDR 90,3", "Now playing").with_af(af);
        let mut transmitter = Transmitter::new(programme);
        let groups: Vec<Group> = (0..12).map(|_| transmitter.next_group()).collect();
        let names: Vec<Group> = groups.iter().copied().filter(|g| g[1] >> 11 == 0b00000).collect();
        assert_eq!(names.len(), 9);
        assert_eq!(names[0][2], u16::from_be_bytes([228, 20]));
        assert_eq!(names[2][2], u16::from_be_bytes([12, AF_FILLER]));
        assert_eq!(names[3][2], names[0][2], "AF wraps after 3 blocks with none skipped by 2A");
        assert_eq!(receive(&groups).af, af);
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
