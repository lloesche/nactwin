//! The touch link: how the host's finger reaches the emulated touchscreen.
//!
//! Text lines framed by [`nac_link`], a keyword and its arguments separated by single spaces.
//! Each side says `hello <version>` (this is version [`VERSION`]): the host when it connects,
//! the guest when it starts and in answer to the host's. Lines a side doesn't know are ignored.
//!
//! | From | Line | Meaning |
//! |---|---|---|
//! | both | `hello 2` | the link is up |
//! | host | `touch [<finger>:<x>,<y> …]` | the fingers touching the screen now, in finger slots `0`–`4`, at output pixels (`x` below 800, `y` below 480); `touch` alone: none |
//! | guest | `display <unset\|sleep\|on\|off> <on\|off>` | full touchscreen display state: mode (`unset`, `0` sleep, `1` on, `2` off) and power (`on` / `off`), sent atomically after `hello 2` and on every change |
//!
//! The host sends `touch` whenever the fingers change; the guest's display scans them every
//! 10 ms, as the real display does. Version 2 requires the guest to report `display` so the host
//! can keep the touchscreen dark while the panel is off.

use std::fmt;

use crate::panel::{FINGERS, Finger, OUTPUT_HEIGHT, OUTPUT_WIDTH};

/// The protocol version this crate speaks.
pub const VERSION: u32 = 2;

/// A message from the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostMessage {
    Hello {
        version: u32,
    },
    /// The fingers touching now.
    Touch(Vec<Finger>),
}

/// The touchscreen's display mode (`0` sleep, `1` on, `2` off).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMode {
    /// Panel sleeping (`0`).
    Sleep = 0,
    /// Panel active and visible (`1`).
    On = 1,
    /// Panel blanked / off (`2`, e.g. `VisualOff`).
    Off = 2,
}

impl DisplayMode {
    /// Parses the raw integer carried by the display-mode ioctl (`0`–`2`).
    pub const fn from_raw(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Sleep),
            1 => Some(Self::On),
            2 => Some(Self::Off),
            _ => None,
        }
    }

    /// Canonical name on the LVDS link.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sleep => "sleep",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// Parses a canonical LVDS-link name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "sleep" => Some(Self::Sleep),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

impl fmt::Display for DisplayMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Canonical LVDS1 display-mode and power state tracked by the guest daemon and carried
/// atomically in [`GuestMessage::Display`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayState {
    mode: Option<DisplayMode>,
    power: bool,
}

impl Default for DisplayState {
    fn default() -> Self {
        Self { mode: None, power: true }
    }
}

impl DisplayState {
    /// Constructs a state from wire fields.
    pub const fn new(mode: Option<DisplayMode>, power: bool) -> Self {
        Self { mode, power }
    }

    /// Panel visibility decided by LVDS1, or `None` while the firmware has not yet set a display
    /// mode (and has not explicitly powered the panel off).
    pub const fn visibility(self) -> Option<bool> {
        if !self.power {
            return Some(false);
        }
        match self.mode {
            Some(DisplayMode::On) => Some(true),
            Some(DisplayMode::Off | DisplayMode::Sleep) => Some(false),
            None => None,
        }
    }

    /// Atomic snapshot carrying both display mode and power on one line.
    pub const fn message(self) -> GuestMessage {
        GuestMessage::Display { mode: self.mode, power: self.power }
    }

    /// Records a firmware display-mode change, returning an updated snapshot when it changed.
    pub fn set_mode(&mut self, mode: DisplayMode) -> Option<GuestMessage> {
        (self.mode.replace(mode) != Some(mode)).then(|| self.message())
    }

    /// Records a firmware display-power change, returning an updated snapshot when it changed.
    pub fn set_power(&mut self, on: bool) -> Option<GuestMessage> {
        (std::mem::replace(&mut self.power, on) != on).then(|| self.message())
    }
}

/// A message from the guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestMessage {
    Hello {
        version: u32,
    },
    /// Full touchscreen display state (`display <unset|sleep|on|off> <on|off>`).
    Display {
        mode: Option<DisplayMode>,
        power: bool,
    },
}

/// A line that names a known message but doesn't fit it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("malformed message {line:?}")]
pub struct MalformedMessage {
    pub line: String,
}

impl fmt::Display for HostMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostMessage::Hello { version } => write!(f, "hello {version}"),
            HostMessage::Touch(touches) => {
                write!(f, "touch")?;
                for Finger { slot, x, y } in touches {
                    write!(f, " {slot}:{x},{y}")?;
                }
                Ok(())
            }
        }
    }
}

impl fmt::Display for GuestMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestMessage::Hello { version } => write!(f, "hello {version}"),
            GuestMessage::Display { mode, power } => write!(
                f,
                "display {} {}",
                mode.map_or("unset", DisplayMode::name),
                if *power { "on" } else { "off" }
            ),
        }
    }
}

impl HostMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let malformed = || MalformedMessage { line: line.to_owned() };
        let mut words = line.split(' ');
        match words.next() {
            Some("hello") => match (words.next().map(str::parse), words.next()) {
                (Some(Ok(version)), None) => Ok(Some(HostMessage::Hello { version })),
                _ => Err(malformed()),
            },
            Some("touch") => {
                let fingers =
                    words.map(finger).collect::<Option<Vec<_>>>().ok_or_else(malformed)?;
                let mut taken = [false; FINGERS];
                for finger in &fingers {
                    if std::mem::replace(&mut taken[finger.slot], true) {
                        return Err(malformed());
                    }
                }
                Ok(Some(HostMessage::Touch(fingers)))
            }
            _ => Ok(None),
        }
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

/// `<slot>:<x>,<y>` within the screen.
fn finger(word: &str) -> Option<Finger> {
    let (slot, position) = word.split_once(':')?;
    let (x, y) = position.split_once(',')?;
    let finger = Finger { slot: slot.parse().ok()?, x: x.parse().ok()?, y: y.parse().ok()? };
    (finger.slot < FINGERS && finger.x < OUTPUT_WIDTH && finger.y < OUTPUT_HEIGHT).then_some(finger)
}

impl GuestMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let malformed = || MalformedMessage { line: line.to_owned() };
        match line.split(' ').collect::<Vec<_>>()[..] {
            ["hello", version] => version
                .parse()
                .map(|version| Some(GuestMessage::Hello { version }))
                .map_err(|_| malformed()),
            ["hello", ..] => Err(malformed()),
            ["display", mode, power] => {
                let mode = match mode {
                    "unset" => None,
                    other => Some(DisplayMode::from_name(other).ok_or_else(malformed)?),
                };
                let power = match power {
                    "on" => true,
                    "off" => false,
                    _ => return Err(malformed()),
                };
                Ok(Some(GuestMessage::Display { mode, power }))
            }
            ["display", ..] => Err(malformed()),
            _ => Ok(None),
        }
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let touches = vec![Finger { slot: 0, x: 400, y: 240 }, Finger { slot: 3, x: 0, y: 479 }];
        for message in [
            HostMessage::Hello { version: VERSION },
            HostMessage::Touch(touches),
            HostMessage::Touch(Vec::new()),
        ] {
            assert_eq!(HostMessage::parse(message.line().trim_end()), Ok(Some(message)));
        }
        assert_eq!(
            HostMessage::Touch(vec![Finger { slot: 1, x: 5, y: 6 }]).to_string(),
            "touch 1:5,6"
        );
        for message in [
            GuestMessage::Hello { version: VERSION },
            GuestMessage::Display { mode: None, power: true },
            GuestMessage::Display { mode: Some(DisplayMode::Sleep), power: true },
            GuestMessage::Display { mode: Some(DisplayMode::On), power: true },
            GuestMessage::Display { mode: Some(DisplayMode::Off), power: true },
            GuestMessage::Display { mode: Some(DisplayMode::On), power: false },
        ] {
            assert_eq!(GuestMessage::parse(message.line().trim_end()), Ok(Some(message)));
        }
        assert_eq!(DisplayMode::from_raw(0), Some(DisplayMode::Sleep));
        assert_eq!(DisplayMode::from_raw(1), Some(DisplayMode::On));
        assert_eq!(DisplayMode::from_raw(2), Some(DisplayMode::Off));
        assert_eq!(DisplayMode::from_raw(3), None);
    }

    #[test]
    fn display_state_tracks_visibility_and_dedups_snapshots() {
        let mut guest = DisplayState::default();
        assert_eq!(guest.visibility(), None);
        assert_eq!(guest.message(), GuestMessage::Display { mode: None, power: true });

        assert_eq!(
            guest.set_power(false),
            Some(GuestMessage::Display { mode: None, power: false })
        );
        assert_eq!(guest.visibility(), Some(false));
        assert_eq!(guest.set_power(true), Some(GuestMessage::Display { mode: None, power: true }));
        assert_eq!(guest.visibility(), None);

        assert_eq!(
            guest.set_mode(DisplayMode::Off),
            Some(GuestMessage::Display { mode: Some(DisplayMode::Off), power: true })
        );
        assert_eq!(guest.set_mode(DisplayMode::Off), None);
        assert_eq!(guest.visibility(), Some(false));

        assert_eq!(
            guest.set_mode(DisplayMode::Sleep),
            Some(GuestMessage::Display { mode: Some(DisplayMode::Sleep), power: true })
        );
        assert_eq!(guest.visibility(), Some(false));

        assert_eq!(
            guest.set_mode(DisplayMode::On),
            Some(GuestMessage::Display { mode: Some(DisplayMode::On), power: true })
        );
        assert_eq!(guest.visibility(), Some(true));

        assert_eq!(
            guest.set_power(false),
            Some(GuestMessage::Display { mode: Some(DisplayMode::On), power: false })
        );
        assert_eq!(guest.set_power(false), None);
        assert_eq!(guest.visibility(), Some(false));

        assert_eq!(
            guest.set_power(true),
            Some(GuestMessage::Display { mode: Some(DisplayMode::On), power: true })
        );
        assert_eq!(guest.visibility(), Some(true));
    }

    #[test]
    fn unknown_lines_are_ignored_and_malformed_ones_reported() {
        assert_eq!(HostMessage::parse("key home press"), Ok(None));
        assert_eq!(GuestMessage::parse("brightness 82"), Ok(None));
        for line in [
            "touch 5:1,1",
            "touch 0:800,1",
            "touch 0:1,480",
            "touch 0:1",
            "touch 0:1,1 0:2,2",
            "hello",
            "hello x",
        ] {
            assert!(HostMessage::parse(line).is_err(), "{line}");
        }
        for line in [
            "hello",
            "hello one",
            "display",
            "display on",
            "display bright on",
            "display on maybe",
            "display on on extra",
        ] {
            assert!(GuestMessage::parse(line).is_err(), "{line}");
        }
    }
}
