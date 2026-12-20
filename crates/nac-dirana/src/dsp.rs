//! The audio DSP's primary channel: the way of the first tuner's sound to the speakers, as far
//! as the emulator follows it.
//!
//! The firmware's audio driver (`libAvDriverDirana3FW72`, its `CPriChannel`) sets the channel
//! in the DSP's memories, which the emulated chip keeps as written ([`crate::chip`]):
//!
//! | Y word | What | Values |
//! |---|---|---|
//! | `f4409b` | the channel's mute | `0000` muted, `07ff` open (the driver ramps between them over a time set in X `f40056`/`f40057`) |
//! | `f440e2` | the first tuner's mute | `0000` muted, `07ff` open |
//! | `f44084`, `f44085` | the main volume, two gain stages | each a linear factor, 12-bit fraction: `07ff` is 1; the volume in dB is split over both (`CVolumeMain::getCoef`) |
//!
//! The DSP's words are 12-bit two's complement fractions in 16-bit cells: 0x800 would be 1.
//!
//! Which input feeds the channel the driver sets in an audio register (`CConnection::connectInput`
//! writes the input's ID, from `CConnection::getInputId`, to register `20` for the primary
//! channel, `28` and `40` for the secondary ones).

/// The audio register holding the primary channel's source: an input's ID.
pub const SOURCE: u8 = 0x20;
/// The first tuner's input ID: `getInputId` gives 0 for the driver's input 1, the project's
/// first input (the primary radio). At boot the channel starts on input 2 (what the driver
/// gives inputs it has no ID for) until the audio manager connects the radio to it.
pub const TUNER: u8 = 0;
/// The channel's mute.
pub const MUTE: u32 = 0x00f4_409b;
/// The radio mutes its own path during a seek, leaving the primary channel open.
const TUNER_MUTE: u32 = 0x00f4_40e2;
/// The main volume's two gain stages.
pub const VOLUME: [u32; 2] = [0x00f4_4084, 0x00f4_4085];

/// What the DSP does with the primary channel.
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
        let source = register(SOURCE);
        let muted = word(MUTE) == Some(0) || (source == Some(TUNER) && word(TUNER_MUTE) == Some(0));
        let gain = VOLUME.iter().map(|&at| word(at).map_or(0.0, fraction)).product::<f32>();
        Primary { source, muted, gain: gain.clamp(0.0, 1.0) }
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
}
