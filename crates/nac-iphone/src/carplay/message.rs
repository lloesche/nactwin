//! The messages of iAP2's control session: nested parameters behind a header.

use std::ops::ControlFlow;

/// The start of a message: this, its length and its identifier. Parameters follow, each with its
/// length, its identifier and its data.
const START: [u8; 2] = [0x40, 0x40];
const HEADER: usize = 6;
const PARAMETER_HEADER: usize = 4;

/// A whole message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message(Vec<u8>);

impl Message {
    /// `parameters` as [`parameter`] makes them.
    pub fn new(identifier: u16, parameters: &[u8]) -> Self {
        let length = (HEADER + parameters.len()) as u16;
        let header = [&START[..], &length.to_be_bytes(), &identifier.to_be_bytes()].concat();
        Self([&header, parameters].concat())
    }

    pub fn identifier(&self) -> u16 {
        u16::from_be_bytes([self.0[4], self.0[5]])
    }

    /// Its parameters; `None` if their lengths don't fit.
    pub fn parameters(&self) -> Option<Vec<(u16, &[u8])>> {
        parameters(&self.0[HEADER..])
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// A parameter of a message, or of another parameter.
pub fn parameter(identifier: u16, data: &[u8]) -> Vec<u8> {
    let length = (PARAMETER_HEADER + data.len()) as u16;
    [&length.to_be_bytes()[..], &identifier.to_be_bytes(), data].concat()
}

/// The parameters `bytes` consists of; `None` if their lengths don't fit.
pub fn parameters(mut bytes: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut parameters = Vec::new();
    while !bytes.is_empty() {
        let &[high, low, first, second, ..] = bytes else { return None };
        let length = u16::from_be_bytes([high, low]).into();
        let data = bytes.get(PARAMETER_HEADER..length)?;
        parameters.push((u16::from_be_bytes([first, second]), data));
        bytes = &bytes[length..];
    }
    Some(parameters)
}

/// Puts messages together from the packets they came in, and leaves out what is none.
#[derive(Default)]
pub struct MessageReader {
    /// The message under way, as far as it has come.
    unread: Vec<u8>,
}

impl MessageReader {
    /// Takes the next packet's data.
    pub fn push(&mut self, payload: &[u8]) -> Vec<Message> {
        self.unread.extend_from_slice(payload);
        let mut messages = Vec::new();
        while let ControlFlow::Break(length) = message_length(&self.unread) {
            let Some(length) = length else {
                // No message: the next packet may start one.
                log::debug!("iPhone: {} bytes of iAP2 are no message", self.unread.len());
                self.unread.clear();
                break;
            };
            if self.unread.len() < length {
                break;
            }
            messages.push(Message(self.unread.drain(..length).collect()));
        }
        messages
    }
}

/// The length of the message `bytes` start with, `None` if they start with none. It goes on while
/// there are too few to tell.
fn message_length(bytes: &[u8]) -> ControlFlow<Option<usize>> {
    let start = bytes.len().min(START.len());
    if bytes[..start] != START[..start] {
        return ControlFlow::Break(None);
    }
    let Some(&[high, low]) = bytes.get(2..4) else { return ControlFlow::Continue(()) };
    let length = u16::from_be_bytes([high, low]).into();
    ControlFlow::Break((length >= HEADER).then_some(length))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_put_together_wherever_they_are_cut() {
        let first = Message::new(0x1d00, &[]);
        let second =
            Message::new(0x1d01, &[parameter(0, b"name\0"), parameter(6, &[1, 2])].concat());
        let sent = [first.bytes(), second.bytes(), first.bytes()].concat();
        let expected = [&first, &second, &first].map(Message::clone);
        for cut in 0..=sent.len() {
            let mut reader = MessageReader::default();
            let mut messages = reader.push(&sent[..cut]);
            messages.extend(reader.push(&sent[cut..]));
            assert_eq!(messages, expected, "cut at {cut}");
        }
        let mut reader = MessageReader::default();
        let messages: Vec<_> = sent.chunks(1).flat_map(|byte| reader.push(byte)).collect();
        assert_eq!(messages, expected);
        assert_eq!(second.parameters().unwrap(), [(0, &b"name\0"[..]), (6, &[1, 2])]);
    }

    #[test]
    fn what_is_no_message_ends_with_its_packet() {
        let mut reader = MessageReader::default();
        for other in [&[0x40, 0x41, 0, 9, 1][..], &[0x40, 0x40, 0, 5, 0x1d, 1]] {
            assert!(reader.push(other).is_empty());
        }
        let message = Message::new(0x1d00, &[]);
        assert_eq!(reader.push(message.bytes()), [message]);
    }

    #[test]
    fn parameters_have_to_fit() {
        assert_eq!(parameters(&[]), Some(Vec::new()));
        for bad in [&[0, 4, 0][..], &[0, 3, 0, 1], &[0, 0, 0, 1], &[0, 6, 0, 1, 1]] {
            assert_eq!(parameters(bad), None, "{bad:?}");
        }
    }
}
