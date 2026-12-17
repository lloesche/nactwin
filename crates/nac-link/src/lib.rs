//! The framing of the emulator's host links.
//!
//! An emulated component that the host drives (the vehicle controller, the touchscreen) has a
//! link of its own: a byte stream between the host (a TCP connection) and the component's guest
//! daemon (a virtio serial port). Every link carries text lines, one message each, ending in
//! `\n`: easy to read in a log and to type into a raw TCP client. What the lines mean is each
//! component's protocol; this crate only cuts the stream into lines.

/// The longest line, newline included.
pub const MAX_LINE: usize = 1024;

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

#[cfg(test)]
mod tests {
    use super::*;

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
