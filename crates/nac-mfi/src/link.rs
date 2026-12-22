//! The chip link between the guest's `nac-mfid` and the host, over a virtio serial port: text
//! lines, bytes in hexadecimal.
//!
//! The host says `hello <version>` when it connects. The guest says it when it starts and in answer
//! to the host's. The host answers every `hello` of the guest's with `chip`, never with another
//! `hello`: from then on the guest passes transfers on. A side that speaks another version is left
//! unanswered.
//!
//! The guest sends besides:
//!
//! - `reset low` and `reset high`: the level of the chip's reset line, after each greeting and
//!   whenever it changes;
//! - `transfer <seq> <message>...`: one I2C transfer to the chip, each message `w` and the bytes
//!   written, or `r` and the number of bytes to read, such as `transfer 7 w30 r2`.
//!
//! The host answers a transfer with `done <seq> <bytes read>`, or with `nack <seq>` where the chip
//! doesn't acknowledge.

use nac_i2c::{Message, Transfer};
use nac_link::MAX_LINE;

use crate::board::ADDRESS;

/// The version of this protocol.
pub const VERSION: u32 = 1;

/// The most bytes one transfer may read: their answer fits a line.
const MAX_READ: usize = (MAX_LINE - 32) / 2;

/// What the guest tells the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestMessage {
    Hello {
        version: u32,
    },
    /// The level of the chip's reset line; low holds the chip in reset.
    Reset {
        high: bool,
    },
    Transfer(Transfer),
}

/// What the host tells the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostMessage {
    Hello {
        version: u32,
    },
    /// A chip is there, in answer to the guest's `hello`.
    Chip,
    /// The transfer succeeded and read these bytes.
    Done {
        seq: u32,
        read: Vec<u8>,
    },
    /// The chip didn't acknowledge the transfer.
    Nack {
        seq: u32,
    },
}

/// A line that is no message of this protocol.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a message of the chip link: {0:?}")]
pub struct Malformed(String);

/// Whether the link can carry `transfer`: all of it is for the chip, and both the request and its
/// answer fit a line.
pub fn carries(transfer: &Transfer) -> bool {
    let read: usize = transfer
        .messages
        .iter()
        .map(|message| match message {
            Message::Read { len, .. } => *len,
            Message::Write { .. } => 0,
        })
        .sum();
    transfer.messages.iter().all(|message| message.addr() == ADDRESS)
        && read <= MAX_READ
        && GuestMessage::Transfer(transfer.clone()).line().len() <= MAX_LINE
}

impl GuestMessage {
    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        match self {
            Self::Hello { version } => format!("hello {version}\n"),
            Self::Reset { high } => format!("reset {}\n", if *high { "high" } else { "low" }),
            Self::Transfer(Transfer { seq, messages }) => {
                let mut line = format!("transfer {seq}");
                for message in messages {
                    line += &match message {
                        Message::Write { data, .. } => format!(" w{}", hex(data)),
                        Message::Read { len, .. } => format!(" r{len}"),
                    };
                }
                line + "\n"
            }
        }
    }

    pub fn parse(line: &str) -> Result<Self, Malformed> {
        let mut words = line.split_ascii_whitespace();
        let message = match words.next() {
            Some("hello") => number(words.next()).map(|version| Self::Hello { version }),
            Some("reset") => match words.next() {
                Some("low") => Some(Self::Reset { high: false }),
                Some("high") => Some(Self::Reset { high: true }),
                _ => None,
            },
            Some("transfer") => number(words.next())
                .zip(words.by_ref().map(parse_message).collect())
                .map(|(seq, messages)| Self::Transfer(Transfer { seq, messages })),
            _ => None,
        };
        message.filter(|_| words.next().is_none()).ok_or_else(|| Malformed(line.to_owned()))
    }
}

impl HostMessage {
    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        match self {
            Self::Hello { version } => format!("hello {version}\n"),
            Self::Chip => "chip\n".to_owned(),
            Self::Done { seq, read } => format!("done {seq} {}\n", hex(read)),
            Self::Nack { seq } => format!("nack {seq}\n"),
        }
    }

    pub fn parse(line: &str) -> Result<Self, Malformed> {
        let mut words = line.split_ascii_whitespace();
        let message = match words.next() {
            Some("hello") => number(words.next()).map(|version| Self::Hello { version }),
            Some("chip") => Some(Self::Chip),
            Some("done") => number(words.next())
                .zip(bytes(words.next().unwrap_or_default()))
                .map(|(seq, read)| Self::Done { seq, read }),
            Some("nack") => number(words.next()).map(|seq| Self::Nack { seq }),
            _ => None,
        };
        message.filter(|_| words.next().is_none()).ok_or_else(|| Malformed(line.to_owned()))
    }
}

fn parse_message(word: &str) -> Option<Message> {
    if let Some(data) = word.strip_prefix('w') {
        Some(Message::Write { addr: ADDRESS, data: bytes(data)? })
    } else {
        let len = word.strip_prefix('r')?.parse().ok().filter(|&len| len <= MAX_READ)?;
        Some(Message::Read { addr: ADDRESS, len })
    }
}

fn number(word: Option<&str>) -> Option<u32> {
    word?.parse().ok()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    let digits = hex.bytes().map(|digit| char::from(digit).to_digit(16));
    let digits: Vec<u8> = digits.map(|digit| Some(digit? as u8)).collect::<Option<_>>()?;
    let (pairs, rest) = digits.as_chunks();
    rest.is_empty().then(|| pairs.iter().map(|[high, low]| high << 4 | low).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(data: &[u8]) -> Message {
        Message::Write { addr: ADDRESS, data: data.to_vec() }
    }

    fn read(len: usize) -> Message {
        Message::Read { addr: ADDRESS, len }
    }

    #[test]
    fn messages_read_back_as_sent() {
        let transfer = Transfer { seq: 7, messages: vec![write(&[0x30]), read(2)] };
        let sent = GuestMessage::Transfer(transfer);
        assert_eq!(sent.line(), "transfer 7 w30 r2\n");
        for message in [
            sent,
            GuestMessage::Transfer(Transfer { seq: 8, messages: vec![write(&[])] }),
            GuestMessage::Hello { version: 1 },
            GuestMessage::Reset { high: false },
            GuestMessage::Reset { high: true },
        ] {
            assert_eq!(GuestMessage::parse(&message.line()), Ok(message));
        }
        for message in [
            HostMessage::Hello { version: 1 },
            HostMessage::Chip,
            HostMessage::Done { seq: 7, read: vec![0x02, 0x5f] },
            HostMessage::Done { seq: 8, read: Vec::new() },
            HostMessage::Nack { seq: 9 },
        ] {
            assert_eq!(HostMessage::parse(&message.line()), Ok(message));
        }
    }

    #[test]
    fn other_lines_are_refused() {
        for line in ["", "transfer", "transfer 1 x", "transfer 1 w3", "reset", "hello 1 2", "é"] {
            assert!(GuestMessage::parse(line).is_err(), "{line:?}");
        }
        for line in ["", "done", "done 1 0g", "done 1 00 00", "nack", "chip 1"] {
            assert!(HostMessage::parse(line).is_err(), "{line:?}");
        }
    }

    #[test]
    fn the_link_carries_transfers_to_the_chip_that_fit_a_line() {
        let transfer = |messages| Transfer { seq: u32::MAX, messages };
        assert!(carries(&transfer(vec![write(&[0; 131])])), "a full challenge");
        assert!(carries(&transfer(vec![write(&[0x31]), read(128)])), "a page of the certificate");
        assert!(carries(&transfer(vec![read(MAX_READ)])));
        assert!(!carries(&transfer(vec![read(MAX_READ), read(1)])));
        assert!(!carries(&transfer(vec![write(&[0; 600])])));
        assert!(!carries(&transfer(vec![Message::Read { addr: 0x11, len: 1 }])));
        let longest = HostMessage::Done { seq: u32::MAX, read: vec![0; MAX_READ] }.line();
        assert!(longest.len() <= MAX_LINE);
    }
}
