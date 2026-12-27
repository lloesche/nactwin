//! The framing of the emulator's host links.
//!
//! An emulated component that the host drives (the vehicle controller, the touchscreen) has a
//! link of its own: a byte stream between the host (a TCP connection) and the component's guest
//! daemon (a virtio serial port). Every link carries text lines, one message each, ending in
//! `\n`: easy to read in a log and to type into a raw TCP client. What the lines mean is each
//! component's protocol; this crate cuts the stream into lines ([`LineBuffer`]), keeps the
//! host's end connected ([`LinkClient`]) and counts what passes ([`traffic`]).
//!
//! An emulated network link (the telematics box's, the factory's) carries Ethernet frames
//! instead, over a QEMU `stream` netdev: [`netdev`] frames them.
//!
//! Emulated or passed-through USB devices (`nac-atb`, `nac-usb`) attach to QEMU's `usb-redir`
//! device over a loopback TCP stream: [`usbredir`] implements that wire protocol. What is a USB
//! device to the host speaks USB/IP ([`usbip`]): a physical device the host's USB/IP server
//! shares, and the head unit itself in its device role, over the [`gadget_link`].
//! [`usb_descriptor`] reads what either says it is.
//!
//! Blocking waits across the host crates share [`deadline::Stop`] and [`deadline::Deadline`] so
//! every wait is bounded and ends promptly on shutdown. Reads that wait only so long and then go on
//! with the same connection use [`socket`], not the socket's receive timeout.

mod client;
pub mod deadline;
pub mod gadget_link;
pub mod gate;
pub mod netdev;
pub mod socket;
pub mod traffic;
pub mod usb_descriptor;
pub mod usbip;
pub mod usbredir;
mod usbredir_link;

pub use client::LinkClient;
pub use deadline::{Deadline, Stop};
pub use traffic::Traffic;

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

/// Helpers for tests of links.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use std::io;
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::{Duration, Instant};

    /// How long [`accept`] waits: long enough for a busy machine, as only a failing test waits
    /// this long.
    const ACCEPT_LIMIT: Duration = Duration::from_secs(30);

    /// The next connection to `listener`; panics if none comes. Tests use this in place of
    /// [`TcpListener::accept`], which could wait for good, and with it whoever joins its thread.
    /// The listener stays non-blocking; the connection is blocking.
    pub fn accept(listener: &TcpListener) -> TcpStream {
        accept_within(listener, ACCEPT_LIMIT).expect("a client connects")
    }

    /// The next connection to `listener`, if one comes within `limit`. For clients that may give
    /// up while they connect: on macOS such a connection never reaches the listener.
    pub fn accept_within(listener: &TcpListener, limit: Duration) -> Option<TcpStream> {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + limit;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    return Some(stream);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("accepting a connection: {err}"),
            }
        }
    }

    /// Waits up to five seconds for `condition`, which a link's thread makes true; panics
    /// after that.
    pub fn wait_for(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_waits_for_a_client_only_so_long() {
        use std::io::Read;
        use std::net::{TcpListener, TcpStream};
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(testing::accept_within(&listener, Duration::from_millis(20)).is_none());
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut accepted = testing::accept(&listener);
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(client);
        });
        assert_eq!(accepted.read(&mut [0]).unwrap(), 0, "the connection blocks until it closes");
        closing.join().unwrap();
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
