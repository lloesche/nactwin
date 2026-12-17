//! The VUC link: how the vehicle (the host) and the emulated VUC (in the guest) talk.
//!
//! The link is a byte stream (a virtio serial port in the guest, a TCP connection on the host)
//! carrying text lines, one message each, ending in `\n`: easy to read in a log and to type
//! into a raw TCP client. A line is a keyword and its arguments, separated by single spaces,
//! at most [`MAX_LINE`] bytes.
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
//! | `supply low`, `supply normal` | the vehicle's supply voltage fell below the head unit's low-voltage threshold, or is back: for the board's low-voltage detector, not the VUC |
//!
//! From the guest ([`GuestMessage`]):
//!
//! | Line | Meaning |
//! |---|---|
//! | `hello 1` | the answer to the host's `hello` |
//! | `mode <mode>` | the application mode the VUC asks of the head unit: `user-on`, `visual-off`, `shutdown` or `software-loading` |
//! | `reached <mode>` | the head unit reports that it has reached that mode |
//! | `power off` | the head unit has shut down: the vehicle cuts its power |
//! | `wrote <device> <hex>` | a frame the firmware wrote that the VUC doesn't handle, e.g. `wrote sys c10f01` |

use std::fmt;

use crate::sys::AppMode;

/// The protocol version this crate speaks.
pub const VERSION: u32 = 1;

/// The longest line, newline included.
pub const MAX_LINE: usize = 1024;

/// A message from the host (the vehicle) to the VUC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostMessage {
    Hello {
        version: u32,
    },
    Ignition {
        on: bool,
    },
    /// The supply voltage is below the low-voltage detector's threshold (`low`), or back above.
    Supply {
        low: bool,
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
            HostMessage::Ignition { on: true } => write!(f, "ignition on"),
            HostMessage::Ignition { on: false } => write!(f, "ignition off"),
            HostMessage::Supply { low: true } => write!(f, "supply low"),
            HostMessage::Supply { low: false } => write!(f, "supply normal"),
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
            ["ignition", "on"] => Some(HostMessage::Ignition { on: true }),
            ["ignition", "off"] => Some(HostMessage::Ignition { on: false }),
            ["supply", "low"] => Some(HostMessage::Supply { low: true }),
            ["supply", "normal"] => Some(HostMessage::Supply { low: false }),
            [keyword, ..] if ["hello", "ignition", "supply"].contains(&keyword) => None,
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
            ["wrote", device, frame] if !device.is_empty() => {
                unhex(frame).map(|frame| GuestMessage::Wrote { device: device.to_owned(), frame })
            }
            [keyword, ..] if ["hello", "mode", "reached", "power", "wrote"].contains(&keyword) => {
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

/// Splits a byte stream into lines.
#[derive(Debug, Default)]
pub struct LineBuffer {
    pending: Vec<u8>,
    /// The current line is too long: everything up to its end is dropped.
    discarding: bool,
}

/// A complete line from a [`LineBuffer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Text(String),
    /// A line longer than [`MAX_LINE`] or not UTF-8, dropped.
    Invalid,
}

impl LineBuffer {
    /// Adds received bytes; returns the lines they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Line> {
        let mut lines = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                let line = std::mem::take(&mut self.pending);
                if std::mem::take(&mut self.discarding) {
                    lines.push(Line::Invalid);
                } else {
                    let line = line.strip_suffix(b"\r").unwrap_or(&line);
                    lines.push(String::from_utf8(line.to_vec()).map_or(Line::Invalid, Line::Text));
                }
            } else if !self.discarding {
                if self.pending.len() + 1 >= MAX_LINE {
                    self.pending.clear();
                    self.discarding = true;
                } else {
                    self.pending.push(byte);
                }
            }
        }
        lines
    }

    /// Drops a partial line, e.g. when the other side has gone.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// `bytes` as hexadecimal digits, two per byte: `c10f01`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(2) {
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
            HostMessage::Ignition { on: true },
            HostMessage::Ignition { on: false },
            HostMessage::Supply { low: true },
            HostMessage::Supply { low: false },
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
            GuestMessage::Wrote { device: "sys".into(), frame: vec![0xc1, 0x0f, 0x01] },
        ] {
            let line = message.line();
            assert_eq!(GuestMessage::parse(line.trim_end()), Ok(Some(message)));
        }
        assert_eq!(GuestMessage::Mode(AppMode::VisualOff).to_string(), "mode visual-off");
        assert_eq!(
            GuestMessage::Wrote { device: "sys".into(), frame: vec![0xc1, 0x0f, 0x01] }.to_string(),
            "wrote sys c10f01"
        );
    }

    #[test]
    fn unknown_messages_are_ignored_and_malformed_ones_reported() {
        assert_eq!(HostMessage::parse("key volume-up press"), Ok(None));
        assert_eq!(HostMessage::parse(""), Ok(None));
        assert_eq!(GuestMessage::parse("signal speed 50"), Ok(None));
        for line in ["ignition", "ignition maybe", "hello x", "hello 1 2", "supply", "supply 9V"] {
            assert!(HostMessage::parse(line).is_err(), "{line}");
        }
        for line in ["mode fast", "power on", "wrote sys c1f", "wrote sys zz", "reached"] {
            assert!(GuestMessage::parse(line).is_err(), "{line}");
        }
    }

    #[test]
    fn a_byte_stream_splits_into_lines() {
        let mut buffer = LineBuffer::default();
        assert_eq!(buffer.push(b"hello 1\r\nigni"), [Line::Text("hello 1".into())]);
        assert_eq!(
            buffer.push(b"tion on\n\n"),
            [Line::Text("ignition on".into()), Line::Text("".into())]
        );
        buffer.push(b"half");
        buffer.reset();
        assert_eq!(buffer.push(b"power off\n"), [Line::Text("power off".into())]);
        assert_eq!(buffer.push(b"\xff\n"), [Line::Invalid]);
    }

    #[test]
    fn an_overlong_line_is_dropped_whole() {
        let mut buffer = LineBuffer::default();
        assert!(buffer.push(&[b'x'; MAX_LINE]).is_empty());
        assert_eq!(buffer.push(b"tail\nok\n"), [Line::Invalid, Line::Text("ok".into())]);
        let longest = vec![b'y'; MAX_LINE - 1];
        assert_eq!(
            buffer.push(&[&longest[..], b"\n"].concat()),
            [Line::Text("y".repeat(MAX_LINE - 1))]
        );
    }
}
