//! The VUC link: how the vehicle (the host) and the emulated VUC (in the guest) talk.
//!
//! The link is a byte stream (a virtio serial port in the guest, a TCP connection on the host)
//! carrying text lines, one message each, framed by [`nac_link`]. A line is a keyword and its
//! arguments, separated by single spaces.
//!
//! Each side starts with `hello <version>` (this is version [`VERSION`]) and ignores lines it
//! doesn't know, so later versions can add messages; the version only changes when the meaning
//! of a message does.
//!
//! From the host ([`HostMessage`]):
//!
//! | Line | Meaning |
//! |---|---|
//! | `hello 1` | the vehicle is connected; the VUC answers with `hello` and the mode it asks for |
//! | `ignition on`, `ignition off` | the ignition was switched |
//! | `language <name>` | the BSI's display language |
//! | `cluster-display <mode>` | the cluster's LVDS2 mode request (`off`, `full`, `popup`, `window`) |
//! | `supply low`, `supply normal` | the vehicle's supply voltage fell below the head unit's low-voltage threshold, or is back: for the board's low-voltage detector, not the VUC |
//! | `key <key> down`, `key <key> up` | a key went down or up, e.g. `key wheel-volume-up down` (names in [`Key`]) |
//! | `turn <rotary> <steps>` | a rotary encoder turned, positive clockwise: `turn volume -2` (names in [`Rotary`]) |
//!
//! From the guest ([`GuestMessage`]):
//!
//! | Line | Meaning |
//! |---|---|
//! | `hello 1` | the answer to the host's `hello` |
//! | `mode <mode>` | the application mode the VUC asks of the head unit: `user-on`, `visual-off`, `shutdown` or `software-loading` |
//! | `reached <mode>` | the head unit reports that it has reached that mode |
//! | `power off` | the head unit has shut down: the vehicle cuts its power |
//! | `watchdog reset`, `watchdog logged` | the head unit's lifesign stopped: the VUC resets its SoC now (the link drops), or, with the reset switched off ([`crate::config`]), only logged it |
//! | `can <id> [<hex>]` | a CAN frame the firmware transmitted on `/dev/vuc_can`: 11-bit hex ID and payload bytes (standard or reassembled USDT) |
//! | `wrote <device> <hex>` | a frame the firmware wrote that the VUC doesn't handle, by the device it was written to, e.g. `wrote sys c10f01` |

use std::fmt;

use crate::can::{ClusterDisplayMode, Language, MAX_CAN_ID};
use crate::keys::{Key, Rotary};
use crate::sys::AppMode;

/// The protocol version this crate speaks.
pub const VERSION: u32 = 1;

/// Maximum CAN payload length carried in one `/dev/vuc_can` frame (the length byte is `u8`).
pub const MAX_CAN_DATA_LEN: usize = u8::MAX as usize;

/// A message from the host (the vehicle) to the VUC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostMessage {
    Hello {
        version: u32,
    },
    /// The car selected a display language.
    Language(Language),
    /// The instrument cluster requested a secondary LVDS2 display mode (`0x2d7`).
    ClusterDisplay(ClusterDisplayMode),
    Ignition {
        on: bool,
    },
    /// The supply voltage is below the low-voltage detector's threshold (`low`), or back above.
    Supply {
        low: bool,
    },
    Key {
        key: Key,
        down: bool,
    },
    Turn {
        rotary: Rotary,
        steps: i32,
    },
}

/// A message from the VUC to the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestMessage {
    Hello {
        version: u32,
    },
    /// The application mode the VUC asks of the head unit.
    Mode(AppMode),
    /// The head unit has reached an application mode.
    Reached(AppMode),
    /// The head unit has shut down and is to lose power.
    PowerOff,
    /// The head unit's lifesign stopped: the VUC resets its SoC (`reset`), or only logged it.
    Watchdog {
        reset: bool,
    },
    /// A CAN frame transmitted by the head unit on `/dev/vuc_can` (standard or reassembled USDT).
    Can {
        id: u16,
        data: Vec<u8>,
    },
    /// A frame the firmware wrote to `/dev/vuc_<device>` that the VUC doesn't handle.
    Wrote {
        device: String,
        frame: Vec<u8>,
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
            HostMessage::Language(language) => write!(f, "language {}", language.name()),
            HostMessage::ClusterDisplay(mode) => write!(f, "cluster-display {}", mode.name()),
            HostMessage::Ignition { on: true } => write!(f, "ignition on"),
            HostMessage::Ignition { on: false } => write!(f, "ignition off"),
            HostMessage::Supply { low: true } => write!(f, "supply low"),
            HostMessage::Supply { low: false } => write!(f, "supply normal"),
            HostMessage::Key { key, down } => {
                write!(f, "key {} {}", key.name(), if *down { "down" } else { "up" })
            }
            HostMessage::Turn { rotary, steps } => write!(f, "turn {} {steps}", rotary.name()),
        }
    }
}

impl fmt::Display for GuestMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestMessage::Hello { version } => write!(f, "hello {version}"),
            GuestMessage::Mode(mode) => write!(f, "mode {}", mode.name()),
            GuestMessage::Reached(mode) => write!(f, "reached {}", mode.name()),
            GuestMessage::PowerOff => write!(f, "power off"),
            GuestMessage::Watchdog { reset: true } => write!(f, "watchdog reset"),
            GuestMessage::Watchdog { reset: false } => write!(f, "watchdog logged"),
            GuestMessage::Can { id, data } if data.is_empty() => write!(f, "can {id:03x}"),
            GuestMessage::Can { id, data } => write!(f, "can {id:03x} {}", hex(data)),
            GuestMessage::Wrote { device, frame } => write!(f, "wrote {device} {}", hex(frame)),
        }
    }
}

impl HostMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let words: Vec<&str> = line.split(' ').collect();
        let message = match words[..] {
            ["hello", version] => {
                version.parse().ok().map(|version| HostMessage::Hello { version })
            }
            ["language", name] => Language::from_name(name).map(HostMessage::Language),
            ["cluster-display", mode] => {
                ClusterDisplayMode::from_name(mode).map(HostMessage::ClusterDisplay)
            }
            ["ignition", "on"] => Some(HostMessage::Ignition { on: true }),
            ["ignition", "off"] => Some(HostMessage::Ignition { on: false }),
            ["supply", "low"] => Some(HostMessage::Supply { low: true }),
            ["supply", "normal"] => Some(HostMessage::Supply { low: false }),
            ["key", key, direction] => Key::from_name(key).and_then(|key| match direction {
                "down" => Some(HostMessage::Key { key, down: true }),
                "up" => Some(HostMessage::Key { key, down: false }),
                _ => None,
            }),
            ["turn", rotary, steps] => Rotary::from_name(rotary)
                .zip(steps.parse().ok())
                .map(|(rotary, steps)| HostMessage::Turn { rotary, steps }),
            [keyword, ..]
                if [
                    "hello",
                    "ignition",
                    "supply",
                    "key",
                    "turn",
                    "language",
                    "cluster-display",
                ]
                .contains(&keyword) =>
            {
                None
            }
            _ => return Ok(None),
        };
        message.map(Some).ok_or_else(|| MalformedMessage { line: line.to_owned() })
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

impl GuestMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let words: Vec<&str> = line.split(' ').collect();
        let message = match words[..] {
            ["hello", version] => {
                version.parse().ok().map(|version| GuestMessage::Hello { version })
            }
            ["mode", mode] => AppMode::from_name(mode).map(GuestMessage::Mode),
            ["reached", mode] => AppMode::from_name(mode).map(GuestMessage::Reached),
            ["power", "off"] => Some(GuestMessage::PowerOff),
            ["watchdog", "reset"] => Some(GuestMessage::Watchdog { reset: true }),
            ["watchdog", "logged"] => Some(GuestMessage::Watchdog { reset: false }),
            ["can", id] => parse_can_id(id).map(|id| GuestMessage::Can { id, data: Vec::new() }),
            ["can", id, data] => parse_can_id(id)
                .zip((data.len() <= MAX_CAN_DATA_LEN * 2).then(|| unhex(data)).flatten())
                .map(|(id, data)| GuestMessage::Can { id, data }),
            ["wrote", device, frame] if !device.is_empty() => {
                unhex(frame).map(|frame| GuestMessage::Wrote { device: device.to_owned(), frame })
            }
            [keyword, ..]
                if ["hello", "mode", "reached", "power", "watchdog", "can", "wrote"]
                    .contains(&keyword) =>
            {
                None
            }
            _ => return Ok(None),
        };
        message.map(Some).ok_or_else(|| MalformedMessage { line: line.to_owned() })
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

/// `bytes` as hexadecimal digits, two per byte: `c10f01`.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_can_id(text: &str) -> Option<u16> {
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(text, 16).ok().filter(|&id| id <= MAX_CAN_ID)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.is_empty()
        || !text.len().is_multiple_of(2)
        || !text.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_messages_round_trip() {
        for message in [
            HostMessage::Hello { version: VERSION },
            HostMessage::Language(Language::English),
            HostMessage::ClusterDisplay(ClusterDisplayMode::NoVideo),
            HostMessage::ClusterDisplay(ClusterDisplayMode::FullScreen),
            HostMessage::ClusterDisplay(ClusterDisplayMode::PopUp),
            HostMessage::ClusterDisplay(ClusterDisplayMode::Window),
            HostMessage::Ignition { on: true },
            HostMessage::Ignition { on: false },
            HostMessage::Supply { low: true },
            HostMessage::Supply { low: false },
            HostMessage::Key { key: Key::WheelVolumeUp, down: true },
            HostMessage::Key { key: Key::Menu, down: false },
            HostMessage::Turn { rotary: Rotary::Volume, steps: -3 },
        ] {
            let line = message.line();
            assert!(line.ends_with('\n'));
            assert_eq!(HostMessage::parse(line.trim_end()), Ok(Some(message)));
        }
        assert_eq!(HostMessage::Ignition { on: false }.to_string(), "ignition off");
        assert_eq!(HostMessage::Supply { low: true }.to_string(), "supply low");
    }

    #[test]
    fn guest_messages_round_trip() {
        for message in [
            GuestMessage::Hello { version: 7 },
            GuestMessage::Mode(AppMode::UserOn),
            GuestMessage::Reached(AppMode::VisualOff),
            GuestMessage::PowerOff,
            GuestMessage::Watchdog { reset: true },
            GuestMessage::Watchdog { reset: false },
            GuestMessage::Can { id: 0x328, data: vec![0x00, 0x01, 0x24, 0x0a, b'h', b'r', b'3'] },
            GuestMessage::Can { id: 0x0a9, data: Vec::new() },
            GuestMessage::Wrote { device: "sys".into(), frame: vec![0xc1, 0x0f, 0x01] },
        ] {
            let line = message.line();
            assert_eq!(GuestMessage::parse(line.trim_end()), Ok(Some(message)));
        }
        assert_eq!(GuestMessage::Mode(AppMode::VisualOff).to_string(), "mode visual-off");
        assert_eq!(
            GuestMessage::Can { id: 0x0a9, data: vec![0x18, 0x80] }.to_string(),
            "can 0a9 1880"
        );
        assert_eq!(GuestMessage::Can { id: 0x328, data: Vec::new() }.to_string(), "can 328");
        assert_eq!(
            GuestMessage::Wrote { device: "sys".into(), frame: vec![0xc1, 0x0f, 0x01] }.to_string(),
            "wrote sys c10f01"
        );
    }

    #[test]
    fn unknown_messages_are_ignored_and_malformed_ones_reported() {
        assert_eq!(HostMessage::parse("signal speed 50"), Ok(None));
        assert_eq!(HostMessage::parse(""), Ok(None));
        assert_eq!(GuestMessage::parse("signal speed 50"), Ok(None));
        for line in [
            "ignition",
            "ignition maybe",
            "language",
            "language unknown",
            "language german extra",
            "cluster-display",
            "cluster-display invalid",
            "cluster-display full extra",
            "hello x",
            "hello 1 2",
            "supply",
            "supply 9V",
            "key louder down",
            "key menu sideways",
            "turn volume x",
            "turn dial 1",
        ] {
            assert!(HostMessage::parse(line).is_err(), "{line}");
        }
        let oversized = format!("can 328 {}", "aa".repeat(MAX_CAN_DATA_LEN + 1));
        for line in [
            "mode fast",
            "power on",
            "can",
            "can 800 aa",
            "can +328 aa",
            "can 328 +a",
            "can zzz aa",
            "can 328 a",
            "can 328 zz",
            "can 328 aa bb",
            &oversized,
            "wrote sys c1f",
            "wrote sys zz",
            "reached",
        ] {
            assert!(GuestMessage::parse(line).is_err(), "{line}");
        }
    }
}
