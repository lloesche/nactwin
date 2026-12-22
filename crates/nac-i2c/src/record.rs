//! The device host's records: a transfer as the kernel hands it over, and the answer to it.
//!
//! All numbers little-endian. A transfer: `seq: u32, count: u16, reserved: u16`, then `count`
//! messages, each `addr: u16, flags: u16, len: u16, reserved: u16`, followed for a write (no
//! `I2C_M_RD` flag) by its `len` bytes. An answer: `seq: u32, status: u32` (0, or a positive
//! errno that fails the transfer), followed on success by the bytes of every read message in
//! order, and nothing else.

use thiserror::Error;

/// One transfer: messages to the bus, the reads among them waiting for their bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    /// The kernel's number of the transfer; the answer must carry it.
    pub seq: u32,
    pub messages: Vec<Message>,
}

/// One message of a transfer: a start (or repeated start) condition, an address, and bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// The firmware writes these bytes to the device at `addr`.
    Write { addr: u16, data: Vec<u8> },
    /// The firmware reads `len` bytes from the device at `addr`.
    Read { addr: u16, len: usize },
}

impl Message {
    /// The 7-bit address the message goes to.
    pub fn addr(&self) -> u16 {
        match self {
            Self::Write { addr, .. } | Self::Read { addr, .. } => *addr,
        }
    }
}

/// The answer to a transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Every message went through; the bytes of the reads, in order.
    Done { seq: u32, read: Vec<u8> },
    /// The transfer failed with this errno (e.g. no acknowledge).
    Failed { seq: u32, errno: u32 },
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RecordError {
    #[error("the transfer record ends early")]
    Truncated,
    #[error("the transfer record has {0} bytes after its last message")]
    Trailing(usize),
}

/// `I2C_M_RD`: the message reads.
const READ: u16 = 0x0001;

impl Transfer {
    /// A transfer record from the kernel.
    pub fn parse(record: &[u8]) -> Result<Self, RecordError> {
        let mut at = Reader(record);
        let seq = at.u32()?;
        let count = at.u16()?;
        at.u16()?;
        let mut messages = Vec::with_capacity(count.into());
        for _ in 0..count {
            let addr = at.u16()?;
            let flags = at.u16()?;
            let len = usize::from(at.u16()?);
            at.u16()?;
            messages.push(if flags & READ != 0 {
                Message::Read { addr, len }
            } else {
                Message::Write { addr, data: at.bytes(len)?.to_vec() }
            });
        }
        match at.0.len() {
            0 => Ok(Self { seq, messages }),
            trailing => Err(RecordError::Trailing(trailing)),
        }
    }
}

impl Answer {
    /// The transfer this answers.
    pub fn seq(&self) -> u32 {
        match self {
            Self::Done { seq, .. } | Self::Failed { seq, .. } => *seq,
        }
    }

    /// The answer as the kernel takes it.
    pub fn encode(&self) -> Vec<u8> {
        let (seq, status, read): (u32, u32, &[u8]) = match self {
            Self::Done { seq, read } => (*seq, 0, read),
            Self::Failed { seq, errno } => (*seq, *errno, &[]),
        };
        let mut record = Vec::with_capacity(8 + read.len());
        record.extend(seq.to_le_bytes());
        record.extend(status.to_le_bytes());
        record.extend(read);
        record
    }
}

/// Reads a record front to back.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], RecordError> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(RecordError::Truncated)?;
        self.0 = rest;
        Ok(head)
    }

    fn u16(&mut self) -> Result<u16, RecordError> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().expect("two bytes")))
    }

    fn u32(&mut self) -> Result<u32, RecordError> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().expect("four bytes")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A write of three bytes and a read of four, as the kernel records them.
    const WRITE_THEN_READ: [u8; 27] = [
        7, 0, 0, 0, 2, 0, 0, 0, // seq 7, two messages
        0x1c, 0, 0, 0, 3, 0, 0, 0, 0xf0, 0x00, 0x01, // write of three bytes
        0x1c, 0, 1, 0, 4, 0, 0, 0, // read of four
    ];

    #[test]
    fn a_transfer_is_read_from_its_record() {
        assert_eq!(
            Transfer::parse(&WRITE_THEN_READ),
            Ok(Transfer {
                seq: 7,
                messages: vec![
                    Message::Write { addr: 0x1c, data: vec![0xf0, 0x00, 0x01] },
                    Message::Read { addr: 0x1c, len: 4 },
                ],
            })
        );
    }

    #[test]
    fn malformed_records_are_refused() {
        assert_eq!(Transfer::parse(&WRITE_THEN_READ[..12]), Err(RecordError::Truncated));
        let longer = [&WRITE_THEN_READ[..], &[0]].concat();
        assert_eq!(Transfer::parse(&longer), Err(RecordError::Trailing(1)));
    }

    #[test]
    fn answers_carry_the_transfers_number() {
        let done = Answer::Done { seq: 7, read: vec![1, 2] };
        assert_eq!(done.encode(), [7, 0, 0, 0, 0, 0, 0, 0, 1, 2]);
        assert_eq!(Answer::Failed { seq: 7, errno: 6 }.encode(), [7, 0, 0, 0, 6, 0, 0, 0]);
    }
}
