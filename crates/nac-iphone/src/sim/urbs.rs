//! The device's side of a USB/IP conversation: requests in, completions out.

use std::collections::{HashMap, VecDeque};

use nac_link::usbip::{
    URB_HEADER_LEN, USBIP_CMD_SUBMIT, USBIP_CMD_UNLINK, USBIP_RET_SUBMIT, USBIP_RET_UNLINK,
};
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
        while self.received.len() >= URB_HEADER_LEN {
            let word = |at: usize| {
                u32::from_be_bytes(self.received[at..at + 4].try_into().expect("four bytes"))
            };
            let (command, sequence) = (word(0), word(4));
            if command == USBIP_CMD_UNLINK {
                replies.extend(self.unlink(sequence, word(20)));
                self.received.drain(..URB_HEADER_LEN);
                continue;
            }
            assert_eq!(command, USBIP_CMD_SUBMIT);
            let (is_in, endpoint, length) = (word(12) == 1, word(16) as u8, word(24) as usize);
            let end = URB_HEADER_LEN + if is_in { 0 } else { length };
            if self.received.len() < end {
                break;
            }
            let request: Vec<_> = self.received.drain(..end).collect();
            let data = &request[URB_HEADER_LEN..];
            if endpoint == 0 {
                let wire = &request[40..48];
                let short = |at: usize| u16::from_le_bytes([wire[at], wire[at + 1]]);
                let setup = Setup {
                    request_type: wire[0],
                    request: wire[1],
                    value: short(2),
                    index: short(4),
                    length: short(6),
                };
                replies.extend(match device.control(setup, data) {
                    Some(mut answer) if is_in => {
                        answer.truncate(length);
                        completion(sequence, 0, answer.len(), &answer)
                    }
                    Some(_) => completion(sequence, 0, length, &[]),
                    None => completion(sequence, STALL, 0, &[]),
                });
            } else if is_in {
                self.reads.entry(endpoint).or_default().push_back((sequence, length));
            } else {
                device.receive(endpoint, data.to_vec());
                replies.extend(completion(sequence, 0, length, &[]));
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
                replies.extend(completion(sequence, 0, data.len(), &data));
                reads.pop_front();
            }
        }
        replies
    }

    /// Cancels a read; status 0 says that there was none left to cancel.
    fn unlink(&mut self, sequence: u32, target: u32) -> Vec<u8> {
        let mut status = 0;
        for reads in self.reads.values_mut() {
            let before = reads.len();
            reads.retain(|&(read, _)| read != target);
            if reads.len() < before {
                status = CANCELLED;
            }
        }
        reply(USBIP_RET_UNLINK, sequence, status, 0)
    }
}

fn completion(sequence: u32, status: i32, length: usize, data: &[u8]) -> Vec<u8> {
    [&reply(USBIP_RET_SUBMIT, sequence, status, length), data].concat()
}

fn reply(command: u32, sequence: u32, status: i32, length: usize) -> Vec<u8> {
    let mut reply = vec![0; URB_HEADER_LEN];
    reply[..4].copy_from_slice(&command.to_be_bytes());
    reply[4..8].copy_from_slice(&sequence.to_be_bytes());
    reply[20..24].copy_from_slice(&status.to_be_bytes());
    reply[24..28].copy_from_slice(&(length as u32).to_be_bytes());
    reply
}
