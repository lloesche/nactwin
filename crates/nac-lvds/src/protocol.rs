//! The touch link: how the host's finger reaches the emulated touchscreen.
//!
//! Text lines framed by [`nac_link`], a keyword and its arguments separated by single spaces.
//! Each side says `hello <version>` (this is version [`VERSION`]): the host when it connects,
//! the guest when it starts and in answer to the host's. Lines a side doesn't know are ignored.
//!
//! | From | Line | Meaning |
//! |---|---|---|
//! | both | `hello 1` | the link is up |
//! | host | `touch [<finger>:<x>,<y> …]` | the fingers touching the screen now, in finger slots `0`–`4`, at output pixels (`x` below 800, `y` below 480); `touch` alone: none |
//!
//! The host sends `touch` whenever the fingers change; the guest's display scans them every
//! 10 ms, as the real display does.

use std::fmt;

use crate::panel::{FINGERS, Finger, OUTPUT_HEIGHT, OUTPUT_WIDTH};

/// The protocol version this crate speaks.
pub const VERSION: u32 = 1;

/// A message from the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostMessage {
    Hello {
        version: u32,
    },
    /// The fingers touching now.
    Touch(Vec<Finger>),
}

/// A message from the guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestMessage {
    Hello { version: u32 },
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
        match line.split(' ').collect::<Vec<_>>()[..] {
            ["hello", version] => version
                .parse()
                .map(|version| Some(GuestMessage::Hello { version }))
                .map_err(|_| MalformedMessage { line: line.to_owned() }),
            ["hello", ..] => Err(MalformedMessage { line: line.to_owned() }),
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
        let hello = GuestMessage::Hello { version: VERSION };
        assert_eq!(GuestMessage::parse(hello.line().trim_end()), Ok(Some(hello)));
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
        assert!(GuestMessage::parse("hello one").is_err());
    }
}
