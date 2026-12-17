//! The CUSE wire protocol: character devices served from user space.
//!
//! A CUSE server opens `/dev/cuse`, answers the kernel's `CUSE_INIT` with the device's name,
//! and the kernel creates the device (`/dev/<name>`). Every operation on it then arrives as a
//! request read from `/dev/cuse`, and each answer is one write. Requests start with
//! `fuse_in_header`, answers with `fuse_out_header`; the layouts are Linux's `fuse_kernel.h`
//! (protocol 7.31 here, which kernels since 5.x accept), little-endian on ARM.
//!
//! Decoded are open, read, write, ioctl, poll, release and the interruption of a request;
//! everything else is answered with an error. A device implements [`Device`]: it gets each
//! request and returns the answers, doing no I/O itself, so it is tested on the host; the
//! guest's server does the reading and writing.

/// The protocol version this server speaks at most; it answers with the kernel's minor version
/// where that is older.
const MAJOR: u32 = 7;
const MINOR: u32 = 31;

/// Sizes of the headers.
const IN_HEADER: usize = 40;
const OUT_HEADER: usize = 16;

/// The most a read or write request carries: the kernel's minimum, plenty for frames.
pub const MAX_IO: u32 = 4096;
/// A buffer this large holds any request (the kernel asks for at least 8 KiB).
pub const REQUEST_BUFFER: usize = 64 * 1024;

/// The kernel's request codes (`fuse_opcode`).
pub mod opcode {
    pub const OPEN: u32 = 14;
    pub const READ: u32 = 15;
    pub const WRITE: u32 = 16;
    pub const RELEASE: u32 = 18;
    pub const FLUSH: u32 = 25;
    pub const INTERRUPT: u32 = 36;
    pub const IOCTL: u32 = 39;
    pub const POLL: u32 = 40;
    pub const CUSE_INIT: u32 = 4096;
}

/// `open_flags` of an open answer: no page cache, no seeking.
const FOPEN_DIRECT_IO: u32 = 1 << 0;
const FOPEN_NONSEEKABLE: u32 = 1 << 2;
/// A poll request asks to be notified when the device becomes ready.
const FUSE_POLL_SCHEDULE_NOTIFY: u32 = 1 << 0;
/// The notification code for a poll wake-up.
const FUSE_NOTIFY_POLL: i32 = 1;
/// `O_NONBLOCK` (the same on ARM and in asm-generic).
const O_NONBLOCK: u32 = 0o4000;
/// `cuse_init_out.flags`: ioctls are passed on as they are, their data moved as the device asks
/// (see [`ioctl_retry`]) instead of as the command number's size and direction bits say.
pub const CUSE_UNRESTRICTED_IOCTL: u32 = 1 << 0;
/// `fuse_ioctl_out.flags`: the ioctl is to be sent again with the data [`ioctl_retry`] names.
const FUSE_IOCTL_RETRY: u32 = 1 << 2;
/// The most memory areas an ioctl retry may name.
pub const IOCTL_MAX_AREAS: usize = 256;

/// Linux error numbers used in answers.
pub mod errno {
    pub const EPERM: i32 = 1;
    pub const EINTR: i32 = 4;
    pub const EIO: i32 = 5;
    pub const EAGAIN: i32 = 11;
    pub const EFAULT: i32 = 14;
    pub const EINVAL: i32 = 22;
    pub const ENOSPC: i32 = 28;
    pub const ENOSYS: i32 = 38;
    pub const ENODATA: i32 = 61;
    pub const EMSGSIZE: i32 = 90;
}

/// `poll` event bits.
pub mod events {
    pub const POLLIN: u32 = 0x001;
    pub const POLLOUT: u32 = 0x004;
    pub const POLLRDNORM: u32 = 0x040;
    pub const POLLWRNORM: u32 = 0x100;
    /// Readable.
    pub const READABLE: u32 = POLLIN | POLLRDNORM;
    /// Writable.
    pub const WRITABLE: u32 = POLLOUT | POLLWRNORM;
}

/// A request from the kernel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request<'a> {
    /// Identifies the request; its answer carries it.
    pub unique: u64,
    pub operation: Operation<'a>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation<'a> {
    /// The first request: answer with [`init_reply`].
    Init {
        major: u32,
        minor: u32,
    },
    Open,
    Read {
        handle: u64,
        size: u32,
        nonblocking: bool,
    },
    Write {
        handle: u64,
        data: &'a [u8],
    },
    /// `close` of one of the handle's descriptors.
    Flush {
        handle: u64,
    },
    /// The last descriptor of the handle is closed.
    Release {
        handle: u64,
    },
    /// An ioctl: the command and its argument as the caller passed them. With unrestricted
    /// ioctls (see [`CUSE_UNRESTRICTED_IOCTL`]) the first request carries no data; the device
    /// answers with [`ioctl_retry`] to have the caller's memory at `arg` copied in (`input`)
    /// and room made for what it writes back (`output_size` bytes).
    Ioctl {
        handle: u64,
        command: u32,
        arg: u64,
        input: &'a [u8],
        output_size: u32,
    },
    /// `notify` asks for a [`poll_wakeup`] with `notify_handle` once the device is ready.
    Poll {
        handle: u64,
        notify: Option<u64>,
    },
    /// The caller of request `unique` was interrupted: answer it with [`errno::EINTR`] if it
    /// is still waiting. Interrupts themselves get no answer.
    Interrupt {
        unique: u64,
    },
    /// Anything else, to be answered with [`errno::ENOSYS`].
    Other {
        opcode: u32,
    },
}

/// A request that can't be decoded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("a request of {0} bytes is shorter than its header")]
    Short(usize),
    #[error("the request header gives {stated} bytes, {read} arrived")]
    Length { stated: usize, read: usize },
    #[error("opcode {0}: arguments too short")]
    Arguments(u32),
}

impl<'a> Request<'a> {
    pub fn parse(buffer: &'a [u8]) -> Result<Self, RequestError> {
        if buffer.len() < IN_HEADER {
            return Err(RequestError::Short(buffer.len()));
        }
        let stated = u32_at(buffer, 0) as usize;
        if stated != buffer.len() {
            return Err(RequestError::Length { stated, read: buffer.len() });
        }
        let opcode = u32_at(buffer, 4);
        let unique = u64_at(buffer, 8);
        let args = &buffer[IN_HEADER..];
        let need = |size: usize| {
            if args.len() < size { Err(RequestError::Arguments(opcode)) } else { Ok(()) }
        };
        let operation = match opcode {
            opcode::CUSE_INIT => {
                need(16)?;
                Operation::Init { major: u32_at(args, 0), minor: u32_at(args, 4) }
            }
            opcode::OPEN => Operation::Open,
            opcode::READ => {
                // fuse_read_in: fh, offset, size, read_flags, lock_owner, flags, padding
                need(40)?;
                Operation::Read {
                    handle: u64_at(args, 0),
                    size: u32_at(args, 16),
                    nonblocking: u32_at(args, 32) & O_NONBLOCK != 0,
                }
            }
            opcode::WRITE => {
                // fuse_write_in (40 bytes) and the data
                need(40)?;
                let size = u32_at(args, 16) as usize;
                let data = args[40..].get(..size).ok_or(RequestError::Arguments(opcode))?;
                Operation::Write { handle: u64_at(args, 0), data }
            }
            opcode::FLUSH => {
                need(8)?;
                Operation::Flush { handle: u64_at(args, 0) }
            }
            opcode::RELEASE => {
                need(8)?;
                Operation::Release { handle: u64_at(args, 0) }
            }
            opcode::POLL => {
                // fuse_poll_in: fh, kh, flags, events
                need(24)?;
                let schedule = u32_at(args, 16) & FUSE_POLL_SCHEDULE_NOTIFY != 0;
                Operation::Poll {
                    handle: u64_at(args, 0),
                    notify: schedule.then(|| u64_at(args, 8)),
                }
            }
            opcode::IOCTL => {
                // fuse_ioctl_in: fh, flags, cmd, arg, in_size, out_size, and the data
                need(32)?;
                let size = u32_at(args, 24) as usize;
                let input = args[32..].get(..size).ok_or(RequestError::Arguments(opcode))?;
                Operation::Ioctl {
                    handle: u64_at(args, 0),
                    command: u32_at(args, 12),
                    arg: u64_at(args, 16),
                    input,
                    output_size: u32_at(args, 28),
                }
            }
            opcode::INTERRUPT => {
                need(8)?;
                Operation::Interrupt { unique: u64_at(args, 0) }
            }
            opcode => Operation::Other { opcode },
        };
        Ok(Request { unique, operation })
    }
}

/// The answer to `CUSE_INIT` from a kernel of protocol minor version `kernel_minor`: the version
/// both speak, the device's `flags` (e.g. [`CUSE_UNRESTRICTED_IOCTL`]) and the device to create,
/// `/dev/<name>`, with a dynamically allocated device number.
pub fn init_reply(unique: u64, kernel_minor: u32, flags: u32, name: &str) -> Vec<u8> {
    let mut args = Vec::with_capacity(72 + name.len() + 9);
    // cuse_init_out: major, minor, unused, flags, max_read, max_write, dev_major, dev_minor,
    // spare[10]
    for value in [MAJOR, MINOR.min(kernel_minor), 0, flags, MAX_IO, MAX_IO, 0, 0] {
        args.extend(value.to_le_bytes());
    }
    args.extend([0; 40]);
    args.extend(format!("DEVNAME={name}\0").bytes());
    answer(unique, 0, &args)
}

/// The answer to an open: the handle that later requests name.
pub fn open_reply(unique: u64, handle: u64) -> Vec<u8> {
    let mut args = handle.to_le_bytes().to_vec();
    args.extend((FOPEN_DIRECT_IO | FOPEN_NONSEEKABLE).to_le_bytes());
    args.extend([0; 4]);
    answer(unique, 0, &args)
}

/// The answer to a read: the data read.
pub fn read_reply(unique: u64, data: &[u8]) -> Vec<u8> {
    answer(unique, 0, data)
}

/// The answer to a write: how many bytes were taken.
pub fn write_reply(unique: u64, size: u32) -> Vec<u8> {
    let mut args = size.to_le_bytes().to_vec();
    args.extend([0; 4]);
    answer(unique, 0, &args)
}

/// The answer to a poll: the events the device is ready for.
pub fn poll_reply(unique: u64, revents: u32) -> Vec<u8> {
    let mut args = revents.to_le_bytes().to_vec();
    args.extend([0; 4]);
    answer(unique, 0, &args)
}

/// The answer to an ioctl: its result (what the caller's `ioctl` returns) and the bytes it
/// writes back to the caller's memory (at most the request's `output_size`).
pub fn ioctl_reply(unique: u64, result: i32, output: &[u8]) -> Vec<u8> {
    // fuse_ioctl_out: result, flags, in_iovs, out_iovs
    let mut args = result.to_le_bytes().to_vec();
    args.extend([0; 12]);
    args.extend(output);
    answer(unique, 0, &args)
}

/// An area of the caller's memory an ioctl reads or writes: `size` bytes at `address`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub address: u64,
    pub size: u64,
}

/// Asks for an ioctl to be sent again with the caller's memory `input` copied in and room for
/// `output` to be written back (see [`Operation::Ioctl`]).
pub fn ioctl_retry(unique: u64, input: &[Area], output: &[Area]) -> Vec<u8> {
    assert!(input.len() + output.len() <= IOCTL_MAX_AREAS, "too many areas");
    let count = |areas: &[Area]| u32::try_from(areas.len()).expect("few areas");
    let mut args = 0i32.to_le_bytes().to_vec();
    args.extend(FUSE_IOCTL_RETRY.to_le_bytes());
    args.extend(count(input).to_le_bytes());
    args.extend(count(output).to_le_bytes());
    // fuse_ioctl_iovec: base, len
    for area in input.iter().chain(output) {
        args.extend(area.address.to_le_bytes());
        args.extend(area.size.to_le_bytes());
    }
    answer(unique, 0, &args)
}

/// A success without data (flush, release).
pub fn empty_reply(unique: u64) -> Vec<u8> {
    answer(unique, 0, &[])
}

/// A failure with the (positive) error number `errno`.
pub fn error_reply(unique: u64, errno: i32) -> Vec<u8> {
    answer(unique, -errno, &[])
}

/// Wakes the pollers that asked for `notify_handle` (see [`Operation::Poll`]).
pub fn poll_wakeup(notify_handle: u64) -> Vec<u8> {
    answer(0, FUSE_NOTIFY_POLL, &notify_handle.to_le_bytes())
}

/// `fuse_out_header` (length, error, unique) and the arguments.
fn answer(unique: u64, error: i32, args: &[u8]) -> Vec<u8> {
    let length = u32::try_from(OUT_HEADER + args.len()).expect("answers are small");
    let mut message = Vec::with_capacity(OUT_HEADER + args.len());
    message.extend(length.to_le_bytes());
    message.extend(error.to_le_bytes());
    message.extend(unique.to_le_bytes());
    message.extend(args);
    message
}

/// A character device served with CUSE.
pub trait Device {
    /// What the device tells its owner about what the firmware did.
    type Event;

    /// The device's name: it appears as `/dev/<name>`.
    fn name(&self) -> &str;

    /// Answers a request from the kernel.
    fn handle(&mut self, request: &Request) -> Outcome<Self::Event>;
}

/// The outcome of a request: answers for the kernel and events for the device's owner.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome<E> {
    /// Messages to write to `/dev/cuse`, one write each, in order.
    pub answers: Vec<Vec<u8>>,
    pub events: Vec<E>,
}

impl<E> Default for Outcome<E> {
    fn default() -> Self {
        Self { answers: Vec::new(), events: Vec::new() }
    }
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("four bytes"))
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("eight bytes"))
}

/// Requests as the kernel sends them, for the tests of devices.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    /// A request as the kernel sends it.
    pub fn request(opcode: u32, unique: u64, args: &[u8]) -> Vec<u8> {
        let mut buffer = ((IN_HEADER + args.len()) as u32).to_le_bytes().to_vec();
        buffer.extend(opcode.to_le_bytes());
        buffer.extend(unique.to_le_bytes());
        buffer.extend([0; 24]); // nodeid, uid, gid, pid, total_extlen, padding
        buffer.extend(args);
        buffer
    }

    pub fn read_in(handle: u64, size: u32, flags: u32) -> Vec<u8> {
        let mut args = handle.to_le_bytes().to_vec();
        args.extend(0u64.to_le_bytes());
        args.extend(size.to_le_bytes());
        args.extend([0; 12]);
        args.extend(flags.to_le_bytes());
        args.extend([0; 4]);
        args
    }

    pub fn write_in(handle: u64, data: &[u8]) -> Vec<u8> {
        let mut args = handle.to_le_bytes().to_vec();
        args.extend(0u64.to_le_bytes());
        args.extend((data.len() as u32).to_le_bytes());
        args.extend([0; 20]);
        args.extend(data);
        args
    }

    pub fn poll_in(handle: u64, notify_handle: u64, flags: u32) -> Vec<u8> {
        let mut args = handle.to_le_bytes().to_vec();
        args.extend(notify_handle.to_le_bytes());
        args.extend(flags.to_le_bytes());
        args.extend(events::READABLE.to_le_bytes());
        args
    }

    pub fn ioctl_in(
        handle: u64,
        command: u32,
        arg: u64,
        input: &[u8],
        output_size: u32,
    ) -> Vec<u8> {
        let mut args = handle.to_le_bytes().to_vec();
        args.extend(0u32.to_le_bytes());
        args.extend(command.to_le_bytes());
        args.extend(arg.to_le_bytes());
        args.extend((input.len() as u32).to_le_bytes());
        args.extend(output_size.to_le_bytes());
        args.extend(input);
        args
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn parse(buffer: &[u8]) -> Operation<'_> {
        Request::parse(buffer).unwrap().operation
    }

    #[test]
    fn requests_are_decoded() {
        let init =
            request(opcode::CUSE_INIT, 1, &[7, 0, 0, 0, 39, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            Request::parse(&init).unwrap(),
            Request { unique: 1, operation: Operation::Init { major: 7, minor: 39 } }
        );
        assert_eq!(parse(&request(opcode::OPEN, 2, &[0; 8])), Operation::Open);
        assert_eq!(
            parse(&request(opcode::READ, 3, &read_in(5, 251, O_NONBLOCK | 2))),
            Operation::Read { handle: 5, size: 251, nonblocking: true }
        );
        assert_eq!(
            parse(&request(opcode::WRITE, 4, &write_in(5, b"\xc1\x0f\x01"))),
            Operation::Write { handle: 5, data: b"\xc1\x0f\x01" }
        );
        assert_eq!(
            parse(&request(opcode::POLL, 6, &poll_in(5, 9, 1))),
            Operation::Poll { handle: 5, notify: Some(9) }
        );
        assert_eq!(
            parse(&request(opcode::POLL, 6, &poll_in(5, 9, 0))),
            Operation::Poll { handle: 5, notify: None }
        );
        assert_eq!(
            parse(&request(opcode::INTERRUPT, 7, &3u64.to_le_bytes())),
            Operation::Interrupt { unique: 3 }
        );
        assert_eq!(
            parse(&request(opcode::RELEASE, 8, &[5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])),
            Operation::Release { handle: 5 }
        );
        assert_eq!(
            parse(&request(opcode::IOCTL, 9, &ioctl_in(5, 0x4004_7412, 0xbeef, b"\x01", 4))),
            Operation::Ioctl {
                handle: 5,
                command: 0x4004_7412,
                arg: 0xbeef,
                input: b"\x01",
                output_size: 4
            }
        );
        assert_eq!(parse(&request(99, 9, &[0; 32])), Operation::Other { opcode: 99 });
    }

    #[test]
    fn broken_requests_are_refused() {
        assert_eq!(Request::parse(&[0; 8]), Err(RequestError::Short(8)));
        let mut read = request(opcode::READ, 1, &read_in(1, 1, 0));
        read.push(0);
        assert!(matches!(Request::parse(&read), Err(RequestError::Length { .. })));
        let short = request(opcode::READ, 1, &[0; 8]);
        assert_eq!(Request::parse(&short), Err(RequestError::Arguments(opcode::READ)));
        let mut args = write_in(1, b"abc");
        args.pop();
        assert!(Request::parse(&request(opcode::WRITE, 1, &args)).is_err());
    }

    #[test]
    fn answers_carry_their_length_error_and_request() {
        let reply = error_reply(0x1122, errno::EAGAIN);
        assert_eq!(reply.len(), OUT_HEADER);
        assert_eq!(u32_at(&reply, 0), 16);
        assert_eq!(i32::from_le_bytes(reply[4..8].try_into().unwrap()), -11);
        assert_eq!(u64_at(&reply, 8), 0x1122);

        let init = init_reply(1, 39, CUSE_UNRESTRICTED_IOCTL, "vuc_sys");
        assert_eq!(init.len(), OUT_HEADER + 72 + "DEVNAME=vuc_sys\0".len());
        assert_eq!((u32_at(&init, 16), u32_at(&init, 20)), (MAJOR, MINOR));
        assert_eq!(u32_at(&init, 28), CUSE_UNRESTRICTED_IOCTL);
        assert!(init.ends_with(b"DEVNAME=vuc_sys\0"));
        assert_eq!(u32_at(&init_reply(1, 23, 0, "x"), 20), 23, "an older kernel's version");

        let ioctl = ioctl_reply(5, -1, &[7, 0, 0, 0]);
        assert_eq!(i32::from_le_bytes(ioctl[16..20].try_into().unwrap()), -1);
        assert_eq!(&ioctl[32..], &[7, 0, 0, 0]);
        let retry = ioctl_retry(6, &[], &[Area { address: 0x1000, size: 4 }]);
        assert_eq!(
            (u32_at(&retry, 20), u32_at(&retry, 24), u32_at(&retry, 28)),
            (FUSE_IOCTL_RETRY, 0, 1)
        );
        assert_eq!((u64_at(&retry, 32), u64_at(&retry, 40)), (0x1000, 4));

        assert_eq!(&read_reply(2, b"\x01\x02\x02")[16..], b"\x01\x02\x02");
        assert_eq!(u64_at(&open_reply(3, 42), 16), 42);
        assert_eq!(u32_at(&write_reply(4, 3), 16), 3);
        let wakeup = poll_wakeup(9);
        assert_eq!((u64_at(&wakeup, 8), u64_at(&wakeup, 16)), (0, 9));
        assert_eq!(i32::from_le_bytes(wakeup[4..8].try_into().unwrap()), FUSE_NOTIFY_POLL);
    }
}
