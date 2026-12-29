//! The device's side of a USB/IP conversation: requests in, completions out.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use nac_link::usbip::server::{Command, encode_ret_submit, encode_ret_unlink, read_command};
use nac_link::usbip::{Direction, URB_HEADER_LEN};
use nac_link::usbredir::Setup;

const STALL: i32 = -32;
const CANCELLED: i32 = -104;

/// What a simulated device does with its host's requests.
pub(super) trait Device {
    /// Answers a control request; `None` refuses it.
    fn control(&mut self, setup: Setup, data: &[u8]) -> Option<Vec<u8>>;
    /// Whether it never answers a control request, not even with a refusal.
    fn ignores(&self, _: Setup) -> bool {
        false
    }
    /// Whether an OUT endpoint takes data now; what it is sent waits otherwise.
    fn accepts(&mut self, _: u8) -> bool {
        true
    }
    /// Whether an endpoint, IN with bit 7, refuses all transfers.
    fn stalls(&self, _: u8) -> bool {
        false
    }
    /// Takes the data of an OUT endpoint.
    fn receive(&mut self, endpoint: u8, data: Vec<u8>);
    /// The next transfer an IN endpoint has.
    fn send(&mut self, endpoint: u8) -> Option<Vec<u8>>;
}

/// How long a device waits for its host before it looks whether something else is due.
const TICK: Duration = Duration::from_millis(5);

/// What a device's host sends, read by a thread of its own: on Windows, a read with a time limit can
/// lose what comes as it runs out. Dropping it closes the connection.
pub(super) struct Incoming {
    connection: TcpStream,
    data: Receiver<Vec<u8>>,
}

impl Incoming {
    pub fn new(connection: &TcpStream) -> io::Result<Self> {
        let (sender, data) = mpsc::channel();
        let mut reader = connection.try_clone()?;
        thread::spawn(move || {
            let mut buffer = vec![0; 64 * 1024];
            while let Ok(read @ 1..) = reader.read(&mut buffer)
                && sender.send(buffer[..read].to_vec()).is_ok()
            {}
        });
        Ok(Self { connection: connection.try_clone()?, data })
    }

    /// The next data, nothing if none came for a moment; `None` once the connection is closed.
    pub fn next(&self) -> Option<Vec<u8>> {
        match self.data.recv_timeout(TICK) {
            Ok(data) => Some(data),
            Err(RecvTimeoutError::Timeout) => Some(Vec::new()),
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}

/// The requests under way with a device.
#[derive(Default)]
pub(super) struct Urbs {
    received: Vec<u8>,
    /// The reads waiting for data, by endpoint: their sequence numbers and lengths.
    reads: HashMap<u8, VecDeque<(u32, usize)>>,
    /// The writes waiting to be taken, by endpoint: their sequence numbers and data.
    writes: HashMap<u8, VecDeque<(u32, Vec<u8>)>>,
}

impl Urbs {
    /// Takes in the host's bytes; returns the completions they bring about.
    pub fn feed(&mut self, device: &mut impl Device, bytes: &[u8]) -> Vec<u8> {
        self.received.extend_from_slice(bytes);
        let mut replies = Vec::new();
        loop {
            let mut rest = &self.received[..];
            let command = match read_command(&mut rest) {
                Ok(command) => command,
                // What isn't there whole yet stays for the next time.
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(err) => panic!("the host's request: {err}"),
            };
            let used = self.received.len() - rest.len();
            self.received.drain(..used);
            let request = match command {
                Command::Submit(request) => request,
                Command::Unlink(unlink) => {
                    replies.extend(self.unlink(unlink.seqnum, unlink.unlink_seqnum));
                    continue;
                }
            };
            let (sequence, length) = (request.seqnum, request.transfer_buffer_length as usize);
            if request.endpoint == 0 {
                let setup = Setup::from_wire(request.setup);
                if device.ignores(setup) {
                    continue;
                }
                replies.extend(match device.control(setup, &request.data) {
                    Some(mut answer) if request.direction == Direction::In => {
                        answer.truncate(length);
                        encode_ret_submit(sequence, 0, answer.len(), &answer)
                    }
                    Some(_) => encode_ret_submit(sequence, 0, length, &[]),
                    None => encode_ret_submit(sequence, STALL, 0, &[]),
                });
            } else if request.direction == Direction::In {
                self.reads.entry(request.endpoint).or_default().push_back((sequence, length));
            } else {
                let writes = self.writes.entry(request.endpoint).or_default();
                writes.push_back((sequence, request.data));
            }
        }
        replies.extend(self.poll(device));
        replies
    }

    /// The completions of the writes the device takes by now, and of the reads it has data for.
    pub fn poll(&mut self, device: &mut impl Device) -> Vec<u8> {
        let mut replies = Vec::new();
        for (&endpoint, writes) in &mut self.writes {
            if device.stalls(endpoint) {
                let refused = writes.drain(..);
                replies.extend(refused.flat_map(|(it, _)| encode_ret_submit(it, STALL, 0, &[])));
            }
            while !writes.is_empty()
                && device.accepts(endpoint)
                && let Some((sequence, data)) = writes.pop_front()
            {
                replies.extend(encode_ret_submit(sequence, 0, data.len(), &[]));
                device.receive(endpoint, data);
            }
        }
        for (&endpoint, reads) in &mut self.reads {
            if device.stalls(0x80 | endpoint) {
                let refused = reads.drain(..);
                replies.extend(refused.flat_map(|(it, _)| encode_ret_submit(it, STALL, 0, &[])));
            }
            while let Some(&(sequence, length)) = reads.front()
                && let Some(data) = device.send(endpoint)
            {
                assert!(data.len() <= length, "a transfer larger than the host's read");
                replies.extend(encode_ret_submit(sequence, 0, data.len(), &data));
                reads.pop_front();
            }
        }
        replies
    }

    /// Cancels a read or write; status 0 says that there was none left to cancel.
    fn unlink(&mut self, sequence: u32, target: u32) -> [u8; URB_HEADER_LEN] {
        let mut status = 0;
        for reads in self.reads.values_mut() {
            let before = reads.len();
            reads.retain(|&(read, _)| read != target);
            if reads.len() < before {
                status = CANCELLED;
            }
        }
        for writes in self.writes.values_mut() {
            let before = writes.len();
            writes.retain(|&(write, _)| write != target);
            if writes.len() < before {
                status = CANCELLED;
            }
        }
        encode_ret_unlink(sequence, status)
    }
}
