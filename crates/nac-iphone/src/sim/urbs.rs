//! The device's side of a USB/IP conversation: requests in, completions out.

use std::collections::{HashMap, VecDeque};
use std::io;

use nac_link::usbip::server::{Command, encode_ret_submit, encode_ret_unlink, read_command};
use nac_link::usbip::{Direction, URB_HEADER_LEN};
use nac_link::usbredir::Setup;

const STALL: i32 = -32;
const CANCELLED: i32 = -104;

/// What a simulated device does with its host's requests.
pub(super) trait Device {
    /// Answers a control request; `None` refuses it.
    fn control(&mut self, setup: Setup, data: &[u8]) -> Option<Vec<u8>>;
    /// Takes the data of an OUT endpoint.
    fn receive(&mut self, endpoint: u8, data: Vec<u8>);
    /// The next transfer an IN endpoint has.
    fn send(&mut self, endpoint: u8) -> Option<Vec<u8>>;
}

/// The requests under way with a device.
#[derive(Default)]
pub(super) struct Urbs {
    received: Vec<u8>,
    /// The reads waiting for data, by endpoint: their sequence numbers and lengths.
    reads: HashMap<u8, VecDeque<(u32, usize)>>,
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
                device.receive(request.endpoint, request.data);
                replies.extend(encode_ret_submit(sequence, 0, length, &[]));
            }
        }
        replies.extend(self.poll(device));
        replies
    }

    /// The completions of the reads the device has data for by now.
    pub fn poll(&mut self, device: &mut impl Device) -> Vec<u8> {
        let mut replies = Vec::new();
        for (&endpoint, reads) in &mut self.reads {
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

    /// Cancels a read; status 0 says that there was none left to cancel.
    fn unlink(&mut self, sequence: u32, target: u32) -> [u8; URB_HEADER_LEN] {
        let mut status = 0;
        for reads in self.reads.values_mut() {
            let before = reads.len();
            reads.retain(|&(read, _)| read != target);
            if reads.len() < before {
                status = CANCELLED;
            }
        }
        encode_ret_unlink(sequence, status)
    }
}
