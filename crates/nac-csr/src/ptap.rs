//! The Hydra driver's packet tap, `/dev/ptap`: how user space drives the chip's services.
//!
//! A program registers a *service driver* for a class of service; the driver announces the
//! chip's services of that class, the program enables one, creates a *queue pair* on it and
//! moves data through it as *enqueued buffers*: buffers towards the chip carry data, buffers
//! towards the host are empty and come back filled. Each write to the device is one request,
//! each read one message.
//!
//! Requests start with the marker `50 00` and a request code; the 16-bit fields are
//! little-endian. Those that wait for an answer carry a token, which the answer repeats:
//!
//! | Code | Request | Fields after the code |
//! |---|---|---|
//! | 1 | register a service driver | token, class |
//! | 3 | unregister it | token, class |
//! | 5 | close (ends the program's reader) | — |
//! | 7 | create a queue pair | token, service, connection |
//! | 9 | destroy a queue pair | service, connection |
//! | 10 | enqueue a buffer | service, direction (0 to the chip, 1 from it), token, connection, data |
//! | 12, 20 | enable a service (20: without mapping its queues) | token, service |
//! | 14 | disable it | token, service |
//!
//! Messages start with a signal number:
//!
//! | Signal | Message | Fields |
//! |---|---|---|
//! | 0 | response | request code, token, status |
//! | 6 | closed (answers request 5) | — |
//! | 11 | buffer completed | direction, token, status, data (towards the host) |
//! | 16 | service entered (a service of the driver's class is there) | service |
//! | 17 | service exited | service |
//!
//! This is the user-space side as Qualcomm's service driver library (linked into the
//! firmware's Bluetooth service) speaks it; the kernel side was the Hydra driver's.

use std::fmt;

/// Every request starts with these bytes.
const MARKER: [u8; 2] = [0x50, 0x00];

mod code {
    pub const REGISTER: u8 = 1;
    pub const UNREGISTER: u8 = 3;
    pub const CLOSE: u8 = 5;
    pub const CREATE_QUEUE_PAIR: u8 = 7;
    pub const DESTROY_QUEUE_PAIR: u8 = 9;
    pub const ENQUEUE: u8 = 10;
    pub const ENABLE: u8 = 12;
    pub const DISABLE: u8 = 14;
    pub const ENABLE_WITHOUT_MAPPING: u8 = 20;
}

mod signal {
    pub const RESPONSE: u8 = 0;
    pub const CLOSED: u8 = 6;
    pub const COMPLETED: u8 = 11;
    pub const SERVICE_ENTERED: u8 = 16;
    pub const SERVICE_EXITED: u8 = 17;
}

/// Response statuses.
pub mod status {
    pub const OK: u8 = 0;
    /// No such service, or not the caller's.
    pub const NO_SERVICE: u8 = 2;
}

/// Which way a buffer goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Data for the chip.
    ToChip,
    /// An empty buffer for the chip to fill.
    FromChip,
}

impl Direction {
    fn byte(self) -> u8 {
        match self {
            Direction::ToChip => 0,
            Direction::FromChip => 1,
        }
    }
}

/// A request from user space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request<'a> {
    RegisterDriver {
        token: u16,
        class: u16,
    },
    UnregisterDriver {
        token: u16,
        class: u16,
    },
    Close,
    CreateQueuePair {
        token: u16,
        service: u16,
        connection: u16,
    },
    DestroyQueuePair {
        service: u16,
        connection: u16,
    },
    /// For [`Direction::FromChip`], `data` is the empty buffer: its length is what the chip may
    /// put into it.
    Enqueue {
        service: u16,
        direction: Direction,
        token: u16,
        connection: u16,
        data: &'a [u8],
    },
    Enable {
        token: u16,
        service: u16,
        /// Without mapping the service's queues (code 20), which its response repeats.
        unmapped: bool,
    },
    Disable {
        token: u16,
        service: u16,
    },
}

impl<'a> Request<'a> {
    /// Parses a write to the device.
    pub fn parse(frame: &'a [u8]) -> Result<Self, ParseError> {
        let [m0, m1, code, fields @ ..] = frame else { return Err(ParseError::Short) };
        if [*m0, *m1] != MARKER {
            return Err(ParseError::Marker);
        }
        let word = |at: usize| {
            fields
                .get(at..at + 2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .ok_or(ParseError::Short)
        };
        Ok(match *code {
            code::REGISTER => Request::RegisterDriver { token: word(0)?, class: word(2)? },
            code::UNREGISTER => Request::UnregisterDriver { token: word(0)?, class: word(2)? },
            code::CLOSE => Request::Close,
            code::CREATE_QUEUE_PAIR => Request::CreateQueuePair {
                token: word(0)?,
                service: word(2)?,
                connection: word(4)?,
            },
            code::DESTROY_QUEUE_PAIR => {
                Request::DestroyQueuePair { service: word(0)?, connection: word(2)? }
            }
            code::ENQUEUE => Request::Enqueue {
                service: word(0)?,
                direction: match fields.get(2) {
                    Some(0) => Direction::ToChip,
                    Some(1) => Direction::FromChip,
                    Some(_) => return Err(ParseError::Direction),
                    None => return Err(ParseError::Short),
                },
                token: word(3)?,
                connection: word(5)?,
                data: &fields[7..],
            },
            code::ENABLE | code::ENABLE_WITHOUT_MAPPING => Request::Enable {
                token: word(0)?,
                service: word(2)?,
                unmapped: *code == code::ENABLE_WITHOUT_MAPPING,
            },
            code::DISABLE => Request::Disable { token: word(0)?, service: word(2)? },
            other => return Err(ParseError::Code(other)),
        })
    }

    /// The code of the request, which its response repeats.
    pub fn code(&self) -> u8 {
        match self {
            Request::RegisterDriver { .. } => code::REGISTER,
            Request::UnregisterDriver { .. } => code::UNREGISTER,
            Request::Close => code::CLOSE,
            Request::CreateQueuePair { .. } => code::CREATE_QUEUE_PAIR,
            Request::DestroyQueuePair { .. } => code::DESTROY_QUEUE_PAIR,
            Request::Enqueue { .. } => code::ENQUEUE,
            Request::Enable { unmapped: false, .. } => code::ENABLE,
            Request::Enable { unmapped: true, .. } => code::ENABLE_WITHOUT_MAPPING,
            Request::Disable { .. } => code::DISABLE,
        }
    }
}

/// Why a write isn't a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    Short,
    Marker,
    Direction,
    Code(u8),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Short => write!(f, "too short"),
            ParseError::Marker => write!(f, "no request marker"),
            ParseError::Direction => write!(f, "unknown buffer direction"),
            ParseError::Code(code) => write!(f, "unknown request {code}"),
        }
    }
}

/// A message to user space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Response { request: u8, token: u16, status: u8 },
    Closed,
    Completed { direction: Direction, token: u16, status: u8, data: Vec<u8> },
    ServiceEntered { service: u16 },
    ServiceExited { service: u16 },
}

impl Message {
    /// The bytes one read returns.
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Message::Response { request, token, status } => {
                [&[signal::RESPONSE, *request][..], &token.to_le_bytes(), &[*status]].concat()
            }
            Message::Closed => vec![signal::CLOSED],
            Message::Completed { direction, token, status, data } => {
                [&[signal::COMPLETED, direction.byte()][..], &token.to_le_bytes(), &[*status], data]
                    .concat()
            }
            Message::ServiceEntered { service } => {
                [&[signal::SERVICE_ENTERED][..], &service.to_le_bytes()].concat()
            }
            Message::ServiceExited { service } => {
                [&[signal::SERVICE_EXITED][..], &service.to_le_bytes()].concat()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_parsed_as_the_service_driver_library_writes_them() {
        // Registration of the Bluetooth driver (class 0x0100), token 0.
        assert_eq!(
            Request::parse(&[0x50, 0, 1, 0, 0, 0x00, 0x01]),
            Ok(Request::RegisterDriver { token: 0, class: 0x0100 })
        );
        assert_eq!(
            Request::parse(&[0x50, 0, 7, 2, 0, 3, 0, 0x00, 0x10]),
            Ok(Request::CreateQueuePair { token: 2, service: 3, connection: 0x1000 })
        );
        assert_eq!(
            Request::parse(&[0x50, 0, 10, 3, 0, 1, 5, 0, 0x00, 0x10, 0xAA, 0xBB]),
            Ok(Request::Enqueue {
                service: 3,
                direction: Direction::FromChip,
                token: 5,
                connection: 0x1000,
                data: &[0xAA, 0xBB]
            })
        );
        assert_eq!(
            Request::parse(&[0x50, 0, 20, 1, 0, 3, 0]),
            Ok(Request::Enable { token: 1, service: 3, unmapped: true })
        );
        assert_eq!(Request::parse(&[0x50, 0, 20, 1, 0, 3, 0]).unwrap().code(), 20);
        assert_eq!(Request::parse(&[0x50, 0, 5]), Ok(Request::Close));
    }

    #[test]
    fn malformed_requests_are_refused() {
        assert_eq!(Request::parse(&[0x50, 0]), Err(ParseError::Short));
        assert_eq!(Request::parse(&[0x51, 0, 5]), Err(ParseError::Marker));
        assert_eq!(Request::parse(&[0x50, 0, 1, 0]), Err(ParseError::Short));
        assert_eq!(
            Request::parse(&[0x50, 0, 10, 3, 0, 7, 5, 0, 0, 0x10]),
            Err(ParseError::Direction)
        );
        assert_eq!(Request::parse(&[0x50, 0, 99]), Err(ParseError::Code(99)));
    }

    #[test]
    fn messages_are_encoded_as_the_library_reads_them() {
        assert_eq!(
            Message::Response { request: 1, token: 0x0102, status: 0 }.encode(),
            [0, 1, 2, 1, 0]
        );
        assert_eq!(
            Message::Completed {
                direction: Direction::FromChip,
                token: 7,
                status: 0,
                data: vec![0xC0]
            }
            .encode(),
            [11, 1, 7, 0, 0, 0xC0]
        );
        assert_eq!(Message::ServiceEntered { service: 3 }.encode(), [16, 3, 0]);
        assert_eq!(Message::Closed.encode(), [6]);
    }
}
