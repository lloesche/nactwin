//! An Ethernet link carried by a QEMU `stream` netdev, as a [`smoltcp`] device: what a stack on
//! one end of the factory link (the station's, or a test's unit) sends and receives through.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::TcpStream;
use std::time::Duration;

use nac_link::netdev::{FrameBuffer, stream_frame};
use nac_link::socket::read_within;
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

/// The link: the stream, the frames read from it that wait for the stack, and those the stack
/// sent that wait to be written.
pub(crate) struct StreamLink {
    stream: TcpStream,
    read_limit: Duration,
    incoming: FrameBuffer,
    received: VecDeque<Vec<u8>>,
    to_send: Vec<Vec<u8>>,
}

impl StreamLink {
    /// The link on `stream`, of which [`read_stream`](Self::read_stream) waits at most
    /// `read_limit` for data.
    pub fn new(stream: TcpStream, read_limit: Duration) -> Self {
        Self {
            stream,
            read_limit,
            incoming: FrameBuffer::default(),
            received: VecDeque::new(),
            to_send: Vec::new(),
        }
    }

    /// Reads what the stream has, waiting at most the read limit, for the stack to receive.
    /// False once the other end has closed the stream, or gone (QEMU ended).
    pub fn read_stream(&mut self) -> io::Result<bool> {
        let mut buffer = [0; 1 << 16];
        match read_within(&self.stream, &mut buffer, self.read_limit) {
            Ok(None) => {}
            Ok(Some(0)) => return Ok(false),
            Ok(Some(read)) => self.incoming.extend(&buffer[..read]),
            Err(err) if gone(&err) => return Ok(false),
            Err(err) => return Err(err),
        }
        while let Some(frame) = self.incoming.next_frame().map_err(io::Error::other)? {
            self.received.push_back(frame);
        }
        Ok(true)
    }

    /// Writes the frames the stack has sent to the stream. False once the other end has gone.
    pub fn write_stream(&mut self) -> io::Result<bool> {
        for frame in self.to_send.drain(..) {
            match self.stream.write_all(&stream_frame(&frame)) {
                Ok(()) => {}
                Err(err) if gone(&err) => return Ok(false),
                Err(err) => return Err(err),
            }
        }
        Ok(true)
    }
}

/// Whether `err` says the stream's other end has gone: QEMU ended, as when the unit is
/// switched off.
fn gone(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    )
}

pub(crate) struct Received(Vec<u8>);
pub(crate) struct ToSend<'a>(&'a mut Vec<Vec<u8>>);

impl RxToken for Received {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl TxToken for ToSend<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0; len];
        let result = f(&mut frame);
        self.0.push(frame);
        result
    }
}

impl Device for StreamLink {
    type RxToken<'a> = Received;
    type TxToken<'a> = ToSend<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Received, ToSend<'_>)> {
        let frame = self.received.pop_front()?;
        Some((Received(frame), ToSend(&mut self.to_send)))
    }

    fn transmit(&mut self, _: Instant) -> Option<ToSend<'_>> {
        Some(ToSend(&mut self.to_send))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ethernet;
        capabilities.max_transmission_unit = 1514;
        capabilities
    }
}
