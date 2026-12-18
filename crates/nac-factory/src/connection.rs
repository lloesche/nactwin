//! The FTP server's connections as streams of bytes, without the sockets: command lines read
//! from the control connection, replies queued for it, and a file's download on the data
//! connection. A socket may take less than it is given; what it didn't take waits for the next
//! step, in order.

use std::io;

/// The longest command line, its line break included. A longer one is dropped.
pub(crate) const MAX_LINE: usize = 512;

/// What the control connection's bytes make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Line {
    /// A command line, its line break included.
    Command(String),
    /// A line longer than [`MAX_LINE`], dropped up to its line break.
    TooLong,
}

/// Splits the control connection's bytes into lines.
#[derive(Debug, Default)]
pub(crate) struct LineReader {
    line: Vec<u8>,
    /// The line has grown past [`MAX_LINE`]: the rest of it is dropped.
    too_long: bool,
}

impl LineReader {
    /// Takes the next byte; the line it ends, if it is a line break.
    pub fn push(&mut self, byte: u8) -> Option<Line> {
        if !self.too_long {
            self.line.push(byte);
        }
        if byte == b'\n' {
            let line = String::from_utf8_lossy(&self.line).into_owned();
            self.line.clear();
            return Some(if std::mem::take(&mut self.too_long) {
                Line::TooLong
            } else {
                Line::Command(line)
            });
        }
        if self.line.len() >= MAX_LINE {
            self.line.clear();
            self.too_long = true;
        }
        None
    }
}

/// The replies yet to be sent on the control connection, in order.
#[derive(Debug, Default)]
pub(crate) struct Outbox {
    bytes: Vec<u8>,
}

impl Outbox {
    pub fn queue(&mut self, reply: &str) {
        self.bytes.extend_from_slice(reply.as_bytes());
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Offers what is queued to `send`, which returns how much of it it took; the rest stays.
    pub fn flush(&mut self, send: impl FnOnce(&[u8]) -> io::Result<usize>) -> io::Result<()> {
        if !self.bytes.is_empty() {
            let sent = send(&self.bytes)?;
            self.bytes.drain(..sent.min(self.bytes.len()));
        }
        Ok(())
    }
}

/// The data connection, as a [`Download`] uses it.
pub(crate) trait DataConnection {
    /// The client is connected and the connection still sends.
    fn may_send(&self) -> bool;
    /// Sends what of `data` the connection takes now; returns how much that is.
    fn send(&mut self, data: &[u8]) -> io::Result<usize>;
    /// Closes the connection once what it took is sent.
    fn close(&mut self);
    /// The connection is closed on the server's side: all it took, and the close, arrived.
    fn is_closed(&self) -> bool;
}

/// A file on its way over the data connection.
#[derive(Debug)]
pub(crate) struct Download {
    content: Vec<u8>,
    sent: usize,
    closing: bool,
}

impl Download {
    pub fn new(content: Vec<u8>) -> Self {
        Self { content, sent: 0, closing: false }
    }

    /// Sends what `data` takes of the rest, and closes it once it took everything. True once
    /// the content arrived and the connection is closed: the transfer is complete.
    pub fn step(&mut self, data: &mut impl DataConnection) -> io::Result<bool> {
        if self.closing {
            return Ok(data.is_closed());
        }
        if !data.may_send() {
            return Ok(false);
        }
        if self.sent < self.content.len() {
            self.sent += data.send(&self.content[self.sent..])?;
        }
        if self.sent == self.content.len() {
            data.close();
            self.closing = true;
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(reader: &mut LineReader, bytes: &[u8]) -> Vec<Line> {
        bytes.iter().filter_map(|&byte| reader.push(byte)).collect()
    }

    #[test]
    fn command_lines_are_split_at_their_line_breaks() {
        let mut reader = LineReader::default();
        assert_eq!(
            lines(&mut reader, b"USER anonymous\r\nPA"),
            [Line::Command("USER anonymous\r\n".into())]
        );
        assert_eq!(lines(&mut reader, b"SS x\r\n"), [Line::Command("PASS x\r\n".into())]);
    }

    #[test]
    fn a_line_too_long_is_dropped_up_to_its_line_break() {
        let mut reader = LineReader::default();
        let longest = format!("RETR {}\r\n", "a".repeat(MAX_LINE - 7));
        assert_eq!(lines(&mut reader, longest.as_bytes()), [Line::Command(longest.clone())]);

        let long = format!("RETR {}\r\nNOOP\r\n", "a".repeat(10 * MAX_LINE));
        assert_eq!(
            lines(&mut reader, long.as_bytes()),
            [Line::TooLong, Line::Command("NOOP\r\n".into())]
        );
        let just_over = format!("RETR {}\r\n", "a".repeat(MAX_LINE - 6));
        assert_eq!(lines(&mut reader, just_over.as_bytes()), [Line::TooLong]);
    }

    #[test]
    fn what_a_send_didnt_take_is_sent_next_in_order() {
        let mut outbox = Outbox::default();
        outbox.queue("150 Sending\r\n");
        outbox.queue("226 Transfer complete\r\n");
        let mut sent = Vec::new();
        while !outbox.is_empty() {
            outbox
                .flush(|bytes| {
                    let taken = bytes.len().min(5);
                    sent.extend_from_slice(&bytes[..taken]);
                    Ok(taken)
                })
                .unwrap();
        }
        assert_eq!(sent, b"150 Sending\r\n226 Transfer complete\r\n");
    }

    /// A data connection taking at most `room` bytes a step, its close arriving a step later.
    #[derive(Default)]
    struct Fake {
        connected: bool,
        room: usize,
        received: Vec<u8>,
        closing: bool,
        closed: bool,
    }

    impl DataConnection for Fake {
        fn may_send(&self) -> bool {
            self.connected && !self.closing
        }

        fn send(&mut self, data: &[u8]) -> io::Result<usize> {
            let taken = data.len().min(self.room);
            self.received.extend_from_slice(&data[..taken]);
            Ok(taken)
        }

        fn close(&mut self) {
            self.closing = true;
        }

        fn is_closed(&self) -> bool {
            self.closed
        }
    }

    #[test]
    fn a_download_completes_once_all_is_sent_and_the_connection_closed() {
        let content: Vec<u8> = (0..100).collect();
        let mut download = Download::new(content.clone());
        let mut data = Fake { room: 30, ..Fake::default() };
        assert!(!download.step(&mut data).unwrap(), "waits for the client");
        data.connected = true;
        for _ in 0..4 {
            assert!(!download.step(&mut data).unwrap());
        }
        assert_eq!(data.received, content);
        assert!(data.closing);
        assert!(!download.step(&mut data).unwrap(), "the close hasn't arrived");
        data.closed = true;
        assert!(download.step(&mut data).unwrap());
    }

    #[test]
    fn an_empty_file_closes_the_connection_at_once() {
        let mut download = Download::new(Vec::new());
        let mut data = Fake { connected: true, ..Fake::default() };
        assert!(!download.step(&mut data).unwrap());
        assert!(data.closing);
        data.closed = true;
        assert!(download.step(&mut data).unwrap());
    }
}
