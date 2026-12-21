//! The key channel (5): panel keys, steering-wheel buttons and rotary encoders.
//!
//! The VUC reads the keys (the panel's over LVDS, the steering wheel's over CAN) and reports
//! each event as a frame on the key channel. `ntw.ko` fans every key-channel frame out to three
//! devices: `/dev/vuc_key` for the HMI master (`CommandReader` in `libHMIMasterLib`),
//! `/dev/vuc_key2` for the audio system adapter (volume, mute, standby), and `/dev/vuc_key3`,
//! which stock firmware leaves unopened. The HMI and audio adapter both take `/dev/input/keys0`
//! instead where that exists; the emulated unit has none. Neither writes to the channel.
//!
//! | Frame | Meaning |
//! |---|---|
//! | `05 01 <key> <press>` | a key event: the key's HNet code ([`Key`]) and the kind of press ([`Press`]) |
//! | `05 02 <rotary> <steps>` | a rotary encoder ([`Rotary`]) turned by `steps` (signed; positive is clockwise, louder) |
//!
//! The VUC classifies presses itself on a 50 ms OSEK scan alarm: the HMI and the audio adapter
//! only match the press type, they time nothing. While a key is held, the VUC emits live
//! maintained/repeat/while-held events ([`Press::Maintained`], [`Press::Repeat`],
//! [`Press::LongWhileHeld`], [`Press::VeryLongWhileHeld`], [`Press::VeryVeryLongWhileHeld`]);
//! on release it emits the classified press duration ([`Press::VeryShort`], [`Press::Short`],
//! [`Press::Long`], [`Press::VeryLong`], [`Press::VeryVeryLong`], [`Press::LongAll`],
//! [`Press::Release`], [`Press::MaintainedRelease`]). Pressing [`Key::WheelVolumeUp`] and
//! [`Key::WheelVolumeDown`] within [`SIMULTANEOUS_WINDOW`] synthesizes [`Key::WheelMute`].

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The key channel.
pub const CHANNEL: u8 = 0x05;

/// Message type of a key event.
const TYPE_KEY: u8 = 1;
/// Message type of a rotary encoder's turn.
const TYPE_ROTARY: u8 = 2;

/// Window for simultaneous multi-key presses (`PRESS_TYPE_SMP`) and the `Vol+`/`Vol−` mute combo
/// (2 ticks of the real VUC's 50 ms scan alarm).
pub const SIMULTANEOUS_WINDOW: Duration = Duration::from_millis(100);
/// Maintained-press threshold (`PRESS_TYPE_MP`), speed-up repeat window (`PRESS_TYPE_SUP`),
/// very-short upper bound (`PRESS_TYPE_VSP`), maintained-release minimum (`PRESS_TYPE_MPR`), and
/// initial auto-repeat delay (12 ticks × 50 ms).
pub const MAINTAINED_PRESS: Duration = Duration::from_millis(600);
/// Auto-repeat cadence (`PRESS_TYPE_RP`) while a key stays held past [`MAINTAINED_PRESS`]
/// (3 ticks × 50 ms).
pub const REPEAT_INTERVAL: Duration = Duration::from_millis(150);
/// Long-press threshold (`PRESS_TYPE_LPW` while held, `PRESS_TYPE_LP` on release; 40 ticks × 50 ms).
pub const LONG_PRESS: Duration = Duration::from_millis(2_000);
/// Very-long-press threshold (`PRESS_TYPE_VLPW` while held, `PRESS_TYPE_VLP` on release;
/// 80 ticks × 50 ms).
pub const VERY_LONG_PRESS: Duration = Duration::from_millis(4_000);
/// Very-very-long-press threshold (`PRESS_TYPE_VVLPW` while held, `PRESS_TYPE_VVLP` on release;
/// 160 ticks × 50 ms).
pub const VERY_VERY_LONG_PRESS: Duration = Duration::from_millis(8_000);

/// Defines [`Key`] with each key's HNet code (the firmware's `EHnetFlux`) and its name in the
/// link protocol.
macro_rules! keys {
    ($($(#[$doc:meta])* $key:ident = $code:literal, $name:literal;)*) => {
        /// A key the VUC reports, by its HNet code.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Key {
            $($(#[$doc])* $key,)*
        }

        impl Key {
            pub const ALL: &[Key] = &[$(Key::$key,)*];

            /// The key's HNet code, byte 2 of its frames.
            pub const fn code(self) -> u8 {
                match self {
                    $(Key::$key => $code,)*
                }
            }

            /// The key's name in the link protocol (see [`crate::protocol`]).
            pub const fn name(self) -> &'static str {
                match self {
                    $(Key::$key => $name,)*
                }
            }
        }
    };
}

keys! {
    /// Panel: climate.
    Climate = 0x00, "climate";
    /// Panel: navigation.
    Navigation = 0x01, "navigation";
    /// Panel: driving aids.
    Drive = 0x02, "drive";
    /// Panel: media.
    Media = 0x03, "media";
    /// Panel: connected services.
    Web = 0x04, "web";
    /// Panel: settings.
    Settings = 0x05, "settings";
    /// Panel: phone.
    Phone = 0x06, "phone";
    Microphone = 0x07, "microphone";
    Mode = 0x08, "mode";
    Source = 0x09, "source";
    /// Steering wheel: seek up, next.
    WheelSeekUp = 0x0a, "wheel-seek-up";
    /// Steering wheel: seek down, previous.
    WheelSeekDown = 0x0b, "wheel-seek-down";
    WheelVolumeUp = 0x0c, "wheel-volume-up";
    WheelVolumeDown = 0x0d, "wheel-volume-down";
    WheelSourcePhone = 0x0e, "wheel-source-phone";
    /// Steering wheel: the LIST button.
    WheelList = 0x0f, "wheel-list";
    /// Steering wheel: pushing the audio wheel.
    WheelAudioOk = 0x10, "wheel-audio-ok";
    WheelSource = 0x11, "wheel-source";
    /// Steering wheel: pushing the menu wheel.
    WheelMenuOk = 0x12, "wheel-menu-ok";
    WheelBack = 0x13, "wheel-back";
    WheelMode = 0x14, "wheel-mode";
    /// The left stalk's button.
    LeftStalk = 0x15, "left-stalk";
    WheelPhone = 0x16, "wheel-phone";
    WheelPushMode = 0x17, "wheel-push-mode";
    /// The right stalk's button.
    RightStalk = 0x18, "right-stalk";
    CityPark = 0x19, "city-park";
    Memory = 0x1a, "memory";
    WheelMute = 0x1b, "wheel-mute";
    ModeSource = 0x1c, "mode-source";
    /// Pushing the volume knob: standby (or mute).
    Standby = 0x1d, "standby";
    /// Steering wheel: voice recognition.
    WheelVoice = 0x1e, "wheel-voice";
    Eject = 0x1f, "eject";
    MultiDrive = 0x20, "multidrive";
    ClimateOptions = 0x22, "climate-options";
    /// Screen off.
    Dark = 0x23, "dark";
    /// Panel: the menu (home).
    Menu = 0x24, "menu";
    ListMinus = 0x25, "list-minus";
    ListPlus = 0x26, "list-plus";
    ListPhone = 0x27, "list-phone";
    ListConfirm = 0x28, "list-confirm";
    SourceMute = 0x29, "source-mute";
    MassageDriver = 0x2a, "massage-driver";
    MassagePassenger = 0x2b, "massage-passenger";
}

impl Key {
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|key| key.name() == name)
    }
}

/// The kind of press in a key event (the firmware's `MyEnum::EPressType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// Key down (`PRESS_TYPE_P`, `0x00`).
    Press,
    /// Same key pressed again within [`MAINTAINED_PRESS`] (`PRESS_TYPE_SUP`, `0x01`).
    SpeedUp,
    /// Key still held at [`MAINTAINED_PRESS`] (`PRESS_TYPE_MP`, `0x02`).
    Maintained,
    /// Auto-repeat every [`REPEAT_INTERVAL`] while held from [`MAINTAINED_PRESS`]
    /// (`PRESS_TYPE_RP`, `0x03`).
    Repeat,
    /// Released before [`LONG_PRESS`] (`PRESS_TYPE_SP`, `0x05`).
    Short,
    /// Released in `[LONG_PRESS, VERY_LONG_PRESS)` (`PRESS_TYPE_LP`, `0x06`).
    Long,
    /// Released in `[VERY_LONG_PRESS, VERY_VERY_LONG_PRESS)` (`PRESS_TYPE_VLP`, `0x07`).
    VeryLong,
    /// Released at or past [`VERY_VERY_LONG_PRESS`] (`PRESS_TYPE_VVLP`, `0x08`).
    VeryVeryLong,
    /// Always terminates a press sequence on release (`0x09`).
    Release,
    /// Another key went down within [`SIMULTANEOUS_WINDOW`] (`PRESS_TYPE_SMP`, `0x0a`).
    Simultaneous,
    /// Released at or past [`MAINTAINED_PRESS`] (`PRESS_TYPE_MPR`, `0x0b`).
    MaintainedRelease,
    /// Released at or past [`LONG_PRESS`] (`PRESS_TYPE_LPALL`, `0x0c`).
    LongAll,
    /// Live while held at [`LONG_PRESS`] (`PRESS_TYPE_LPW`, `0x0d`).
    LongWhileHeld,
    /// Live while held at [`VERY_LONG_PRESS`] (`PRESS_TYPE_VLPW`, `0x0e`).
    VeryLongWhileHeld,
    /// Live while held at [`VERY_VERY_LONG_PRESS`] (`PRESS_TYPE_VVLPW`, `0x0f`).
    VeryVeryLongWhileHeld,
    /// Released before [`MAINTAINED_PRESS`] (`PRESS_TYPE_VSP`, `0x10`).
    VeryShort,
}

impl Press {
    /// Byte 3 of a key frame.
    pub const fn code(self) -> u8 {
        match self {
            Press::Press => 0x00,
            Press::SpeedUp => 0x01,
            Press::Maintained => 0x02,
            Press::Repeat => 0x03,
            Press::Short => 0x05,
            Press::Long => 0x06,
            Press::VeryLong => 0x07,
            Press::VeryVeryLong => 0x08,
            Press::Release => 0x09,
            Press::Simultaneous => 0x0a,
            Press::MaintainedRelease => 0x0b,
            Press::LongAll => 0x0c,
            Press::LongWhileHeld => 0x0d,
            Press::VeryLongWhileHeld => 0x0e,
            Press::VeryVeryLongWhileHeld => 0x0f,
            Press::VeryShort => 0x10,
        }
    }
}

/// A classified key event emitted by [`Keypad`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: Key,
    pub press: Press,
}

impl KeyEvent {
    pub const fn new(key: Key, press: Press) -> Self {
        Self { key, press }
    }

    /// Encodes this event as a `05 01 <key> <press>` frame.
    pub fn frame(self) -> Vec<u8> {
        key_frame(self.key, self.press)
    }
}

/// A rotary encoder, by its index (its HNet code is `0x30 + index`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotary {
    /// The panel's volume knob.
    Volume,
    /// Steering wheel: the audio thumbwheel.
    WheelAudio,
    /// Steering wheel: the menu thumbwheel.
    WheelMenu,
    /// Steering wheel: the volume thumbwheel.
    WheelVolume,
}

impl Rotary {
    pub const ALL: [Rotary; 4] =
        [Rotary::Volume, Rotary::WheelAudio, Rotary::WheelMenu, Rotary::WheelVolume];

    /// Byte 2 of a rotary frame.
    pub const fn index(self) -> u8 {
        match self {
            Rotary::Volume => 0,
            Rotary::WheelAudio => 1,
            Rotary::WheelMenu => 2,
            Rotary::WheelVolume => 3,
        }
    }

    /// The encoder's name in the link protocol.
    pub const fn name(self) -> &'static str {
        match self {
            Rotary::Volume => "volume",
            Rotary::WheelAudio => "wheel-audio",
            Rotary::WheelMenu => "wheel-menu",
            Rotary::WheelVolume => "wheel-volume",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|rotary| rotary.name() == name)
    }
}

/// The frame of a key event.
pub fn key_frame(key: Key, press: Press) -> Vec<u8> {
    vec![CHANNEL, TYPE_KEY, key.code(), press.code()]
}

/// The frames of a turn by `steps`: one per 127 steps, the most a frame carries.
pub fn rotary_frames(rotary: Rotary, steps: i32) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut left = steps;
    while left != 0 {
        let step = left.clamp(-127, 127);
        left -= step;
        frames.push(vec![CHANNEL, TYPE_ROTARY, rotary.index(), step as i8 as u8]);
    }
    frames
}

/// The keys held down, turning raw down/up edges into the classified [`KeyEvent`]s the real VUC
/// emits on its 50 ms scan alarm.
#[derive(Debug, Default)]
pub struct Keypad {
    held: BTreeMap<Key, Held>,
    /// Most recent down per key (for `PRESS_TYPE_SUP`); bounded by `Key::ALL.len()`.
    last_key_press: BTreeMap<Key, Instant>,
    /// Active or draining `WheelVolumeUp` + `WheelVolumeDown` → `WheelMute` chord state.
    volume_chord: Option<VolumeChord>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoldStage {
    Down,
    Maintained,
    Long,
    VeryLong,
    VeryVeryLong,
}

impl HoldStage {
    /// Next live threshold `(offset from press, emitted press, next stage)`.
    const fn next(self) -> Option<(Duration, Press, Self)> {
        match self {
            HoldStage::Down => Some((MAINTAINED_PRESS, Press::Maintained, HoldStage::Maintained)),
            HoldStage::Maintained => Some((LONG_PRESS, Press::LongWhileHeld, HoldStage::Long)),
            HoldStage::Long => {
                Some((VERY_LONG_PRESS, Press::VeryLongWhileHeld, HoldStage::VeryLong))
            }
            HoldStage::VeryLong => {
                Some((VERY_VERY_LONG_PRESS, Press::VeryVeryLongWhileHeld, HoldStage::VeryVeryLong))
            }
            HoldStage::VeryVeryLong => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Held {
    since: Instant,
    stage: HoldStage,
    next_repeat: Instant,
}

impl Held {
    fn new(now: Instant) -> Self {
        Self { since: now, stage: HoldStage::Down, next_repeat: now + MAINTAINED_PRESS }
    }

    fn deadline(&self) -> Instant {
        match self.stage.next() {
            Some((offset, _, _)) => (self.since + offset).min(self.next_repeat),
            None => self.next_repeat,
        }
    }
}

/// One side of the steering-wheel volume rocker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VolumeKey {
    Up,
    Down,
}

impl VolumeKey {
    fn from_key(key: Key) -> Option<Self> {
        match key {
            Key::WheelVolumeUp => Some(Self::Up),
            Key::WheelVolumeDown => Some(Self::Down),
            _ => None,
        }
    }

    const fn partner(self) -> Key {
        match self {
            Self::Up => Key::WheelVolumeDown,
            Self::Down => Key::WheelVolumeUp,
        }
    }

    const fn other(self) -> Self {
        match self {
            Self::Up => Self::Down,
            Self::Down => Self::Up,
        }
    }
}

/// Tracks the two steering-wheel volume rocker keys when pressed together within
/// [`SIMULTANEOUS_WINDOW`] to synthesize [`Key::WheelMute`].
///
/// Every variant represents a reachable non-empty set of absorbed rocker keys (zero impossible
/// states).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VolumeChord {
    /// Both rockers are held, driving synthesized `Key::WheelMute`.
    Active,
    /// `Key::WheelMute` already ended; absorb the one remaining held rocker's release.
    Draining(VolumeKey),
    /// `Key::WheelMute` ended externally while both rockers were still held.
    DrainingBoth,
}

impl VolumeChord {
    fn is_down(self, rocker: VolumeKey) -> bool {
        match self {
            Self::Active | Self::DrainingBoth => true,
            Self::Draining(remaining) => remaining == rocker,
        }
    }
}

impl Keypad {
    /// `key` went down (`down == true`) or up at `now`: returns the classified events to send.
    pub fn switch(&mut self, key: Key, down: bool, now: Instant) -> Vec<KeyEvent> {
        if down { self.key_down(key, now) } else { self.key_up(key, now) }
    }

    /// Lets go of every held key at `now` using its elapsed hold duration (e.g. when the host
    /// disconnects mid-hold), and resets cross-press history so a new host starts clean.
    pub fn release_all(&mut self, now: Instant) -> Vec<KeyEvent> {
        self.volume_chord = None;
        self.last_key_press.clear();
        let mut events = Vec::new();
        for (key, held) in std::mem::take(&mut self.held) {
            push_release(key, held, now, &mut events);
        }
        events
    }

    /// When [`timer`](Self::timer) next wants to be called across all held keys.
    pub fn deadline(&self) -> Option<Instant> {
        self.held.values().map(Held::deadline).min()
    }

    /// Advances all held keys to `now`, emitting live while-held thresholds and repeats.
    pub fn timer(&mut self, now: Instant) -> Vec<KeyEvent> {
        let mut events = Vec::new();
        for (&key, held) in &mut self.held {
            advance_held(key, held, now, &mut events);
        }
        events
    }

    fn key_down(&mut self, key: Key, now: Instant) -> Vec<KeyEvent> {
        if VolumeKey::from_key(key)
            .is_some_and(|rocker| self.volume_chord.is_some_and(|chord| chord.is_down(rocker)))
            || self.held.contains_key(&key)
        {
            return Vec::new();
        }
        if let Some(rocker) = VolumeKey::from_key(key)
            && !self.held.contains_key(&Key::WheelMute)
            && let Some(&partner_held) = self.held.get(&rocker.partner())
            && now.saturating_duration_since(partner_held.since) < SIMULTANEOUS_WINDOW
        {
            let partner = rocker.partner();
            self.held.remove(&partner);
            self.last_key_press.remove(&partner);
            self.volume_chord = Some(VolumeChord::Active);
            let mut events = vec![KeyEvent::new(partner, Press::Release)];
            self.start_key(Key::WheelMute, now, &mut events);
            return events;
        }
        let mut events = Vec::new();
        self.start_key(key, now, &mut events);
        events
    }

    fn key_up(&mut self, key: Key, now: Instant) -> Vec<KeyEvent> {
        if let Some(chord) = self.volume_chord {
            if let Some(rocker) = VolumeKey::from_key(key) {
                match chord {
                    VolumeChord::Active => {
                        self.volume_chord = Some(VolumeChord::Draining(rocker.other()));
                        return self.release_key(Key::WheelMute, now);
                    }
                    VolumeChord::DrainingBoth => {
                        self.volume_chord = Some(VolumeChord::Draining(rocker.other()));
                        return Vec::new();
                    }
                    VolumeChord::Draining(remaining) if remaining == rocker => {
                        self.volume_chord = None;
                        return Vec::new();
                    }
                    VolumeChord::Draining(_) => {}
                }
            } else if key == Key::WheelMute && chord == VolumeChord::Active {
                self.volume_chord = Some(VolumeChord::DrainingBoth);
            }
        }
        self.release_key(key, now)
    }

    fn release_key(&mut self, key: Key, now: Instant) -> Vec<KeyEvent> {
        let Some(held) = self.held.remove(&key) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        push_release(key, held, now, &mut events);
        events
    }

    fn start_key(&mut self, key: Key, now: Instant, events: &mut Vec<KeyEvent>) {
        if self.held.contains_key(&key) {
            return;
        }
        let simultaneous = self.held.iter().any(|(&other, held)| {
            other != key && now.saturating_duration_since(held.since) < SIMULTANEOUS_WINDOW
        });
        let speed_up = self
            .last_key_press
            .get(&key)
            .is_some_and(|&at| now.saturating_duration_since(at) < MAINTAINED_PRESS);
        self.last_key_press.insert(key, now);
        self.held.insert(key, Held::new(now));
        events.push(KeyEvent::new(key, Press::Press));
        if simultaneous {
            events.push(KeyEvent::new(key, Press::Simultaneous));
        }
        if speed_up {
            events.push(KeyEvent::new(key, Press::SpeedUp));
        }
    }
}

fn advance_held(key: Key, held: &mut Held, now: Instant, events: &mut Vec<KeyEvent>) {
    let mut repeated = false;
    while let Some((offset, press, next_stage)) = held.stage.next() {
        let stage_at = held.since + offset;
        if now < stage_at {
            break;
        }
        // Emit at most one repeat before a crossed stage when catching up over a clock jump.
        if !repeated && held.next_repeat < stage_at {
            events.push(KeyEvent::new(key, Press::Repeat));
            repeated = true;
        }
        held.stage = next_stage;
        events.push(KeyEvent::new(key, press));
    }
    if now >= held.next_repeat {
        if !repeated {
            events.push(KeyEvent::new(key, Press::Repeat));
        }
        held.next_repeat = next_repeat_after(held.since, now);
    }
}

/// First repeat slot (`since + MAINTAINED_PRESS + k * REPEAT_INTERVAL`) strictly after `now`.
fn next_repeat_after(since: Instant, now: Instant) -> Instant {
    let first = since + MAINTAINED_PRESS;
    let rem = now.saturating_duration_since(first).as_nanos() % REPEAT_INTERVAL.as_nanos();
    now + Duration::from_nanos((REPEAT_INTERVAL.as_nanos() - rem) as u64)
}

fn push_release(key: Key, held: Held, now: Instant, events: &mut Vec<KeyEvent>) {
    let elapsed = now.saturating_duration_since(held.since);
    if elapsed < MAINTAINED_PRESS {
        events.push(KeyEvent::new(key, Press::VeryShort));
        events.push(KeyEvent::new(key, Press::Short));
        events.push(KeyEvent::new(key, Press::Release));
    } else if elapsed < LONG_PRESS {
        events.push(KeyEvent::new(key, Press::Short));
        events.push(KeyEvent::new(key, Press::Release));
        events.push(KeyEvent::new(key, Press::MaintainedRelease));
    } else {
        let long_kind = if elapsed < VERY_LONG_PRESS {
            Press::Long
        } else if elapsed < VERY_VERY_LONG_PRESS {
            Press::VeryLong
        } else {
            Press::VeryVeryLong
        };
        events.push(KeyEvent::new(key, long_kind));
        events.push(KeyEvent::new(key, Press::LongAll));
        events.push(KeyEvent::new(key, Press::Release));
        events.push(KeyEvent::new(key, Press::MaintainedRelease));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(key: Key, press: Press) -> KeyEvent {
        KeyEvent::new(key, press)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn keys_have_unique_codes_and_names() {
        let codes: Vec<_> = Key::ALL.iter().map(|key| key.code()).collect();
        assert!(codes.windows(2).all(|pair| pair[0] < pair[1]), "listed in code order, each once");
        for &key in Key::ALL {
            assert_eq!(Key::from_name(key.name()), Some(key));
        }
        assert_eq!(Key::WheelMute.code(), 0x1b);
        assert_eq!(Key::from_name("louder"), None);
    }

    #[test]
    fn press_wire_codes_match_firmware_enum() {
        let cases = [
            (Press::Press, 0x00),
            (Press::SpeedUp, 0x01),
            (Press::Maintained, 0x02),
            (Press::Repeat, 0x03),
            (Press::Short, 0x05),
            (Press::Long, 0x06),
            (Press::VeryLong, 0x07),
            (Press::VeryVeryLong, 0x08),
            (Press::Release, 0x09),
            (Press::Simultaneous, 0x0a),
            (Press::MaintainedRelease, 0x0b),
            (Press::LongAll, 0x0c),
            (Press::LongWhileHeld, 0x0d),
            (Press::VeryLongWhileHeld, 0x0e),
            (Press::VeryVeryLongWhileHeld, 0x0f),
            (Press::VeryShort, 0x10),
        ];
        for (press, code) in cases {
            assert_eq!(press.code(), code, "{press:?}");
        }
    }

    #[test]
    fn frames_carry_the_key_and_the_press() {
        assert_eq!(key_frame(Key::WheelVolumeUp, Press::Press), [0x05, 0x01, 0x0c, 0x00]);
        assert_eq!(key_frame(Key::Standby, Press::Short), [0x05, 0x01, 0x1d, 0x05]);
        assert_eq!(ev(Key::Media, Press::VeryLong).frame(), [0x05, 0x01, 0x03, 0x07]);
        assert_eq!(ev(Key::Source, Press::VeryVeryLong).frame(), [0x05, 0x01, 0x09, 0x08]);
        assert_eq!(rotary_frames(Rotary::Volume, -2), [[0x05, 0x02, 0x00, 0xfe]]);
        assert_eq!(rotary_frames(Rotary::WheelVolume, 3), [[0x05, 0x02, 0x03, 0x03]]);
        assert_eq!(rotary_frames(Rotary::Volume, 200).len(), 2);
        assert!(rotary_frames(Rotary::Volume, 0).is_empty());
        for rotary in Rotary::ALL {
            assert_eq!(Rotary::from_name(rotary.name()), Some(rotary));
        }
    }

    #[test]
    fn very_short_and_maintained_boundaries_at_600_ms() {
        let mut keypad = Keypad::default();
        let t0 = Instant::now();

        assert_eq!(keypad.switch(Key::Media, true, t0), [ev(Key::Media, Press::Press)]);
        assert!(keypad.switch(Key::Media, true, t0).is_empty(), "duplicate down ignored");
        assert_eq!(keypad.deadline(), Some(t0 + MAINTAINED_PRESS));
        assert!(keypad.timer(t0 + MAINTAINED_PRESS - ms(1)).is_empty());
        assert_eq!(
            keypad.switch(Key::Media, false, t0 + MAINTAINED_PRESS - ms(1)),
            [
                ev(Key::Media, Press::VeryShort),
                ev(Key::Media, Press::Short),
                ev(Key::Media, Press::Release),
            ]
        );
        assert_eq!(keypad.deadline(), None);
        assert!(keypad.switch(Key::Media, false, t0 + ms(700)).is_empty(), "unmatched up ignored");

        // Fresh press past SUP window (>= 600 ms after t0), held exactly 600 ms.
        let t1 = t0 + ms(1_000);
        assert_eq!(keypad.switch(Key::Media, true, t1), [ev(Key::Media, Press::Press)]);
        assert_eq!(
            keypad.timer(t1 + MAINTAINED_PRESS),
            [ev(Key::Media, Press::Maintained), ev(Key::Media, Press::Repeat)]
        );
        assert_eq!(keypad.deadline(), Some(t1 + MAINTAINED_PRESS + REPEAT_INTERVAL));
        assert!(keypad.timer(t1 + MAINTAINED_PRESS + REPEAT_INTERVAL - ms(1)).is_empty());
        assert_eq!(
            keypad.timer(t1 + MAINTAINED_PRESS + REPEAT_INTERVAL),
            [ev(Key::Media, Press::Repeat)]
        );
        assert_eq!(
            keypad.switch(Key::Media, false, t1 + LONG_PRESS - ms(1)),
            [
                ev(Key::Media, Press::Short),
                ev(Key::Media, Press::Release),
                ev(Key::Media, Press::MaintainedRelease),
            ]
        );
    }

    #[test]
    fn long_very_long_and_very_very_long_exact_boundaries() {
        let t0 = Instant::now();

        // Exactly LONG_PRESS (2000 ms): LPW live while held, LP + LPALL + Release + MPR on release.
        let mut keypad = Keypad::default();
        keypad.switch(Key::WheelVolumeDown, true, t0);
        assert!(
            !keypad
                .timer(t0 + LONG_PRESS - ms(1))
                .contains(&ev(Key::WheelVolumeDown, Press::LongWhileHeld))
        );
        assert_eq!(keypad.timer(t0 + LONG_PRESS), [ev(Key::WheelVolumeDown, Press::LongWhileHeld)]);
        assert_eq!(
            keypad.switch(Key::WheelVolumeDown, false, t0 + VERY_LONG_PRESS - ms(1)),
            [
                ev(Key::WheelVolumeDown, Press::Long),
                ev(Key::WheelVolumeDown, Press::LongAll),
                ev(Key::WheelVolumeDown, Press::Release),
                ev(Key::WheelVolumeDown, Press::MaintainedRelease),
            ]
        );

        // Exactly VERY_LONG_PRESS (4000 ms): VLPW live while held, VLP on release (SEM trigger).
        let mut keypad = Keypad::default();
        keypad.switch(Key::Media, true, t0);
        let before_vlp = keypad.timer(t0 + VERY_LONG_PRESS - ms(1));
        assert!(before_vlp.contains(&ev(Key::Media, Press::LongWhileHeld)));
        assert!(!before_vlp.contains(&ev(Key::Media, Press::VeryLongWhileHeld)));
        assert_eq!(keypad.timer(t0 + VERY_LONG_PRESS), [ev(Key::Media, Press::VeryLongWhileHeld)]);
        assert_eq!(
            keypad.switch(Key::Media, false, t0 + VERY_VERY_LONG_PRESS - ms(1)),
            [
                ev(Key::Media, Press::VeryLong),
                ev(Key::Media, Press::LongAll),
                ev(Key::Media, Press::Release),
                ev(Key::Media, Press::MaintainedRelease),
            ]
        );

        // Exactly VERY_VERY_LONG_PRESS (8000 ms): VVLPW live while held, VVLP on release.
        let mut keypad = Keypad::default();
        keypad.switch(Key::Phone, true, t0);
        let before_vvlp = keypad.timer(t0 + VERY_VERY_LONG_PRESS - ms(1));
        assert!(before_vvlp.contains(&ev(Key::Phone, Press::VeryLongWhileHeld)));
        assert!(!before_vvlp.contains(&ev(Key::Phone, Press::VeryVeryLongWhileHeld)));
        assert_eq!(
            keypad.timer(t0 + VERY_VERY_LONG_PRESS),
            [ev(Key::Phone, Press::VeryVeryLongWhileHeld)]
        );
        assert_eq!(
            keypad.switch(Key::Phone, false, t0 + VERY_VERY_LONG_PRESS),
            [
                ev(Key::Phone, Press::VeryVeryLong),
                ev(Key::Phone, Press::LongAll),
                ev(Key::Phone, Press::Release),
                ev(Key::Phone, Press::MaintainedRelease),
            ]
        );
    }

    #[test]
    fn speed_up_and_simultaneous_press_exact_boundaries() {
        let mut keypad = Keypad::default();
        let t0 = Instant::now();

        // SUP: same key pressed again at 599 ms (< 600 ms) emits SUP; at exact 600 ms does not.
        keypad.switch(Key::ListPlus, true, t0);
        keypad.switch(Key::ListPlus, false, t0 + ms(100));
        assert_eq!(
            keypad.switch(Key::ListPlus, true, t0 + ms(599)),
            [ev(Key::ListPlus, Press::Press), ev(Key::ListPlus, Press::SpeedUp)]
        );
        keypad.switch(Key::ListPlus, false, t0 + ms(650));
        assert_eq!(
            keypad.switch(Key::ListPlus, true, t0 + ms(599) + ms(600)),
            [ev(Key::ListPlus, Press::Press)]
        );
        keypad.switch(Key::ListPlus, false, t0 + ms(1_250));

        // SMP: different key pressed at 99 ms (< 100 ms) while first key is held emits SMP.
        let t1 = t0 + ms(2_000);
        assert_eq!(keypad.switch(Key::Media, true, t1), [ev(Key::Media, Press::Press)]);
        assert_eq!(
            keypad.switch(Key::Phone, true, t1 + ms(99)),
            [ev(Key::Phone, Press::Press), ev(Key::Phone, Press::Simultaneous)]
        );
        keypad.release_all(t1 + ms(200));

        // SMP at exact 100 ms boundary: clean pair -> NO SMP.
        let t2 = t1 + ms(1_000);
        assert_eq!(keypad.switch(Key::Media, true, t2), [ev(Key::Media, Press::Press)]);
        assert_eq!(keypad.switch(Key::Phone, true, t2 + ms(100)), [ev(Key::Phone, Press::Press)]);
        keypad.release_all(t2 + ms(200));

        // Releasing the first key before pressing the second does NOT emit SMP.
        let t3 = t2 + ms(1_000);
        keypad.switch(Key::Media, true, t3);
        keypad.switch(Key::Media, false, t3 + ms(20));
        assert_eq!(keypad.switch(Key::Phone, true, t3 + ms(50)), [ev(Key::Phone, Press::Press)]);
        keypad.release_all(t3 + ms(100));

        // Releasing an intervening key still sees an earlier held key within 99 ms.
        let t4 = t3 + ms(1_000);
        keypad.switch(Key::Media, true, t4);
        keypad.switch(Key::Menu, true, t4 + ms(10));
        keypad.switch(Key::Menu, false, t4 + ms(20));
        assert_eq!(
            keypad.switch(Key::Phone, true, t4 + ms(99)),
            [ev(Key::Phone, Press::Press), ev(Key::Phone, Press::Simultaneous)]
        );
    }

    #[test]
    fn volume_chord_window_at_99_ms_vs_100_ms_and_drain_paths() {
        let mut keypad = Keypad::default();
        let t0 = Instant::now();

        // Vol+ then Vol- at 99 ms: cancels Vol+ and synthesizes WheelMute.
        assert_eq!(
            keypad.switch(Key::WheelVolumeUp, true, t0),
            [ev(Key::WheelVolumeUp, Press::Press)]
        );
        assert_eq!(
            keypad.switch(Key::WheelVolumeDown, true, t0 + ms(99)),
            [ev(Key::WheelVolumeUp, Press::Release), ev(Key::WheelMute, Press::Press)]
        );
        // Duplicate downs while chord held are ignored.
        assert!(keypad.switch(Key::WheelVolumeUp, true, t0 + ms(110)).is_empty());
        assert!(keypad.switch(Key::WheelVolumeDown, true, t0 + ms(110)).is_empty());
        // First rocker release ends WheelMute; second rocker release is absorbed silently.
        assert_eq!(
            keypad.switch(Key::WheelVolumeUp, false, t0 + ms(200)),
            [
                ev(Key::WheelMute, Press::VeryShort),
                ev(Key::WheelMute, Press::Short),
                ev(Key::WheelMute, Press::Release),
            ]
        );
        assert!(keypad.switch(Key::WheelVolumeDown, false, t0 + ms(250)).is_empty());
        assert_eq!(keypad.deadline(), None);
        // Cancelled Vol+ history was cleared so a quick follow-up press does NOT emit SUP.
        assert_eq!(
            keypad.switch(Key::WheelVolumeUp, true, t0 + ms(300)),
            [ev(Key::WheelVolumeUp, Press::Press)]
        );
        keypad.release_all(t0 + ms(350));

        // Reverse order (Vol- then Vol+ at 99 ms) also synthesizes WheelMute cleanly.
        let t1 = t0 + ms(2_000);
        keypad.switch(Key::WheelVolumeDown, true, t1);
        assert_eq!(
            keypad.switch(Key::WheelVolumeUp, true, t1 + ms(99)),
            [ev(Key::WheelVolumeDown, Press::Release), ev(Key::WheelMute, Press::Press)]
        );
        assert_eq!(
            keypad.switch(Key::WheelVolumeDown, false, t1 + ms(150)),
            [
                ev(Key::WheelMute, Press::VeryShort),
                ev(Key::WheelMute, Press::Short),
                ev(Key::WheelMute, Press::Release),
            ]
        );
        // Re-pressing already-released Vol- while Vol+ is still draining works independently.
        assert_eq!(
            keypad.switch(Key::WheelVolumeDown, true, t1 + ms(160)),
            [ev(Key::WheelVolumeDown, Press::Press)]
        );
        assert_eq!(
            keypad.switch(Key::WheelVolumeDown, false, t1 + ms(180)),
            [
                ev(Key::WheelVolumeDown, Press::VeryShort),
                ev(Key::WheelVolumeDown, Press::Short),
                ev(Key::WheelVolumeDown, Press::Release),
            ]
        );
        assert!(keypad.switch(Key::WheelVolumeUp, false, t1 + ms(200)).is_empty());
        assert_eq!(keypad.volume_chord, None);

        // At exact 100 ms boundary in both orders: NOT a chord, no SMP, both stay independent.
        let t2 = t1 + ms(2_000);
        keypad.switch(Key::WheelVolumeUp, true, t2);
        assert_eq!(
            keypad.switch(Key::WheelVolumeDown, true, t2 + ms(100)),
            [ev(Key::WheelVolumeDown, Press::Press)]
        );
        assert!(keypad.held.contains_key(&Key::WheelVolumeUp));
        assert!(keypad.held.contains_key(&Key::WheelVolumeDown));
        assert!(!keypad.held.contains_key(&Key::WheelMute));
        keypad.release_all(t2 + ms(200));

        let t3 = t2 + ms(2_000);
        keypad.switch(Key::WheelVolumeDown, true, t3);
        assert_eq!(
            keypad.switch(Key::WheelVolumeUp, true, t3 + ms(100)),
            [ev(Key::WheelVolumeUp, Press::Press)]
        );
        assert!(keypad.held.contains_key(&Key::WheelVolumeDown));
        assert!(keypad.held.contains_key(&Key::WheelVolumeUp));
        assert!(!keypad.held.contains_key(&Key::WheelMute));
        keypad.release_all(t3 + ms(200));

        // External WheelMute release during an active chord drains both rockers without
        // disturbing a subsequent independent WheelMute press.
        let t4 = t3 + ms(2_000);
        keypad.switch(Key::WheelVolumeUp, true, t4);
        keypad.switch(Key::WheelVolumeDown, true, t4 + ms(50));
        assert_eq!(
            keypad.switch(Key::WheelMute, false, t4 + ms(100)),
            [
                ev(Key::WheelMute, Press::VeryShort),
                ev(Key::WheelMute, Press::Short),
                ev(Key::WheelMute, Press::Release),
            ]
        );
        assert_eq!(keypad.volume_chord, Some(VolumeChord::DrainingBoth));
        keypad.switch(Key::WheelMute, true, t4 + ms(120));
        assert!(keypad.switch(Key::WheelVolumeUp, false, t4 + ms(140)).is_empty());
        assert!(keypad.switch(Key::WheelVolumeDown, false, t4 + ms(160)).is_empty());
        assert_eq!(keypad.volume_chord, None);
        assert!(keypad.held.contains_key(&Key::WheelMute), "independent WheelMute stays held");

        // An independent WheelMute hold is never hijacked by pressing Vol+ and Vol-.
        let t5 = t4 + ms(2_000);
        keypad.release_all(t5);
        keypad.switch(Key::WheelMute, true, t5);
        keypad.switch(Key::WheelVolumeUp, true, t5 + ms(200));
        assert_eq!(
            keypad.switch(Key::WheelVolumeDown, true, t5 + ms(250)),
            [ev(Key::WheelVolumeDown, Press::Press), ev(Key::WheelVolumeDown, Press::Simultaneous)]
        );
        keypad.switch(Key::WheelVolumeUp, false, t5 + ms(300));
        assert!(keypad.held.contains_key(&Key::WheelMute), "independent WheelMute stays held");
    }

    #[test]
    fn repeat_cadence_after_long_catch_up_jump_stays_aligned_to_150_ms_grid() {
        let mut keypad = Keypad::default();
        let t0 = Instant::now();
        keypad.switch(Key::Media, true, t0);

        // Jump straight to +5000 ms (= 600 + 29*150 + 50): stages fire once, repeat is bounded to
        // one catch-up tick, and next_repeat_after aligns strictly to +5100 ms (= 600 + 30*150).
        let events = keypad.timer(t0 + ms(5_000));
        assert_eq!(events.iter().filter(|e| e.press == Press::Maintained).count(), 1);
        assert_eq!(events.iter().filter(|e| e.press == Press::LongWhileHeld).count(), 1);
        assert_eq!(events.iter().filter(|e| e.press == Press::VeryLongWhileHeld).count(), 1);
        assert_eq!(
            events.iter().filter(|e| e.press == Press::Repeat).count(),
            1,
            "bounded catch-up repeat: {events:?}"
        );
        assert_eq!(keypad.deadline(), Some(t0 + ms(5_100)));
        assert!(keypad.timer(t0 + ms(5_099)).is_empty());
        assert_eq!(keypad.timer(t0 + ms(5_100)), [ev(Key::Media, Press::Repeat)]);
        assert_eq!(keypad.deadline(), Some(t0 + ms(5_250)));
        assert!(keypad.timer(t0 + ms(5_249)).is_empty());
        assert_eq!(keypad.timer(t0 + ms(5_250)), [ev(Key::Media, Press::Repeat)]);

        // Landing exactly on a grid slot (+5100 ms = 600 + 30*150) schedules strictly after now.
        let mut aligned = Keypad::default();
        let t1 = t0 + ms(10_000);
        aligned.switch(Key::Media, true, t1);
        let at_slot = aligned.timer(t1 + ms(5_100));
        assert_eq!(at_slot.iter().filter(|e| e.press == Press::Repeat).count(), 1);
        assert_eq!(aligned.deadline(), Some(t1 + ms(5_250)));
        assert!(aligned.timer(t1 + ms(5_249)).is_empty());
        assert_eq!(aligned.timer(t1 + ms(5_250)), [ev(Key::Media, Press::Repeat)]);
    }

    #[test]
    fn letting_go_of_everything_releases_each_held_key_by_elapsed_time() {
        let mut keypad = Keypad::default();
        let t0 = Instant::now();
        keypad.switch(Key::Media, true, t0);
        keypad.switch(Key::Phone, true, t0 + ms(200));
        keypad.timer(t0 + LONG_PRESS);
        keypad.switch(Key::Menu, true, t0 + LONG_PRESS);
        let released = keypad.release_all(t0 + LONG_PRESS + ms(100));
        assert!(released.contains(&ev(Key::Media, Press::Long)));
        assert!(released.contains(&ev(Key::Media, Press::Release)));
        assert!(released.contains(&ev(Key::Phone, Press::Short)));
        assert!(released.contains(&ev(Key::Phone, Press::MaintainedRelease)));
        assert!(released.contains(&ev(Key::Menu, Press::VeryShort)));
        assert!(released.contains(&ev(Key::Menu, Press::Short)));
        assert!(keypad.release_all(t0 + LONG_PRESS + ms(200)).is_empty());
        assert_eq!(keypad.deadline(), None);
    }
}
