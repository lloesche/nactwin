//! The audio DSP's channels: how the emulated Dirana3 maps each audio input to its volume and
//! mute, as the firmware's audio driver (`libAvDriverDirana3FW72`) configures it.
//!
//! Each channel selects an input by ID (`CConnection::connectInput` writes either directly to
//! audio register `0x20`, `0x28`, or `0x40`, or via command register `0xAC <dest> <id>` where
//! `<dest>` is `0x00` for navigation, `0x01` for phone, or `0x20`/`0x28`/`0x40` for TDM inputs
//! of the main and secondary channels), has a Y-memory mute word (`0000` muted, `07ff` open),
//! and has one or two Y-memory volume words (12-bit two's-complement fractions in 16-bit cells,
//! where `0x0800` would be 1). The primary and secondary channels split volume in dB across two
//! gain stages (`CVolumeMain`, 26.00 dB headroom); navigation and phone use one stage
//! (`CVolumeNavPho`, 13.84 dB headroom).

/// Audio register holding the primary channel's selected input ID.
pub const SOURCE: u8 = 0x20;
/// Audio command register selecting a channel's input ID (`[dest, id, ...]`).
pub const SELECT_SOURCE: u8 = 0xAC;
/// First tuner's input ID (primary radio).
pub const TUNER: u8 = 0;
/// Primary channel's mute word.
pub const MUTE: u32 = 0x00f4_409b;
/// First tuner's own mute word (GP1, muted during a seek while the primary channel stays open).
const TUNER_MUTE: u32 = 0x00f4_40e2;
/// Primary channel's two volume gain stages.
pub const VOLUME: [u32; 2] = [0x00f4_4084, 0x00f4_4085];
/// Primary channel's front-left and front-right output gain words (`Vol_ChanGainPFL`,
/// `Vol_ChanGainPFR`), lowered during CarPlay spoken directions.
pub const CHANNEL_GAIN: [u32; 2] = [0x00f4_4088, 0x00f4_4089];
/// What the firmware writes to `CHANNEL_GAIN` at boot: 0 dB, read back in the emulated unit.
const CHANNEL_GAIN_BOOT: f32 = 636.0;

/// Linear gain at the unit's maximum volume (30, `+2 dB`) for `CVolumeMain` channels (26.00 dB
/// headroom, shared with `nac-broadcast`'s radio amplifier calibration).
pub const MAIN_REFERENCE: f32 = 0.0630;
/// Linear gain at the unit's maximum volume (`+2 dB`) for `CVolumeNavPho` channels (13.84 dB
/// headroom: `10^((2.0 - 13.84) / 20) = 0.2559`).
const NAV_PHO_REFERENCE: f32 = 0.2559;

/// One DSP channel with volume and mute.
#[derive(Clone, Copy, Debug)]
pub struct ChannelSpec {
    /// Channel source selector (`0x20` primary, `0x28` secondary 1, `0x40` secondary 2,
    /// `0x00` navigation, `0x01` phone).
    pub source: u8,
    /// Y-memory volume words (1 or 2 stages, multiplied together).
    pub volume: &'static [u32],
    /// Y-memory mute word (`0` muted, `0x07ff` open).
    pub mute: u32,
    /// Optional `(input_id, mute_word)` for an input's own mute (GP1 tuner mute).
    pub input_mute: Option<(u8, u32)>,
    /// Optional front-left/right Y-memory channel gain words, averaged and divided by
    /// `CHANNEL_GAIN_BOOT` (both `nac-audio` and `nac-broadcast` apply one scalar gain per
    /// stream, not separate L/R gains; unwritten words default to 1.0, no upper clamp).
    pub channel_gain: Option<[u32; 2]>,
    /// Linear DSP gain that maps to full scale (1.0) on the host.
    pub reference: f32,
}

/// The five Dirana3 channels that carry volume and mute (from `libAvDriverDirana3FW72`).
pub const CHANNELS: [ChannelSpec; 5] = [
    // Primary (`CPriChannel`)
    ChannelSpec {
        source: SOURCE,
        volume: &VOLUME,
        mute: MUTE,
        input_mute: Some((TUNER, TUNER_MUTE)),
        channel_gain: Some(CHANNEL_GAIN),
        reference: MAIN_REFERENCE,
    },
    // Secondary 1 (`CSecChannel`)
    ChannelSpec {
        source: 0x28,
        volume: &[0x00f4_40b6, 0x00f4_40b7],
        mute: 0x00f4_40b8,
        input_mute: None,
        channel_gain: None,
        reference: MAIN_REFERENCE,
    },
    // Secondary 2 (`CSecChannel2`)
    ChannelSpec {
        source: 0x40,
        volume: &[0x00f4_40d7, 0x00f4_40d8],
        mute: 0x00f4_40d9,
        input_mute: None,
        channel_gain: None,
        reference: MAIN_REFERENCE,
    },
    // Navigation (`CNavChannel`, `0xAC` dest `0x00`)
    ChannelSpec {
        source: 0x00,
        volume: &[0x00f4_40bd],
        mute: 0x00f4_40c1,
        input_mute: None,
        channel_gain: None,
        reference: NAV_PHO_REFERENCE,
    },
    // Phone (`CPhoChannel`, `0xAC` dest `0x01`)
    ChannelSpec {
        source: 0x01,
        volume: &[0x00f4_40c2],
        mute: 0x00f4_40c6,
        input_mute: None,
        channel_gain: None,
        reference: NAV_PHO_REFERENCE,
    },
];

/// The six `nac-audio` playback streams, in virtio-sound stream order (0..5), each listing the
/// Dirana3 input IDs routed from that ALSA interface (from `libprodDiranaDomainCfg` +
/// `CConnection::getInputId`).
pub const STREAMS: [&[u8]; 6] = [
    // 0: imxesai,0 (PulseAudio gateway: USB/BT music, web media, ringtone, voice note, ATB)
    &[17],
    // 1: imxesai,1 (CarPlay / Android Auto media, ringtone, AA VR)
    &[17],
    // 2: soundbluetooth,0 (BT/CarPlay/AA calls & Siri on input 24; waiting-mode message on input 20)
    &[24, 20],
    // 3: soundtexttospee,0 (Navigation, Voice Recognition TTS, Text Reader)
    &[16],
    // 4: soundsoundgener,0 (SoundGenerator / AvSoundGen chimes & beeps)
    &[29],
    // 5: imxspdif,0 (CarPlay and Android Auto alternate audio: SRC_DIPO_ALT on S/PDIF)
    &[21],
];

/// State of any DSP channel read from its source selector and Y-memory words.
#[derive(Clone, Copy, Debug)]
struct Channel {
    source: Option<u8>,
    muted: bool,
    gain: f32,
}

impl Channel {
    /// The factor the channel's sound is played at: 0 when muted.
    fn level(&self) -> f32 {
        if self.muted { 0.0 } else { self.gain }
    }
}

/// What the DSP does with the primary channel (the first tuner's way to the speakers).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Primary {
    /// The input feeding it, if the firmware has connected one.
    pub source: Option<u8>,
    /// The channel is muted or its selected input is muted.
    pub muted: bool,
    /// The volume, as a linear factor (1: full).
    pub gain: f32,
}

impl Primary {
    /// The channel after the chip's reset: no source, open, volume stages at zero (silent).
    pub const RESET: Primary = Primary { source: None, muted: false, gain: 0.0 };

    /// The channel as set in the audio register `register` reads and the memories `word`
    /// reads (`None` for what was never written, which counts as the chip's reset state: no
    /// source, mutes open, volume stages at zero so the channel stays silent until both stages
    /// are written).
    pub fn read(register: impl Fn(u8) -> Option<u8>, word: impl Fn(u32) -> Option<i16>) -> Self {
        let ch = read_channel(&CHANNELS[0], register, word);
        Primary { source: ch.source, muted: ch.muted, gain: ch.gain }
    }

    /// The factor the channel's sound is played at: 0 when muted.
    pub fn level(&self) -> f32 {
        if self.muted { 0.0 } else { self.gain }
    }

    /// Whether the first tuner feeds the channel.
    pub fn plays_radio(&self) -> bool {
        self.source == Some(TUNER)
    }

    /// The factor the first tuner's sound reaches the speakers at: the channel's level while
    /// the tuner feeds it, else 0.
    pub fn radio_level(&self) -> f32 {
        if self.plays_radio() { self.level() } else { 0.0 }
    }
}

/// Reads any channel's state from its source selector and Y-memory words.
fn read_channel(
    spec: &ChannelSpec,
    source: impl Fn(u8) -> Option<u8>,
    word: impl Fn(u32) -> Option<i16>,
) -> Channel {
    let selected = source(spec.source);
    let input_muted = spec
        .input_mute
        .is_some_and(|(id, mute_word)| selected == Some(id) && word(mute_word) == Some(0));
    let muted = word(spec.mute) == Some(0) || input_muted;
    let att = spec.channel_gain.map_or(1.0, |words| {
        let factor = |at| word(at).map_or(1.0, |v| (f32::from(v) / CHANNEL_GAIN_BOOT).max(0.0));
        0.5 * (factor(words[0]) + factor(words[1]))
    });
    let gain = spec.volume.iter().map(|&at| word(at).map_or(0.0, fraction)).product::<f32>() * att;
    Channel { source: selected, muted, gain: gain.clamp(0.0, 1.0) }
}

/// Calibrated linear gain (`0.0..=1.0`) for each of the six `nac-audio` playback streams.
///
/// Each stream takes the highest calibrated level among the DSP channels currently selecting one
/// of its inputs (`0.0` when no channel selects it).
pub fn stream_gains(
    source: impl Fn(u8) -> Option<u8>,
    word: impl Fn(u32) -> Option<i16>,
) -> [f32; STREAMS.len()] {
    let channels: [(Option<u8>, f32); CHANNELS.len()] = CHANNELS.map(|spec| {
        let ch = read_channel(&spec, &source, &word);
        let calibrated = (ch.level() / spec.reference).clamp(0.0, 1.0);
        (ch.source, calibrated)
    });
    STREAMS.map(|inputs| {
        channels
            .iter()
            .filter_map(|&(selected, level)| {
                selected.is_some_and(|id| inputs.contains(&id)).then_some(level)
            })
            .fold(0.0_f32, f32::max)
    })
}

/// Converts a linear gain (`0.0..=1.0`) to Q15 (`0..=32768`) for the `nac-audio` driver.
pub fn to_q15(gain: f32) -> u16 {
    (gain.clamp(0.0, 1.0) * 32768.0).round() as u16
}

/// A 12-bit fraction in a 16-bit cell (`07ff` is just below 1).
fn fraction(word: i16) -> f32 {
    f32::from(word) / 2048.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both volume stages at unity (`07ff`), with one extra memory word at `extra`.
    fn unity_with(extra: (u32, i16)) -> impl Fn(u32) -> Option<i16> {
        move |at| {
            if at == extra.0 {
                Some(extra.1)
            } else if VOLUME.contains(&at) {
                Some(0x07ff)
            } else {
                None
            }
        }
    }

    #[test]
    fn reset_and_partial_volume_writes_stay_silent() {
        assert_eq!(Primary::RESET.level(), 0.0);
        assert_eq!(Primary::read(|_| None, |_| None), Primary::RESET);
        // Connecting the tuner before either volume stage is written stays silent.
        assert_eq!(Primary::read(|_| Some(TUNER), |_| None).radio_level(), 0.0);
        // Writing only the first stage or only the second stage stays silent (no blast between writes).
        let first_only = Primary::read(|_| Some(TUNER), |at| (at == VOLUME[0]).then_some(0x007b));
        assert_eq!(first_only.gain, 0.0);
        assert_eq!(first_only.radio_level(), 0.0);
        let second_only = Primary::read(|_| Some(TUNER), |at| (at == VOLUME[1]).then_some(0x007b));
        assert_eq!(second_only.gain, 0.0);
        assert_eq!(second_only.radio_level(), 0.0);
        // Once both stages are written, the channel plays at their product.
        let both = Primary::read(|_| Some(TUNER), |at| VOLUME.contains(&at).then_some(0x007b));
        assert!((both.radio_level() - 0.0036).abs() < 0.0001, "{}", both.radio_level());
    }

    #[test]
    fn the_tuner_can_mute_a_seek_with_the_channel_open() {
        let radio = Primary::read(|_| Some(TUNER), unity_with((TUNER_MUTE, 0)));
        assert_eq!(radio.radio_level(), 0.0);
    }

    #[test]
    fn opening_the_tuner_restores_the_radio() {
        let radio = Primary::read(|_| Some(TUNER), unity_with((TUNER_MUTE, 0x07ff)));
        assert!((radio.radio_level() - 1.0).abs() < 0.002, "{}", radio.radio_level());
    }

    #[test]
    fn the_tuner_cannot_mute_another_input() {
        let other = Primary::read(|_| Some(2), unity_with((TUNER_MUTE, 0)));
        assert!((other.level() - 1.0).abs() < 0.002, "{}", other.level());
    }

    #[test]
    fn mute_and_volume_are_read_from_the_memories() {
        let set = |mute: i16, first: i16, second: i16| {
            Primary::read(
                |register| (register == SOURCE).then_some(3),
                move |at| match at {
                    MUTE => Some(mute),
                    0x00f4_4084 => Some(first),
                    0x00f4_4085 => Some(second),
                    _ => None,
                },
            )
        };
        let open = set(0x07ff, 0x07ff, 0x0400);
        assert_eq!(open.source, Some(3));
        assert!(!open.muted);
        assert!((open.gain - 0.5).abs() < 0.001, "{}", open.gain);
        assert!((open.level() - 0.5).abs() < 0.001);
        let muted = set(0, 0x07ff, 0x07ff);
        assert!(muted.muted);
        assert_eq!(muted.level(), 0.0);
        assert_eq!(set(0x07ff, -0x0400, 0x07ff).gain, 0.0, "nothing below silence");
        assert!(!open.plays_radio(), "input 3 isn't the tuner");
        assert_eq!(open.radio_level(), 0.0);
        let radio = Primary { source: Some(TUNER), ..open };
        assert!(radio.plays_radio());
        assert!((radio.radio_level() - 0.5).abs() < 0.001);
        assert_eq!(Primary { muted: true, ..radio }.radio_level(), 0.0);
    }

    #[test]
    fn each_stream_follows_only_the_channel_selecting_its_input() {
        // Primary -> ESAI (17) at half max (~0.0315 = 0.5 calibrated)
        // Secondary 2 -> SoundGen (29) at max (0.0630 = 1.0 calibrated)
        // Nav -> TTS (16) at max (0.2559 = 1.0 calibrated)
        // Phone -> Bluetooth (24) muted
        // Secondary 1 -> S/PDIF (21) at half max (~0.0315 = 0.5 calibrated)
        let gains = stream_gains(
            |dest| match dest {
                0x20 => Some(17),
                0x28 => Some(21),
                0x40 => Some(29),
                0x00 => Some(16),
                0x01 => Some(24),
                _ => None,
            },
            |at| match at {
                // Primary: (512/2048) * (258/2048) = 0.0315 -> 0.5 calibrated
                0x00f4_4084 => Some(512),
                0x00f4_4085 => Some(258),
                0x00f4_409b => Some(0x07ff),
                // Secondary 1: (512/2048) * (258/2048) = 0.0315 -> 0.5 calibrated
                0x00f4_40b6 => Some(512),
                0x00f4_40b7 => Some(258),
                0x00f4_40b8 => Some(0x07ff),
                // Secondary 2: (512/2048) * (516/2048) = 0.0630 -> 1.0 calibrated
                0x00f4_40d7 => Some(512),
                0x00f4_40d8 => Some(516),
                0x00f4_40d9 => Some(0x07ff),
                // Nav: 524/2048 = 0.25586 -> ~1.0 calibrated
                0x00f4_40bd => Some(524),
                0x00f4_40c1 => Some(0x07ff),
                // Phone: full volume, but muted
                0x00f4_40c2 => Some(524),
                0x00f4_40c6 => Some(0),
                _ => None,
            },
        );
        assert!((gains[0] - 0.5).abs() < 0.01, "imxesai,0: {}", gains[0]);
        assert!((gains[1] - 0.5).abs() < 0.01, "imxesai,1: {}", gains[1]);
        assert_eq!(gains[2], 0.0, "soundbluetooth,0 muted");
        assert!((gains[3] - 1.0).abs() < 0.01, "soundtexttospee,0: {}", gains[3]);
        assert!((gains[4] - 1.0).abs() < 0.01, "soundsoundgener,0: {}", gains[4]);
        assert!((gains[5] - 0.5).abs() < 0.01, "imxspdif,0: {}", gains[5]);

        assert_eq!(to_q15(0.0), 0);
        assert_eq!(to_q15(0.5), 16384);
        assert_eq!(to_q15(1.0), 32768);
        assert_eq!(to_q15(1.5), 32768);
    }

    #[test]
    fn primary_channel_gain_ducks_radio_and_main_streams_without_touching_secondary() {
        let primary_with = |fl: Option<i16>, fr: Option<i16>| {
            Primary::read(
                |reg| (reg == SOURCE).then_some(TUNER),
                move |at| match at {
                    0x00f4_4084 => Some(512),
                    0x00f4_4085 => Some(258), // product = 0.03149 (~half max)
                    MUTE => Some(0x07ff),
                    a if a == CHANNEL_GAIN[0] => fl,
                    a if a == CHANNEL_GAIN[1] => fr,
                    _ => None,
                },
            )
        };
        let base = primary_with(None, None).radio_level();
        let boot = primary_with(Some(636), Some(636)).radio_level();
        assert!((boot - base).abs() < 1e-6, "boot 636 is unity: {boot} vs {base}");

        let ducked = primary_with(Some(40), Some(40)).radio_level();
        assert!((ducked / base - 40.0 / 636.0).abs() < 1e-4, "duck 40/636: {}", ducked / base);

        let mid_write = primary_with(Some(40), Some(636)).radio_level();
        let expected_mid = 0.5 * (40.0 / 636.0 + 1.0);
        assert!(
            (mid_write / base - expected_mid).abs() < 1e-4,
            "partial write averages L/R: {}",
            mid_write / base
        );

        let restored = primary_with(Some(800), Some(800)).radio_level();
        assert!(
            (restored / base - 800.0 / 636.0).abs() < 1e-4,
            "restore 800/636 (+2 dB, no upper clamp): {}",
            restored / base
        );

        assert_eq!(primary_with(Some(0), Some(0)).radio_level(), 0.0);
        assert_eq!(primary_with(Some(-40), Some(-40)).radio_level(), 0.0);

        // Stream gains: Primary ducks on imxesai,0/1 while Secondary 1 (imxspdif,0) stays full,
        // and full volume (vol 30) with restored 800 clamps cleanly to 1.0 (no clipping).
        let sources = |dest| match dest {
            0x20 => Some(17),
            0x28 => Some(21),
            _ => None,
        };
        let ducked_streams = stream_gains(sources, |at| match at {
            0x00f4_4084 => Some(512),
            0x00f4_4085 => Some(258),
            MUTE => Some(0x07ff),
            a if a == CHANNEL_GAIN[0] || a == CHANNEL_GAIN[1] => Some(40),
            0x00f4_40b6 => Some(512),
            0x00f4_40b7 => Some(258),
            0x00f4_40b8 => Some(0x07ff),
            _ => None,
        });
        assert!((ducked_streams[0] - 0.5 * (40.0 / 636.0)).abs() < 0.002);
        assert!((ducked_streams[1] - 0.5 * (40.0 / 636.0)).abs() < 0.002);
        assert!((ducked_streams[5] - 0.5).abs() < 0.01, "imxspdif,0 must not duck");

        let full_restored = stream_gains(sources, |at| match at {
            0x00f4_4084 => Some(512),
            0x00f4_4085 => Some(516), // vol 30: product = 0.0630
            MUTE => Some(0x07ff),
            a if a == CHANNEL_GAIN[0] || a == CHANNEL_GAIN[1] => Some(800),
            _ => None,
        });
        assert_eq!(full_restored[0], 1.0);
        assert_eq!(to_q15(full_restored[0]), 32768);
    }
}
