//! A minimal D-Bus client: calls methods one after the other, with the few argument types the
//! unit's services need. The unit's own `dbus-send` can't send bytes in a variant, which the
//! coding service expects.

use std::fmt;
use std::io::{self, Read, Write};

use nac_coding_link::hex;

const METHOD_CALL: u8 = 1;
const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;

/// The header fields that are used, by their number in the protocol.
mod field {
    pub const PATH: u8 = 1;
    pub const INTERFACE: u8 = 2;
    pub const MEMBER: u8 = 3;
    pub const ERROR_NAME: u8 = 4;
    pub const REPLY_SERIAL: u8 = 5;
    pub const DESTINATION: u8 = 6;
    pub const SIGNATURE: u8 = 8;
}

/// The most a message may have; the replies here have a few bytes.
const MAX_MESSAGE: usize = 1 << 20;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The service answered with an error: its name and, if it gave one, its message.
    Service(String),
    /// Something that isn't D-Bus, or not the answer that was asked for.
    Unexpected(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // A socket's time limit ends a read or write with the first of these on Linux.
            Self::Io(err)
                if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) =>
            {
                f.write_str("the unit's service didn't answer in time")
            }
            Self::Io(err) => write!(f, "{err}"),
            Self::Service(message) => f.write_str(message),
            Self::Unexpected(what) => write!(f, "unexpected answer: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// A method of a service.
#[derive(Clone, Copy, Debug)]
pub struct Method {
    pub destination: &'static str,
    pub path: &'static str,
    pub interface: &'static str,
    pub member: &'static str,
}

/// A method's arguments.
#[derive(Debug, Default)]
pub struct Arguments {
    signature: String,
    body: Marshal,
}

impl Arguments {
    pub fn string(mut self, value: &str) -> Self {
        self.signature.push('s');
        self.body.string(value);
        self
    }

    pub fn int32(mut self, value: i32) -> Self {
        self.signature.push('i');
        self.body.uint32(value as u32);
        self
    }

    /// Bytes in a variant.
    pub fn bytes(mut self, value: &[u8]) -> Self {
        self.signature.push('v');
        self.body.signature("ay");
        self.body.uint32(value.len() as u32);
        self.body.0.extend_from_slice(value);
        self
    }
}

/// What a method returned.
#[derive(Debug)]
pub struct Reply {
    signature: String,
    body: Vec<u8>,
}

impl Reply {
    /// The `N` numbers that the answer consists of.
    pub fn int32s<const N: usize>(&self) -> Result<[i32; N], Error> {
        if self.signature != "i".repeat(N) {
            return Err(Error::Unexpected("not the expected numbers"));
        }
        let mut body = Unmarshal::new(&self.body);
        let mut numbers = [0; N];
        for number in &mut numbers {
            *number = body.uint32()? as i32;
        }
        Ok(numbers)
    }

    /// Bytes in a variant.
    pub fn bytes(&self) -> Result<&[u8], Error> {
        let mut body = Unmarshal::new(&self.body);
        if self.signature != "v" || body.signature()? != "ay" {
            return Err(Error::Unexpected("not bytes"));
        }
        let len = body.uint32()? as usize;
        body.take(len)
    }
}

/// A connection to a message bus over `S`, whose own time limit bounds how long a call waits for
/// more data.
#[derive(Debug)]
pub struct Bus<S> {
    stream: S,
    serial: u32,
    /// What has arrived of the next message, kept when a call runs into the time limit, so that
    /// the next one still finds the beginning of its answer.
    received: Vec<u8>,
}

impl<S: Read + Write> Bus<S> {
    /// Logs in as the user with the numeric id `uid`, which the bus checks against the socket.
    pub fn connect(mut stream: S, uid: u32) -> Result<Self, Error> {
        let uid = hex(uid.to_string().as_bytes());
        stream.write_all(format!("\0AUTH EXTERNAL {uid}\r\n").as_bytes())?;
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte)?;
            answer.push(byte[0]);
            if answer.len() > 1024 {
                return Err(Error::Unexpected("no answer to the login"));
            }
        }
        if !answer.starts_with(b"OK ") {
            return Err(Error::Unexpected("login refused"));
        }
        stream.write_all(b"BEGIN\r\n")?;
        let mut bus = Self { stream, serial: 0, received: Vec::new() };
        const HELLO: Method = Method {
            destination: "org.freedesktop.DBus",
            path: "/org/freedesktop/DBus",
            interface: "org.freedesktop.DBus",
            member: "Hello",
        };
        bus.call(HELLO, Arguments::default())?;
        Ok(bus)
    }

    /// Calls `method` and waits for its answer.
    pub fn call(&mut self, method: Method, arguments: Arguments) -> Result<Reply, Error> {
        self.serial += 1;
        self.stream.write_all(&method_call(method, &arguments, self.serial))?;
        loop {
            // Signals, and the late answer to a call that was given up, are passed over.
            let message = self.receive()?;
            if message.reply_to != Some(self.serial) {
                continue;
            }
            let reply = Reply { signature: message.signature, body: message.body };
            return match message.kind {
                METHOD_RETURN => Ok(reply),
                ERROR => Err(Error::Service(error_text(message.error_name, &reply))),
                _ => Err(Error::Unexpected("neither an answer nor an error")),
            };
        }
    }

    fn receive(&mut self) -> Result<Message, Error> {
        loop {
            if let Some(len) = message_len(&self.received)?
                && self.received.len() >= len
            {
                let rest = self.received.split_off(len);
                return Message::parse(&std::mem::replace(&mut self.received, rest));
            }
            let mut chunk = [0; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
                Ok(read) => self.received.extend_from_slice(&chunk[..read]),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
        }
    }
}

fn error_text(name: Option<String>, reply: &Reply) -> String {
    let name = name.unwrap_or_else(|| "unnamed error".to_owned());
    match Unmarshal::new(&reply.body).string() {
        Ok(message) if reply.signature.starts_with('s') => format!("{name}: {message}"),
        _ => name,
    }
}

fn method_call(method: Method, arguments: &Arguments, serial: u32) -> Vec<u8> {
    let mut fields = Marshal::default();
    for (code, kind, value) in [
        (field::PATH, "o", method.path),
        (field::INTERFACE, "s", method.interface),
        (field::MEMBER, "s", method.member),
        (field::DESTINATION, "s", method.destination),
    ] {
        fields.align(8);
        fields.0.push(code);
        fields.signature(kind);
        fields.string(value);
    }
    if !arguments.signature.is_empty() {
        fields.align(8);
        fields.0.push(field::SIGNATURE);
        fields.signature("g");
        fields.signature(&arguments.signature);
    }

    let mut message = Marshal(vec![b'l', METHOD_CALL, 0, 1]);
    message.uint32(arguments.body.0.len() as u32);
    message.uint32(serial);
    // The fields start at a multiple of 8, so they are aligned as they were on their own.
    message.uint32(fields.0.len() as u32);
    message.0.extend_from_slice(&fields.0);
    message.align(8);
    message.0.extend_from_slice(&arguments.body.0);
    message.0
}

/// The fixed part of a message: up to and including the length of its header fields.
const FIXED_LEN: usize = 16;

/// The length of the message that `received` starts with, once enough of it is there.
fn message_len(received: &[u8]) -> Result<Option<usize>, Error> {
    let Some(fixed) = received.get(..FIXED_LEN) else { return Ok(None) };
    if fixed[0] != b'l' || fixed[3] != 1 {
        return Err(Error::Unexpected("not a D-Bus message of this machine's byte order"));
    }
    let number = |at: usize| u32::from_le_bytes([0, 1, 2, 3].map(|i| fixed[at + i])) as usize;
    let (body, fields) = (number(4), number(12));
    if body > MAX_MESSAGE || fields > MAX_MESSAGE {
        return Err(Error::Unexpected("message too long"));
    }
    Ok(Some((FIXED_LEN + fields).next_multiple_of(8) + body))
}

/// A received message, as far as it is of use.
#[derive(Debug)]
struct Message {
    kind: u8,
    reply_to: Option<u32>,
    error_name: Option<String>,
    signature: String,
    body: Vec<u8>,
}

impl Message {
    /// Parses one whole message (see [`message_len`]).
    fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let mut message = Self {
            kind: bytes[1],
            reply_to: None,
            error_name: None,
            signature: String::new(),
            body: Vec::new(),
        };
        let mut reader = Unmarshal { bytes, at: FIXED_LEN - 4 };
        let end = FIXED_LEN + reader.uint32()? as usize;
        while reader.at < end {
            reader.align(8);
            let code = reader.take(1)?[0];
            match (code, reader.signature()?) {
                (field::REPLY_SERIAL, "u") => message.reply_to = Some(reader.uint32()?),
                (field::ERROR_NAME, "s") => message.error_name = Some(reader.string()?.to_owned()),
                (field::SIGNATURE, "g") => message.signature = reader.signature()?.to_owned(),
                (_, "s" | "o") => drop(reader.string()?),
                (_, "g") => drop(reader.signature()?),
                (_, "u") => drop(reader.uint32()?),
                _ => return Err(Error::Unexpected("unknown header field")),
            }
        }
        reader.align(8);
        message.body = bytes.get(reader.at..).unwrap_or_default().to_vec();
        Ok(message)
    }
}

/// Values in D-Bus's little-endian wire format, each aligned to its size.
#[derive(Debug, Default)]
struct Marshal(Vec<u8>);

impl Marshal {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    fn uint32(&mut self, value: u32) {
        self.align(4);
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn string(&mut self, value: &str) {
        self.uint32(value.len() as u32);
        self.0.extend_from_slice(value.as_bytes());
        self.0.push(0);
    }

    fn signature(&mut self, value: &str) {
        self.0.push(value.len() as u8);
        self.0.extend_from_slice(value.as_bytes());
        self.0.push(0);
    }
}

/// The reverse of [`Marshal`].
struct Unmarshal<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Unmarshal<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn align(&mut self, to: usize) {
        self.at = self.at.next_multiple_of(to);
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
        let taken = self.at.checked_add(len).and_then(|end| self.bytes.get(self.at..end));
        self.at += len;
        taken.ok_or(Error::Unexpected("message cut short"))
    }

    fn uint32(&mut self) -> Result<u32, Error> {
        self.align(4);
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn string(&mut self) -> Result<&'a str, Error> {
        let len = self.uint32()? as usize;
        self.text(len)
    }

    fn signature(&mut self) -> Result<&'a str, Error> {
        let len = self.take(1)?[0].into();
        self.text(len)
    }

    fn text(&mut self, len: usize) -> Result<&'a str, Error> {
        let text = self.take(len)?;
        self.take(1)?;
        std::str::from_utf8(text).map_err(|_| Error::Unexpected("text that isn't UTF-8"))
    }
}

/// A bus and its services for tests, which answers each call as the test says.
#[cfg(test)]
pub mod testing {
    use super::*;

    /// How a call ends.
    pub enum Answer {
        Int32(i32),
        TwoInt32s(i32, i32),
        Bytes(Vec<u8>),
        Error,
        /// No answer in time.
        Silence,
    }

    /// The bus's end of a connection. `answer` gets the called method's name and its arguments'
    /// raw body.
    pub struct FakeBus<F> {
        answer: F,
        logged_in: bool,
        to_client: Vec<u8>,
    }

    impl<F: FnMut(&str, &[u8]) -> Answer> FakeBus<F> {
        pub fn connect(answer: F) -> Bus<Self> {
            let bus = Self { answer, logged_in: false, to_client: Vec::new() };
            Bus::connect(bus, 0).unwrap()
        }

        fn answer(&mut self, call: &[u8]) {
            assert_eq!(message_len(call).unwrap(), Some(call.len()), "one whole message");
            let serial = u32::from_le_bytes(call[8..12].try_into().unwrap());
            let member = member(call);
            // A signal comes first, as the bus sends one after the login.
            self.to_client.extend(reply(4, 0, &Arguments::default().string("noise")));
            let arguments = Arguments::default();
            let (kind, arguments) = if member == "Hello" {
                (METHOD_RETURN, arguments.string(":1.7"))
            } else {
                match (self.answer)(&member, &Message::parse(call).unwrap().body) {
                    Answer::Int32(value) => (METHOD_RETURN, arguments.int32(value)),
                    Answer::TwoInt32s(one, two) => (METHOD_RETURN, arguments.int32(one).int32(two)),
                    Answer::Bytes(value) => (METHOD_RETURN, arguments.bytes(&value)),
                    Answer::Error => (ERROR, arguments.string("no such thing")),
                    Answer::Silence => return,
                }
            };
            self.to_client.extend(reply(kind, serial, &arguments));
        }
    }

    impl<F: FnMut(&str, &[u8]) -> Answer> Write for FakeBus<F> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match buf {
                b"\0AUTH EXTERNAL 30\r\n" => self.to_client.extend(b"OK 1234\r\n"),
                b"BEGIN\r\n" => self.logged_in = true,
                call => {
                    assert!(self.logged_in);
                    self.answer(call);
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<F> Read for FakeBus<F> {
        /// In small pieces, as a socket may.
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.to_client.is_empty() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let len = buf.len().min(self.to_client.len()).min(7);
            buf[..len].copy_from_slice(&self.to_client[..len]);
            self.to_client.drain(..len);
            Ok(len)
        }
    }

    fn member(call: &[u8]) -> String {
        let mut reader = Unmarshal { bytes: call, at: FIXED_LEN };
        loop {
            reader.align(8);
            let code = reader.take(1).unwrap()[0];
            reader.signature().unwrap();
            let value = reader.string().unwrap();
            if code == field::MEMBER {
                return value.to_owned();
            }
        }
    }

    fn reply(kind: u8, to: u32, arguments: &Arguments) -> Vec<u8> {
        let mut fields = Marshal::default();
        fields.0.push(field::REPLY_SERIAL);
        fields.signature("u");
        fields.uint32(to);
        fields.align(8);
        fields.0.push(field::ERROR_NAME);
        fields.signature("s");
        fields.string("org.example.Failed");
        fields.align(8);
        fields.0.push(field::SIGNATURE);
        fields.signature("g");
        fields.signature(&arguments.signature);
        let mut message = Marshal(vec![b'l', kind, 0, 1]);
        message.uint32(arguments.body.0.len() as u32);
        message.uint32(99);
        message.uint32(fields.0.len() as u32);
        message.0.extend(fields.0);
        message.align(8);
        message.0.extend_from_slice(&arguments.body.0);
        message.0
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{Answer, FakeBus};
    use super::*;

    const METHOD: Method = Method { destination: "a.b", path: "/c", interface: "d.e", member: "F" };

    /// The bytes that the D-Bus specification prescribes for this call.
    #[test]
    fn a_call_is_encoded_as_specified() {
        let call = method_call(METHOD, &Arguments::default().bytes(&[7, 8]), 5);
        let mut expected = b"l\x01\0\x01\x0a\0\0\0\x05\0\0\0\x47\0\0\0".to_vec();
        expected.extend(b"\x01\x01o\0\x02\0\0\0/c\0\0\0\0\0\0");
        expected.extend(b"\x02\x01s\0\x03\0\0\0d.e\0\0\0\0\0");
        expected.extend(b"\x03\x01s\0\x01\0\0\0F\0\0\0\0\0\0\0");
        expected.extend(b"\x06\x01s\0\x03\0\0\0a.b\0\0\0\0\0");
        expected.extend(b"\x08\x01g\0\x01v\0\0");
        expected.extend(b"\x02ay\0\x02\0\0\0\x07\x08");
        assert_eq!(call, expected);
    }

    #[test]
    fn answers_arrive_past_signals_and_in_pieces() {
        let mut bus = FakeBus::connect(|member, body| {
            assert_eq!((member, body), ("F", &b"\x01\0\0\0x\0\0\0\xff\xff\xff\xff"[..]));
            Answer::Bytes(vec![1, 2, 3])
        });
        let arguments = Arguments::default().string("x").int32(-1);
        let reply = bus.call(METHOD, arguments).unwrap();
        assert_eq!(reply.bytes().unwrap(), [1, 2, 3]);
        assert!(matches!(reply.int32s::<1>(), Err(Error::Unexpected(_))));
    }

    #[test]
    fn an_error_says_its_name_and_message() {
        let mut bus = FakeBus::connect(|_, _| Answer::Error);
        let err = bus.call(METHOD, Arguments::default()).unwrap_err();
        assert_eq!(err.to_string(), "org.example.Failed: no such thing");
    }

    #[test]
    fn a_call_without_an_answer_ends_and_the_next_one_works() {
        let mut answers = [Answer::Silence, Answer::TwoInt32s(4, -5)].into_iter();
        let mut bus = FakeBus::connect(move |_, _| answers.next().unwrap());
        let err = bus.call(METHOD, Arguments::default()).unwrap_err();
        assert_eq!(err.to_string(), "the unit's service didn't answer in time");
        let reply = bus.call(METHOD, Arguments::default()).unwrap();
        assert_eq!(reply.int32s().unwrap(), [4, -5]);
        assert!(reply.int32s::<1>().is_err());
    }

    #[test]
    fn a_message_cut_short_is_an_error() {
        let whole = method_call(METHOD, &Arguments::default().string("x"), 1);
        for len in FIXED_LEN..whole.len() - 6 {
            assert!(Message::parse(&whole[..len]).is_err() || len >= whole.len() - 16, "{len}");
        }
    }
}
