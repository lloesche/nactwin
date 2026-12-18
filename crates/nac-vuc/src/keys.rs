//! The key channel (5): panel keys, steering-wheel buttons and rotary encoders.
//!
//! The VUC reads the keys (the panel's over LVDS, the steering wheel's over CAN) and reports
//! each event as a frame on the key channel. The firmware reads that channel through two
//! devices: the HMI master (`CommandReader` in `libHMIMasterLib`) through `/dev/vuc_key`, the
//! audio system adapter (volume, mute, standby) through `/dev/vuc_key2`. Both take `/dev/input/
//! keys0` instead where that exists; the emulated unit has none. Neither writes to the channel.
//!
//! | Frame | Meaning |
//! |---|---|
//! | `05 01 <key> <press>` | a key event: the key's HNet code ([`Key`]) and the kind of press ([`Press`]) |
//! | `05 02 <rotary> <steps>` | a rotary encoder ([`Rotary`]) turned by `steps` (signed; positive is clockwise, louder) |
//!
//! The VUC classifies presses itself: the HMI and the audio adapter only match the press type,
//! they time nothing. The emulated VUC sends [`Press::Press`] when a key goes down,
//! [`Press::Long`] once it has been held for [`LONG_PRESS`], and at its release [`Press::Short`]
//! or, after a long press, [`Press::Release`]. Which sequence the real VUC sends is not visible in
//! the firmware; this one gives every consumer the press types it acts on (the audio adapter
//! changes the volume on `Press`, the HMI's applications register short and long presses).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The key channel.
pub const CHANNEL: u8 = 0x05;

/// Message type of a key event.
const TYPE_KEY: u8 = 1;
/// Message type of a rotary encoder's turn.
const TYPE_ROTARY: u8 = 2;

/// How long a key is held before it counts as a long press (an assumption: the firmware doesn't
/// show the VUC's threshold).
pub const LONG_PRESS: Duration = Duration::from_millis(1000);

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

/// The kind of press in a key event (the firmware's `EPressType`, of which the VUC sends these).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// The key went down.
    Press,
    /// Released before [`LONG_PRESS`].
    Short,
    /// Held for [`LONG_PRESS`].
    Long,
    /// Released after a long press.
    Release,
}

impl Press {
    /// Byte 3 of a key frame.
    pub const fn code(self) -> u8 {
        match self {
            Press::Press => 0,
            Press::Short => 5,
            Press::Long => 6,
            Press::Release => 9,
        }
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

/// The keys held down, turning their presses into the frames the VUC sends.
#[derive(Debug, Default)]
pub struct Keypad {
    /// Each held key, and whether it has been reported as a long press.
    held: BTreeMap<Key, Held>,
}

#[derive(Clone, Copy, Debug)]
struct Held {
    since: Instant,
    long: bool,
}

impl Keypad {
    /// `key` went down (`down`) or up at `now`: the frames to send.
    pub fn switch(&mut self, key: Key, down: bool, now: Instant) -> Vec<Vec<u8>> {
        match (down, self.held.get(&key).copied()) {
            (true, None) => {
                self.held.insert(key, Held { since: now, long: false });
                vec![key_frame(key, Press::Press)]
            }
            (false, Some(held)) => {
                self.held.remove(&key);
                vec![key_frame(key, if held.long { Press::Release } else { Press::Short })]
            }
            // Pressed again while held, or released when not held: nothing changes.
            _ => Vec::new(),
        }
    }

    /// Lets go of every key held, as its release would: for when the host that held them has
    /// gone, and with it any chance of hearing their release.
    pub fn release_all(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.held)
            .into_iter()
            .map(|(key, held)| {
                key_frame(key, if held.long { Press::Release } else { Press::Short })
            })
            .collect()
    }

    /// When [`timer`](Self::timer) wants to be called: the next key to become a long press.
    pub fn deadline(&self) -> Option<Instant> {
        self.held.values().filter(|held| !held.long).map(|held| held.since + LONG_PRESS).min()
    }

    /// Time has passed: the long presses that have come about.
    pub fn timer(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for (&key, held) in &mut self.held {
            if !held.long && now >= held.since + LONG_PRESS {
                held.long = true;
                frames.push(key_frame(key, Press::Long));
            }
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn frames_carry_the_key_and_the_press() {
        assert_eq!(key_frame(Key::WheelVolumeUp, Press::Press), [0x05, 0x01, 0x0c, 0x00]);
        assert_eq!(key_frame(Key::Standby, Press::Short), [0x05, 0x01, 0x1d, 0x05]);
        assert_eq!(rotary_frames(Rotary::Volume, -2), [[0x05, 0x02, 0x00, 0xfe]]);
        assert_eq!(rotary_frames(Rotary::WheelVolume, 3), [[0x05, 0x02, 0x03, 0x03]]);
        assert_eq!(rotary_frames(Rotary::Volume, 200).len(), 2);
        assert!(rotary_frames(Rotary::Volume, 0).is_empty());
        for rotary in Rotary::ALL {
            assert_eq!(Rotary::from_name(rotary.name()), Some(rotary));
        }
    }

    #[test]
    fn a_quick_press_is_short() {
        let mut keypad = Keypad::default();
        let now = Instant::now();
        assert_eq!(keypad.switch(Key::Media, true, now), [key_frame(Key::Media, Press::Press)]);
        assert!(keypad.switch(Key::Media, true, now).is_empty(), "already down");
        assert_eq!(keypad.deadline(), Some(now + LONG_PRESS));
        assert!(keypad.timer(now + LONG_PRESS / 2).is_empty());
        assert_eq!(
            keypad.switch(Key::Media, false, now + LONG_PRESS / 2),
            [key_frame(Key::Media, Press::Short)]
        );
        assert_eq!(keypad.deadline(), None);
        assert!(keypad.switch(Key::Media, false, now).is_empty(), "already up");
    }

    #[test]
    fn letting_go_of_everything_releases_each_held_key() {
        let mut keypad = Keypad::default();
        let now = Instant::now();
        keypad.switch(Key::Media, true, now);
        keypad.switch(Key::Phone, true, now);
        keypad.timer(now + LONG_PRESS);
        keypad.switch(Key::Menu, true, now + LONG_PRESS);
        let mut released = keypad.release_all();
        released.sort();
        let mut expected = vec![
            key_frame(Key::Media, Press::Release),
            key_frame(Key::Phone, Press::Release),
            key_frame(Key::Menu, Press::Short),
        ];
        expected.sort();
        assert_eq!(released, expected);
        assert!(keypad.release_all().is_empty());
        assert_eq!(keypad.deadline(), None);
    }

    #[test]
    fn a_held_key_becomes_a_long_press() {
        let mut keypad = Keypad::default();
        let now = Instant::now();
        keypad.switch(Key::Phone, true, now);
        assert_eq!(keypad.timer(now + LONG_PRESS), [key_frame(Key::Phone, Press::Long)]);
        assert_eq!(keypad.deadline(), None, "reported once");
        assert!(keypad.timer(now + LONG_PRESS * 3).is_empty());
        assert_eq!(
            keypad.switch(Key::Phone, false, now + LONG_PRESS * 3),
            [key_frame(Key::Phone, Press::Release)]
        );
    }
}
