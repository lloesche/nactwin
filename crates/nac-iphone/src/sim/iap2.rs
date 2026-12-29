//! As much of iAP2 as the simulated devices speak: the link, and the head unit's login.
//!
//! What they send is made here, from bytes, so that the bridge isn't tested with itself alone.

use crate::carplay::wire::{
    ACK, AUTHENTICATION_FAILED, AUTHENTICATION_SUCCEEDED, CARPLAY_INTERFACE, GREETING,
    IDENTIFICATION_ACCEPTED, IDENTIFICATION_INFORMATION, IDENTIFICATION_REJECTED, Message,
    MessageReader, Packet, PacketReader, Piece, SYN, USB_HOST_TRANSPORT, parameter, parameters,
};
use crate::sim::Fault;

/// The iPhone's request for the unit's certificate, the certificate, the challenge and its answer.
const CERTIFICATE_REQUEST: u16 = 0xaa00;
const CERTIFICATE: u16 = 0xaa01;
const CHALLENGE: u16 = 0xaa02;
const AUTHENTICATION_RESPONSE: u16 = 0xaa03;
/// The parameters with the numbers of the messages the unit sends and those it receives.
const MESSAGES_SENT: u16 = 6;
const MESSAGES_RECEIVED: u16 = 7;

const START: [u8; 2] = [0xff, 0x5a];
const HEADER: usize = 9;
/// The control session, and how long a packet may be.
const CONTROL: u8 = 10;
const LENGTH: u16 = 1024;

/// `bytes` and the checksum that makes their sum 0.
fn with_checksum(mut bytes: Vec<u8>) -> Vec<u8> {
    let sum = bytes.iter().copied().fold(0, u8::wrapping_add);
    bytes.push(sum.wrapping_neg());
    bytes
}

/// A parameter with a text.
fn text(identifier: u16, text: &str) -> Vec<u8> {
    parameter(identifier, &[text.as_bytes(), &[0]].concat())
}

/// The data of the first of `parameters` with this identifier.
fn find<'a>(parameters: &[(u16, &'a [u8])], identifier: u16) -> Option<&'a [u8]> {
    parameters.iter().find(|(found, _)| *found == identifier).map(|(_, data)| *data)
}

/// A link packet.
pub(crate) fn packet(
    control: u8,
    sequence: u8,
    acknowledged: u8,
    session: u8,
    payload: &[u8],
) -> Vec<u8> {
    let length = HEADER + payload.len() + usize::from(!payload.is_empty());
    let [high, low] = (length as u16).to_be_bytes();
    let [start, second] = START;
    let header = vec![start, second, high, low, control, sequence, acknowledged, session];
    let payload = if payload.is_empty() { Vec::new() } else { with_checksum(payload.to_vec()) };
    [with_checksum(header), payload].concat()
}

/// A packet that negotiates the link: how long the sender takes packets to be, and the sessions'
/// identifiers and types.
pub(crate) fn negotiation(
    control: u8,
    sequence: u8,
    acknowledged: u8,
    length: u16,
    sessions: &[(u8, u8)],
) -> Vec<u8> {
    let [high, low] = length.to_be_bytes();
    // The link's version, how much may be under way, and times.
    let mut payload = vec![1, 5, high, low, 0x04, 0, 0, 23, 30, 3];
    payload.extend(sessions.iter().flat_map(|&(session, kind)| [session, kind, 1]));
    packet(control, sequence, acknowledged, 0, &payload)
}

/// The head unit's identification, with `interface` as the one for CarPlay.
pub(crate) fn identification(interface: u8) -> Message {
    let host = [
        parameter(0, &[0, 1]),
        text(1, "USB host"),
        parameter(2, &[]),
        parameter(CARPLAY_INTERFACE, &[interface]),
        parameter(4, &[]),
    ];
    let parameters = [
        text(0, "Head unit"),
        parameter(MESSAGES_SENT, &[0x4e, 0x01]),
        parameter(MESSAGES_RECEIVED, &[0x4e, 0x09]),
        parameter(USB_HOST_TRANSPORT, &host.concat()),
    ];
    Message::new(IDENTIFICATION_INFORMATION, &parameters.concat())
}

/// An end of the link, once it is negotiated.
struct End {
    sent: u8,
    received: u8,
    messages: MessageReader,
}

impl End {
    fn new(sent: u8, received: u8) -> Self {
        Self { sent, received, messages: MessageReader::default() }
    }

    fn acknowledgement(&self) -> Vec<u8> {
        packet(ACK, self.sent, self.received, 0, &[])
    }

    fn send(&mut self, message: &Message) -> Vec<u8> {
        self.sent = self.sent.wrapping_add(1);
        packet(ACK, self.sent, self.received, CONTROL, message.bytes())
    }

    /// The messages in a packet. One that comes again has none.
    fn take(&mut self, packet: &Packet) -> Vec<Message> {
        let Some(payload) = &packet.payload else { return Vec::new() };
        if packet.sequence == self.received {
            return Vec::new();
        }
        assert_eq!(packet.sequence, self.received.wrapping_add(1), "no number is left out");
        assert!(packet.encode().len() <= LENGTH.into());
        self.received = packet.sequence;
        self.messages.push(payload)
    }
}

/// The iPhone's side. Until the link is negotiated, it sends back the packets it is sent.
#[derive(Default)]
pub(super) struct PhoneSide {
    reader: PacketReader,
    end: Option<End>,
    /// The interface of its network for CarPlay.
    interface: u8,
    /// The interface the head unit has named, once its identification is accepted.
    pub identified: Option<u8>,
    /// Whether it has accepted the head unit's authentication.
    is_authenticated: bool,
}

impl PhoneSide {
    /// `interface` is that of its network for CarPlay.
    pub fn new(interface: u8) -> Self {
        Self { interface, ..Self::default() }
    }

    /// Whether it uses the head unit's CarPlay service, once it finds it: the unit has logged on and
    /// named the right interface.
    pub fn takes_carplay(&self) -> bool {
        self.is_authenticated && self.identified == Some(self.interface)
    }

    /// Takes what it is sent. Returns what it sends, with this `fault`.
    pub fn feed(&mut self, bytes: &[u8], fault: Option<Fault>) -> Vec<u8> {
        let mut replies = Vec::new();
        for piece in self.reader.push(bytes) {
            let packet = match (piece, &self.end) {
                (Piece::Packet(packet), _) if packet.control & SYN != 0 => {
                    const FIRST: u8 = 100;
                    self.end = Some(End::new(FIRST, packet.sequence));
                    let sessions = [(CONTROL, 0)];
                    let received = packet.sequence;
                    replies.extend(negotiation(SYN | ACK, FIRST, received, LENGTH, &sessions));
                    continue;
                }
                (Piece::Packet(packet), Some(_)) => packet,
                (Piece::Packet(packet), None) => {
                    replies.extend(packet.encode());
                    continue;
                }
                (Piece::Greeting, _) => {
                    self.end = None;
                    replies.extend(GREETING);
                    continue;
                }
            };
            let mut end = self.end.take().expect("it is negotiated");
            for message in end.take(&packet) {
                for answer in self.answer(&message, fault) {
                    replies.extend(end.send(&answer));
                }
            }
            if packet.payload.is_some() {
                replies.extend(end.acknowledgement());
            }
            self.end = Some(end);
        }
        replies
    }

    fn answer(&mut self, message: &Message, fault: Option<Fault>) -> Vec<Message> {
        let empty = |identifier| Message::new(identifier, &[]);
        match message.identifier() {
            IDENTIFICATION_INFORMATION => {
                if fault == Some(Fault::Identification) {
                    return vec![Message::new(IDENTIFICATION_REJECTED, &parameter(0, &[]))];
                }
                let found = message.parameters().expect("good parameters");
                let transport = find(&found, USB_HOST_TRANSPORT).and_then(parameters);
                self.identified =
                    transport.and_then(|it| find(&it, CARPLAY_INTERFACE)?.first().copied());
                [IDENTIFICATION_ACCEPTED, CERTIFICATE_REQUEST].map(empty).into()
            }
            CERTIFICATE => vec![empty(CHALLENGE)],
            AUTHENTICATION_RESPONSE if fault == Some(Fault::Authentication) => {
                vec![empty(AUTHENTICATION_FAILED)]
            }
            AUTHENTICATION_RESPONSE => {
                self.is_authenticated = true;
                vec![empty(AUTHENTICATION_SUCCEEDED)]
            }
            _ => Vec::new(),
        }
    }
}

/// The head unit's side.
#[derive(Default)]
pub(super) struct UnitSide {
    reader: PacketReader,
    end: Option<End>,
    /// The identifiers of the messages that have come.
    pub received: Vec<u16>,
}

impl UnitSide {
    const FIRST: u8 = 6;

    /// Whether it has heard that the iPhone accepts it.
    pub fn is_logged_on(&self) -> bool {
        self.received.contains(&IDENTIFICATION_ACCEPTED)
            && self.received.contains(&AUTHENTICATION_SUCCEEDED)
    }

    /// What it says first.
    pub fn introduction() -> Vec<u8> {
        let sessions = [(CONTROL, 0)];
        [&GREETING[..], &negotiation(SYN, Self::FIRST, 0, LENGTH, &sessions)].concat()
    }

    /// Takes what it is sent. Returns what it sends: once the link is negotiated, an identification
    /// with `interface` as the one for CarPlay.
    pub fn feed(&mut self, bytes: &[u8], interface: u8) -> Vec<u8> {
        let mut replies = Vec::new();
        for piece in self.reader.push(bytes) {
            let Piece::Packet(packet) = piece else { continue };
            if packet.control & SYN != 0 {
                let end = self.end.insert(End::new(Self::FIRST, packet.sequence));
                replies.extend(end.acknowledgement());
                replies.extend(end.send(&identification(interface)));
            } else if let Some(mut end) = self.end.take() {
                for message in end.take(&packet) {
                    if let Some(answer) = self.answer(message.identifier()) {
                        replies.extend(end.send(&Message::new(answer, &[])));
                    }
                }
                if packet.payload.is_some() {
                    replies.extend(end.acknowledgement());
                }
                self.end = Some(end);
            }
        }
        replies
    }

    /// Takes a message, and returns its answer's identifier.
    fn answer(&mut self, message: u16) -> Option<u16> {
        self.received.push(message);
        match message {
            CERTIFICATE_REQUEST => Some(CERTIFICATE),
            CHALLENGE => Some(AUTHENTICATION_RESPONSE),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_iphone_takes_carplay_after_the_login_and_on_its_own_interface() {
        const INTERFACE: u8 = 3;
        for (named, takes) in [(INTERFACE, true), (1, false)] {
            let mut phone = PhoneSide::new(INTERFACE);
            phone.answer(&identification(named), None);
            assert!(!phone.takes_carplay(), "not before the login");
            phone.answer(&Message::new(AUTHENTICATION_RESPONSE, &[]), None);
            assert_eq!(phone.takes_carplay(), takes);
        }
    }
}
