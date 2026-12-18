//! What goes over a host link, counted: messages and bytes each way.
//!
//! The link's own threads count as they send and receive (an atomic add, no lock, nothing
//! allocated); anyone holding the [`Traffic`] reads the running totals, e.g. to show the link's
//! activity. Directions are the host's: `sent` goes to the emulated unit, `received` comes from
//! it.

use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};

/// The traffic of a link both ways.
#[derive(Debug, Default)]
pub struct Traffic {
    /// From the host to the emulated unit.
    pub sent: Counter,
    /// From the emulated unit to the host.
    pub received: Counter,
}

/// A running count of messages and their bytes, one way.
#[derive(Debug, Default)]
pub struct Counter {
    messages: AtomicU64,
    bytes: AtomicU64,
}

/// A [`Counter`]'s totals at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Total {
    pub messages: u64,
    pub bytes: u64,
}

impl Counter {
    /// Writes one message to `writer`, counting it once written.
    pub fn write_all(&self, writer: &mut impl Write, message: &[u8]) -> io::Result<()> {
        writer.write_all(message)?;
        self.messages.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(message.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Counts what arrived: `bytes` as read, and the `messages` they completed (a message may
    /// take several reads, and a read complete several; a byte stream has none).
    pub fn arrived(&self, bytes: usize, messages: usize) {
        self.messages.fetch_add(messages as u64, Ordering::Relaxed);
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn total(&self) -> Total {
        Total {
            messages: self.messages.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_messages_and_bytes() {
        let traffic = Traffic::default();
        let mut written = Vec::new();
        traffic.sent.write_all(&mut written, b"hello 1\n").unwrap();
        traffic.sent.write_all(&mut written, b"x\n").unwrap();
        assert_eq!(written, b"hello 1\nx\n");
        assert_eq!(traffic.sent.total(), Total { messages: 2, bytes: 10 });

        traffic.received.arrived(100, 0);
        traffic.received.arrived(20, 3);
        assert_eq!(traffic.received.total(), Total { messages: 3, bytes: 120 });
    }

    #[test]
    fn a_failed_write_is_not_counted() {
        let counter = Counter::default();
        let mut full: &mut [u8] = &mut [0; 2];
        assert!(counter.write_all(&mut full, b"too long").is_err());
        assert_eq!(counter.total(), Total::default());
    }
}
