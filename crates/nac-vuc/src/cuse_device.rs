//! A VUC character device as the firmware sees it: each read returns one frame, each write is
//! one frame, `poll` tells whether a frame is waiting.
//!
//! [`MessageDevice`] answers the kernel's CUSE requests (see [`nac_cuse`]) and keeps what
//! that needs: the open handles, the frames waiting for each, the reads and polls waiting for a
//! frame. It does no I/O itself: every call returns the answers to write to `/dev/cuse`, and
//! what the firmware did ([`DeviceEvent`]) for the VUC to act on.

use std::collections::{BTreeMap, VecDeque};

use nac_cuse::{self as cuse, Device, Operation, Request, errno, events};

/// Frames waiting for a handle beyond this are dropped, oldest first: a reader that stopped
/// reading mustn't make the VUC hoard memory.
const QUEUE_LIMIT: usize = 64;

/// What the firmware did with a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    /// The device was created: it can be opened now.
    Created,
    Opened {
        handle: u64,
    },
    /// The firmware wrote a frame.
    Wrote {
        handle: u64,
        frame: Vec<u8>,
    },
    Released {
        handle: u64,
    },
}

/// The outcome of a request: answers for the kernel and events for the VUC.
pub type Outcome = cuse::Outcome<DeviceEvent>;

/// One message device, e.g. `/dev/vuc_sys`.
#[derive(Debug)]
pub struct MessageDevice {
    name: String,
    max_frame: usize,
    next_handle: u64,
    handles: BTreeMap<u64, Handle>,
}

#[derive(Debug, Default)]
struct Handle {
    frames: VecDeque<Vec<u8>>,
    /// Blocked reads: request and size, oldest first.
    reads: VecDeque<(u64, u32)>,
    /// Pollers to wake when a frame arrives.
    pollers: Vec<u64>,
}

impl MessageDevice {
    /// The device `/dev/<name>`, whose writes are frames of up to `max_frame` bytes.
    pub fn new(name: impl Into<String>, max_frame: usize) -> Self {
        Self { name: name.into(), max_frame, next_handle: 1, handles: BTreeMap::new() }
    }

    /// Sends `frame` to every open handle: a waiting read gets it right away, pollers are
    /// woken, otherwise it waits for the next read.
    pub fn send(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        self.handles.values_mut().flat_map(|open| open.deliver(frame)).collect()
    }

    /// Sends `frame` to the open handle `handle` alone, as [`send`](Self::send) does; a
    /// handle closed meanwhile gets nothing.
    pub fn send_to(&mut self, handle: u64, frame: &[u8]) -> Vec<Vec<u8>> {
        self.handles.get_mut(&handle).map(|open| open.deliver(frame)).unwrap_or_default()
    }
}

impl Device for MessageDevice {
    type Event = DeviceEvent;

    fn name(&self) -> &str {
        &self.name
    }

    fn handle(&mut self, request: &Request) -> Outcome {
        let unique = request.unique;
        let mut outcome = Outcome::default();
        let answer = match request.operation {
            Operation::Init { minor, .. } => {
                outcome.events.push(DeviceEvent::Created);
                Some(cuse::init_reply(unique, minor, 0, &self.name))
            }
            Operation::Open => {
                let handle = self.next_handle;
                self.next_handle += 1;
                self.handles.insert(handle, Handle::default());
                outcome.events.push(DeviceEvent::Opened { handle });
                Some(cuse::open_reply(unique, handle))
            }
            Operation::Read { handle, size, nonblocking } => match self.handles.get_mut(&handle) {
                None => Some(cuse::error_reply(unique, errno::EINVAL)),
                Some(open) => match open.frames.pop_front() {
                    Some(frame) => Some(cuse::read_reply(unique, truncated(&frame, size))),
                    None if nonblocking => Some(cuse::error_reply(unique, errno::EAGAIN)),
                    None => {
                        open.reads.push_back((unique, size));
                        None
                    }
                },
            },
            Operation::Write { handle, data } => {
                // An unknown handle, or more than a frame: the driver refuses both.
                if !self.handles.contains_key(&handle) || data.len() > self.max_frame {
                    Some(cuse::error_reply(unique, errno::EINVAL))
                } else {
                    outcome.events.push(DeviceEvent::Wrote { handle, frame: data.to_vec() });
                    Some(cuse::write_reply(unique, data.len() as u32))
                }
            }
            Operation::Poll { handle, notify } => match self.handles.get_mut(&handle) {
                None => Some(cuse::error_reply(unique, errno::EINVAL)),
                Some(open) => {
                    let mut ready = events::WRITABLE;
                    if !open.frames.is_empty() {
                        ready |= events::READABLE;
                    } else if let Some(poller) = notify {
                        open.pollers.push(poller);
                    }
                    Some(cuse::poll_reply(unique, ready))
                }
            },
            Operation::Flush { .. } => Some(cuse::empty_reply(unique)),
            Operation::Release { handle } => {
                self.handles.remove(&handle);
                outcome.events.push(DeviceEvent::Released { handle });
                Some(cuse::empty_reply(unique))
            }
            Operation::Interrupt { unique: interrupted } => {
                // A read that was answered meanwhile is no longer waiting: nothing to do.
                self.handles.values_mut().find_map(|open| {
                    let position = open.reads.iter().position(|(read, _)| *read == interrupted)?;
                    open.reads.remove(position);
                    Some(cuse::error_reply(interrupted, errno::EINTR))
                })
            }
            // The driver's channels take no ioctls.
            Operation::Ioctl { .. } | Operation::Other { .. } => {
                Some(cuse::error_reply(unique, errno::ENOSYS))
            }
        };
        outcome.answers.extend(answer);
        outcome
    }
}

impl Handle {
    /// Answers a waiting read with `frame`, or queues it and wakes the pollers; returns the
    /// answers.
    fn deliver(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        if let Some((unique, size)) = self.reads.pop_front() {
            return vec![cuse::read_reply(unique, truncated(frame, size))];
        }
        if self.frames.len() == QUEUE_LIMIT {
            self.frames.pop_front();
        }
        self.frames.push_back(frame.to_vec());
        self.pollers.drain(..).map(cuse::poll_wakeup).collect()
    }
}

/// A read of `size` bytes gets that much of the frame; the rest is lost, as with a datagram.
fn truncated(frame: &[u8], size: u32) -> &[u8] {
    &frame[..frame.len().min(size as usize)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use nac_cuse::opcode::{CUSE_INIT, INTERRUPT, IOCTL, OPEN, POLL, READ, RELEASE, WRITE};
    use nac_cuse::testing::{ioctl_in, poll_in, read_in, request, write_in};

    fn call(device: &mut MessageDevice, opcode: u32, unique: u64, args: &[u8]) -> Outcome {
        device.handle(&Request::parse(&request(opcode, unique, args)).unwrap())
    }

    /// A device with one handle open; returns the handle.
    fn opened() -> (MessageDevice, u64) {
        let mut device = MessageDevice::new("vuc_test", 8);
        let outcome = call(&mut device, OPEN, 1, &[0; 8]);
        let [DeviceEvent::Opened { handle }] = outcome.events[..] else { panic!("{outcome:?}") };
        (device, handle)
    }

    /// The data of a read answer.
    fn data(answer: &[u8]) -> &[u8] {
        assert_eq!(&answer[4..8], &[0; 4], "an error answer");
        &answer[16..]
    }

    fn error(answer: &[u8]) -> i32 {
        -i32::from_le_bytes(answer[4..8].try_into().unwrap())
    }

    fn unique(answer: &[u8]) -> u64 {
        u64::from_le_bytes(answer[8..16].try_into().unwrap())
    }

    #[test]
    fn init_creates_the_named_device() {
        let mut device = MessageDevice::new("vuc_sys", 251);
        let outcome =
            call(&mut device, CUSE_INIT, 1, &[7, 0, 0, 0, 39, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(outcome.events, [DeviceEvent::Created]);
        assert!(outcome.answers[0].ends_with(b"DEVNAME=vuc_sys\0"));
    }

    #[test]
    fn a_waiting_frame_is_read_one_at_a_time() {
        let (mut device, handle) = opened();
        assert!(device.send(b"\x01\x02\x02").is_empty(), "nobody is reading yet");
        device.send(b"\x01\x02\x03");
        let first = call(&mut device, READ, 2, &read_in(handle, 251, 0));
        assert_eq!(data(&first.answers[0]), b"\x01\x02\x02");
        let second = call(&mut device, READ, 3, &read_in(handle, 2, 0));
        assert_eq!(data(&second.answers[0]), b"\x01\x02", "truncated to the read's size");
    }

    #[test]
    fn a_blocked_read_gets_the_next_frame() {
        let (mut device, handle) = opened();
        assert!(call(&mut device, READ, 7, &read_in(handle, 251, 0)).answers.is_empty());
        let answers = device.send(b"\x01\x02\x02");
        assert_eq!((unique(&answers[0]), data(&answers[0])), (7, &b"\x01\x02\x02"[..]));
        assert!(device.send(b"\x01\x02\x01").is_empty(), "queued for the next read");
    }

    #[test]
    fn a_nonblocking_read_without_a_frame_fails() {
        let (mut device, handle) = opened();
        let outcome = call(&mut device, READ, 2, &read_in(handle, 251, 0o4000));
        assert_eq!(error(&outcome.answers[0]), errno::EAGAIN);
    }

    #[test]
    fn an_interrupted_read_is_answered_once() {
        let (mut device, handle) = opened();
        call(&mut device, READ, 7, &read_in(handle, 251, 0));
        let outcome = call(&mut device, INTERRUPT, 8, &7u64.to_le_bytes());
        assert_eq!((unique(&outcome.answers[0]), error(&outcome.answers[0])), (7, errno::EINTR));
        assert!(call(&mut device, INTERRUPT, 9, &7u64.to_le_bytes()).answers.is_empty());
        assert!(device.send(b"\x01").is_empty(), "the frame waits, nobody reads");
    }

    #[test]
    fn writes_are_frames() {
        let (mut device, handle) = opened();
        let outcome = call(&mut device, WRITE, 2, &write_in(handle, b"\xc1\x03\x02"));
        assert_eq!(
            outcome.events,
            [DeviceEvent::Wrote { handle, frame: b"\xc1\x03\x02".to_vec() }]
        );
        assert_eq!(&outcome.answers[0][16..20], &3u32.to_le_bytes());
        let too_long = call(&mut device, WRITE, 3, &write_in(handle, &[0; 9]));
        assert_eq!(error(&too_long.answers[0]), errno::EINVAL);
        assert!(too_long.events.is_empty());
    }

    #[test]
    fn pollers_learn_of_a_frame() {
        let (mut device, handle) = opened();
        let idle = call(&mut device, POLL, 2, &poll_in(handle, 99, 1));
        assert_eq!(&idle.answers[0][16..20], &events::WRITABLE.to_le_bytes());
        let answers = device.send(b"\x01");
        assert_eq!(answers.len(), 1, "queued, and the poller woken");
        assert_eq!(&answers[0][16..24], &99u64.to_le_bytes());
        let ready = call(&mut device, POLL, 3, &poll_in(handle, 99, 1));
        assert_eq!(&ready.answers[0][16..20], &(events::WRITABLE | events::READABLE).to_le_bytes());
    }

    #[test]
    fn every_handle_gets_every_frame_and_closed_ones_none() {
        let (mut device, first) = opened();
        let second = match call(&mut device, OPEN, 2, &[0; 8]).events[..] {
            [DeviceEvent::Opened { handle }] => handle,
            _ => panic!(),
        };
        assert_ne!(first, second);
        let release = call(&mut device, RELEASE, 3, &[&first.to_le_bytes()[..], &[0; 16]].concat());
        assert_eq!(release.events, [DeviceEvent::Released { handle: first }]);
        device.send(b"\x01");
        let read = call(&mut device, READ, 4, &read_in(first, 8, 0));
        assert_eq!(error(&read.answers[0]), errno::EINVAL);
        let read = call(&mut device, READ, 5, &read_in(second, 8, 0));
        assert_eq!(data(&read.answers[0]), b"\x01");
    }

    #[test]
    fn a_frame_for_one_handle_reaches_no_other() {
        let (mut device, first) = opened();
        let second = match call(&mut device, OPEN, 2, &[0; 8]).events[..] {
            [DeviceEvent::Opened { handle }] => handle,
            _ => panic!(),
        };
        call(&mut device, READ, 3, &read_in(first, 8, 0));
        let answers = device.send_to(second, b"\x01\x02\x02");
        assert!(answers.is_empty(), "queued for the second, the first's read still waits");
        let read = call(&mut device, READ, 4, &read_in(second, 8, 0));
        assert_eq!(data(&read.answers[0]), b"\x01\x02\x02");
        assert!(device.send_to(99, b"\x01").is_empty(), "a closed handle gets nothing");
    }

    #[test]
    fn a_reader_that_stopped_reading_keeps_only_the_latest_frames() {
        let (mut device, handle) = opened();
        for i in 0..QUEUE_LIMIT as u8 + 3 {
            device.send(&[i]);
        }
        let read = call(&mut device, READ, 2, &read_in(handle, 8, 0));
        assert_eq!(data(&read.answers[0]), [3]);
    }

    #[test]
    fn frames_sent_with_no_reader_or_before_reopen_are_not_replayed() {
        let mut device = MessageDevice::new("vuc_key3", 1019);
        assert!(device.send(b"\x05\x01\x03\x00").is_empty(), "no open handles");

        let handle = match call(&mut device, OPEN, 1, &[0; 8]).events[..] {
            [DeviceEvent::Opened { handle }] => handle,
            _ => panic!(),
        };
        let nb = call(&mut device, READ, 2, &read_in(handle, 32, 0o4000));
        assert_eq!(error(&nb.answers[0]), errno::EAGAIN, "no stale frame from before open");

        device.send(b"\x05\x01\x1e\x00");
        let release = [&handle.to_le_bytes()[..], &[0; 16]].concat();
        call(&mut device, RELEASE, 3, &release);

        let reopened = match call(&mut device, OPEN, 4, &[0; 8]).events[..] {
            [DeviceEvent::Opened { handle }] => handle,
            _ => panic!(),
        };
        let nb = call(&mut device, READ, 5, &read_in(reopened, 32, 0o4000));
        assert_eq!(error(&nb.answers[0]), errno::EAGAIN, "close flushed unread frames");
    }

    #[test]
    fn a_stalled_reader_overflows_without_blocking_an_active_reader() {
        let (mut device, active) = opened();
        let stalled = match call(&mut device, OPEN, 2, &[0; 8]).events[..] {
            [DeviceEvent::Opened { handle }] => handle,
            _ => panic!(),
        };
        for i in 0..QUEUE_LIMIT as u8 + 5 {
            device.send(&[0x05, 0x02, 0x00, i]);
            let read = call(&mut device, READ, 10 + u64::from(i), &read_in(active, 32, 0o4000));
            assert_eq!(data(&read.answers[0]), [0x05, 0x02, 0x00, i]);
        }
        let oldest_kept = call(&mut device, READ, 999, &read_in(stalled, 32, 0o4000));
        assert_eq!(data(&oldest_kept.answers[0]), [0x05, 0x02, 0x00, 5]);
    }

    #[test]
    fn unknown_operations_are_refused() {
        let mut device = MessageDevice::new("vuc_test", 8);
        let outcome = call(&mut device, 99, 1, &[0; 32]);
        assert_eq!(error(&outcome.answers[0]), errno::ENOSYS);
        let outcome = call(&mut device, IOCTL, 2, &ioctl_in(1, 0x5401, 0, &[], 0));
        assert_eq!(error(&outcome.answers[0]), errno::ENOSYS);
    }
}
