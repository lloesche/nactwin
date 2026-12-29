//! The iAP2 link between the head unit and the iPhone, ended by the bridge on both sides.
//!
//! The bridge changes one message, the unit's identification, which may be cut into packets anywhere.
//! To change it, the bridge has to have it whole, and so to hold back its first packets, though their
//! sender may wait for the acknowledgement before it sends the rest. So the bridge has a link of its
//! own with each side ([`Link`]), which numbers, acknowledges and resends by itself, and hands whole
//! messages from one to the other. Their lengths don't matter then, though the one change there is
//! keeps the length.
//!
//! Only the negotiation passes unchanged, with greetings and packets before it. Each side thereby
//! knows what the other one takes, and which sessions there are.

use std::time::Instant;

use super::Side;
use super::link::{Limits, Link};
use super::message::{Message, MessageReader};
use super::packet::{ACK, EAK, GREETING, Packet, PacketReader, Piece, RST, SYN};

/// Where a negotiation lists the sessions: identifier, type and version of each.
const SESSIONS: usize = 10;
const CONTROL_SESSION: u8 = 0;

/// Takes a side's message and returns what the other side gets instead.
pub type Edit<'a> = dyn FnMut(Side, Message) -> Message + 'a;

#[derive(Default)]
pub struct Relay {
    readers: [PacketReader; 2],
    negotiations: [Option<Negotiation>; 2],
    linked: Option<Linked>,
    output: [Vec<u8>; 2],
}

/// What a side has said to negotiate the link.
struct Negotiation {
    packet: Packet,
    limits: Limits,
}

impl Negotiation {
    fn new(packet: Packet) -> Option<Self> {
        let limits = Limits::parse(packet.payload.as_ref()?)?;
        Some(Self { packet, limits })
    }

    /// Whether it accepts the other side's.
    fn is_answer(&self) -> bool {
        self.packet.control & ACK != 0
    }

    fn control_session(&self) -> Option<u8> {
        let sessions = self.packet.payload.as_ref()?.get(SESSIONS..)?.as_chunks::<3>().0;
        sessions.iter().find(|[_, kind, _]| *kind == CONTROL_SESSION).map(|[session, ..]| *session)
    }
}

/// The links with both sides, once they are negotiated.
struct Linked {
    links: [Link; 2],
    messages: [MessageReader; 2],
    control_session: Option<u8>,
}

impl Relay {
    /// Takes the next bytes of a side.
    pub fn take(&mut self, from: Side, bytes: &[u8], now: Instant, edit: &mut Edit<'_>) {
        let pieces = self.readers[from as usize].push(bytes);
        self.follow(from, pieces, now, edit);
    }

    /// Notes that a side has paused: the rest of a packet isn't coming any more.
    pub fn pause(&mut self, from: Side, now: Instant, edit: &mut Edit<'_>) {
        let pieces = self.readers[from as usize].flush();
        self.follow(from, pieces, now, edit);
    }

    /// Whether the two sides can exchange messages.
    pub fn is_linked(&self) -> bool {
        self.linked.as_ref().is_some_and(|linked| linked.control_session.is_some())
    }

    /// Whether a side has all it was sent, as far as it says that.
    pub fn is_settled(&self, side: Side) -> bool {
        self.linked.as_ref().is_some_and(|linked| linked.links[side as usize].is_settled())
    }

    /// How many bytes wait for a side: to be taken by [`Self::output`], or until it acknowledges what
    /// it has.
    pub fn waiting(&self, side: Side) -> usize {
        let backlog =
            self.linked.as_ref().map_or(0, |linked| linked.links[side as usize].backlog());
        self.output[side as usize].len() + backlog
    }

    /// Sends again what is overdue. An error names the side that acknowledges nothing any more.
    pub fn check(&mut self, now: Instant) -> Result<(), Side> {
        if let Some(linked) = &mut self.linked {
            for side in Side::BOTH {
                let out = &mut self.output[side as usize];
                if !linked.links[side as usize].check(now, out) {
                    return Err(side);
                }
            }
        }
        Ok(())
    }

    pub fn has_output(&self, to: Side) -> bool {
        !self.output[to as usize].is_empty()
    }

    /// Takes the bytes there are for a side.
    pub fn output(&mut self, to: Side) -> Vec<u8> {
        std::mem::take(&mut self.output[to as usize])
    }

    fn follow(&mut self, from: Side, pieces: Vec<Piece>, now: Instant, edit: &mut Edit<'_>) {
        for piece in pieces {
            match piece {
                Piece::Packet(packet) => self.packet(from, packet, now, edit),
                Piece::Greeting => {
                    // Another link follows. The answer to a greeting may cross with a proposal.
                    if self.linked.is_some() {
                        self.forget_link();
                    }
                    self.output[from.other() as usize].extend(GREETING);
                }
            }
        }
        self.write(now);
    }

    fn write(&mut self, now: Instant) {
        if let Some(linked) = &mut self.linked {
            for (link, out) in linked.links.iter_mut().zip(&mut self.output) {
                link.write(now, out);
            }
        }
    }

    fn forget_link(&mut self) {
        self.linked = None;
        self.negotiations = Default::default();
    }

    fn packet(&mut self, from: Side, packet: Packet, now: Instant, edit: &mut Edit<'_>) {
        if packet.control & SYN != 0 {
            return self.negotiate(from, packet);
        }
        if self.linked.is_none() {
            self.linked = self.agreement(from, &packet);
        }
        let ends = packet.control & RST != 0;
        match &mut self.linked {
            Some(linked) => {
                let out = &mut self.output[from as usize];
                let forwarded = linked.packet(from, packet, now, edit, out);
                let forwarded = forwarded.map(|packet| packet.encode()).unwrap_or_default();
                self.output[from.other() as usize].extend(forwarded);
            }
            None => self.output[from.other() as usize].extend(packet.encode()),
        }
        if ends {
            self.forget_link();
        }
    }

    fn negotiate(&mut self, from: Side, packet: Packet) {
        let known = self.negotiations[from as usize].as_ref();
        let is_known = known.is_some_and(|known| known.packet == packet);
        if packet.control & ACK != 0 {
            if is_known && let Some(linked) = &mut self.linked {
                // Sent again before the acknowledgement was there.
                return linked.links[from as usize].confirm();
            }
        } else if !is_known || self.linked.is_some() {
            self.negotiations = Default::default();
        }
        self.linked = None;
        self.output[from.other() as usize].extend(packet.encode());
        self.negotiations[from as usize] = Negotiation::new(packet);
    }

    /// The links, if `packet` acknowledges the answer to what its sender proposed.
    fn agreement(&self, from: Side, packet: &Packet) -> Option<Linked> {
        let proposal = self.negotiations[from as usize].as_ref()?;
        let answer = self.negotiations[from.other() as usize].as_ref()?;
        let is_agreed = !proposal.is_answer()
            && answer.is_answer()
            && packet.control & ACK != 0
            && packet.acknowledged == answer.packet.sequence;
        is_agreed.then(|| {
            // Each side knows the other's numbers, so the bridge goes on from them.
            let link = |side: Side| {
                let [its, others] = [side, side.other()]
                    .map(|side| self.negotiations[side as usize].as_ref().expect("both are there"));
                Link::new(its.limits.clone(), others.packet.sequence, its.packet.sequence)
            };
            let mut links = Side::BOTH.map(link);
            // The acknowledgement in `packet` is for it.
            links[from.other() as usize].confirm();
            let control_session = proposal.control_session();
            Linked { links, messages: Default::default(), control_session }
        })
    }
}

impl Linked {
    /// Takes a packet after the negotiation. Returns it with the other link's numbers if it is about
    /// the link itself. What its sender misses is added to `out`.
    fn packet(
        &mut self,
        from: Side,
        packet: Packet,
        now: Instant,
        edit: &mut Edit<'_>,
        out: &mut Vec<u8>,
    ) -> Option<Packet> {
        let Packet { control, sequence, acknowledged, session, payload } = packet;
        let link = &mut self.links[from as usize];
        if control & ACK != 0 {
            link.acknowledge(acknowledged, now);
        }
        if control & !(ACK | EAK) != 0 {
            return Some(self.links[from.other() as usize].control(control));
        }
        if control & EAK != 0 {
            link.resend(now, out);
        } else if let Some(payload) = payload
            && link.accept(sequence)
        {
            self.data(from, session, payload, edit);
        }
        None
    }

    fn data(&mut self, from: Side, session: u8, payload: Vec<u8>, edit: &mut Edit<'_>) {
        let link = &mut self.links[from.other() as usize];
        if self.control_session != Some(session) {
            return link.queue(session, payload);
        }
        for message in self.messages[from as usize].push(&payload) {
            link.queue_message(session, edit(from, message).bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::sim::iap2::{negotiation, packet};

    const CONTROL: u8 = 10;
    const FILES: u8 = 11;
    const SESSIONS: [(u8, u8); 2] = [(CONTROL, 0), (FILES, 1)];
    /// The number each side negotiates with, and the length of the packets it takes.
    const UNIT: (u8, u16) = (6, 1024);
    const PHONE: (u8, u16) = (100, 64);
    /// How long an acknowledgement may take according to [`negotiation`].
    const RESEND: Duration = Duration::from_millis(1024);

    const PASSED: u16 = 1;
    const LENGTHENED: u16 = 2;

    /// Does what a message's identifier says.
    fn edit(_: Side, message: Message) -> Message {
        if message.identifier() == LENGTHENED { long() } else { message }
    }

    fn message(identifier: u16) -> Vec<u8> {
        Message::new(identifier, &[]).bytes().to_vec()
    }

    /// It takes the iPhone two packets.
    fn long() -> Message {
        Message::new(LENGTHENED, &[7; 100])
    }

    fn unit_proposes() -> Vec<u8> {
        negotiation(SYN, UNIT.0, 0, UNIT.1, &SESSIONS)
    }

    fn phone_answers() -> Vec<u8> {
        negotiation(SYN | ACK, PHONE.0, UNIT.0, PHONE.1, &SESSIONS)
    }

    struct Wire {
        relay: Relay,
        now: Instant,
    }

    impl Wire {
        fn new() -> Self {
            Self { relay: Relay::default(), now: Instant::now() }
        }

        /// After the negotiation.
        fn linked() -> Self {
            let mut wire = Self::new();
            wire.link();
            wire
        }

        fn link(&mut self) {
            assert_eq!(self.take(Side::Unit, &unit_proposes()), [vec![], unit_proposes()]);
            assert_eq!(self.take(Side::Phone, &phone_answers()), [phone_answers(), vec![]]);
            assert!(!self.relay.is_linked());
            let acknowledgement = packet(ACK, UNIT.0, PHONE.0, 0, &[]);
            let sent = self.take(Side::Unit, &acknowledgement);
            assert_eq!(sent, [vec![], acknowledgement]);
            assert!(self.relay.is_linked());
        }

        /// What the unit and the iPhone get when a side sends `bytes`.
        fn take(&mut self, from: Side, bytes: &[u8]) -> [Vec<u8>; 2] {
            self.relay.take(from, bytes, self.now, &mut edit);
            self.output()
        }

        fn output(&mut self) -> [Vec<u8>; 2] {
            Side::BOTH.map(|side| self.relay.output(side))
        }
    }

    #[test]
    fn greetings_and_packets_before_the_negotiation_pass_unchanged() {
        let mut wire = Wire::new();
        let sent = [&GREETING[..], &packet(ACK, 7, 0, CONTROL, &message(LENGTHENED))];
        for bytes in sent {
            assert_eq!(wire.take(Side::Unit, bytes), [vec![], bytes.to_vec()]);
            assert_eq!(wire.take(Side::Phone, bytes), [bytes.to_vec(), vec![]]);
        }
        wire.link();
    }

    #[test]
    fn each_side_has_numbers_without_gaps() {
        let mut wire = Wire::linked();
        // The iPhone gets two packets for this one, 7 and 8, which the unit doesn't know.
        wire.take(Side::Unit, &packet(ACK, 7, 100, CONTROL, &message(LENGTHENED)));
        let sent = wire.take(Side::Unit, &packet(ACK, 8, 100, CONTROL, &message(PASSED)));
        assert_eq!(sent[0], packet(ACK, 100, 8, 0, &[]));
        assert_eq!(sent[1], packet(ACK, 9, 100, CONTROL, &message(PASSED)));
        let sent = wire.take(Side::Phone, &packet(ACK, 101, 9, CONTROL, &message(PASSED)));
        assert_eq!(sent[0], packet(ACK, 101, 8, CONTROL, &message(PASSED)));
        assert_eq!(sent[1], packet(ACK, 9, 101, 0, &[]));
    }

    #[test]
    fn a_message_is_edited_wherever_it_is_cut() {
        let sent = [message(PASSED), message(LENGTHENED), message(PASSED)].concat();
        for cut in 1..sent.len() {
            let mut wire = Wire::linked();
            let mut out = Vec::new();
            for (sequence, data) in (7..).zip([&sent[..cut], &sent[cut..]]) {
                let packet = packet(ACK, sequence, 100, CONTROL, data);
                let [to_unit, to_phone] = wire.take(Side::Unit, &packet);
                assert_eq!(to_unit, crate::sim::iap2::packet(ACK, 100, sequence, 0, &[]));
                out.extend(to_phone);
            }
            // Of the length the iPhone takes.
            let long = long();
            let (first, second) = long.bytes().split_at(54);
            let passed = message(PASSED);
            let expected = [&passed[..], first, second, &passed];
            let expected = (7..).zip(expected);
            let expected: Vec<_> =
                expected.flat_map(|(at, data)| packet(ACK, at, 100, CONTROL, data)).collect();
            assert_eq!(out, expected, "cut at {cut}");
        }
    }

    #[test]
    fn other_sessions_keep_their_packets() {
        let mut wire = Wire::linked();
        let sent = [packet(ACK, 101, 6, FILES, b"a"), packet(ACK, 102, 6, FILES, &[0; 900])];
        assert_eq!(wire.take(Side::Phone, &sent.concat())[0], sent.concat());
    }

    #[test]
    fn a_packet_sent_again_is_acknowledged_and_no_more() {
        let mut wire = Wire::linked();
        let from_unit = packet(ACK, 7, 100, CONTROL, &message(LENGTHENED));
        assert!(!wire.take(Side::Unit, &from_unit)[1].is_empty());
        let again = [packet(ACK, 100, 7, 0, &[]), vec![]];
        assert_eq!(wire.take(Side::Unit, &from_unit), again);
        // The same from the iPhone, which has acknowledged both its packets besides.
        let from_phone = packet(ACK, 101, 8, CONTROL, &message(PASSED));
        assert!(!wire.take(Side::Phone, &from_phone)[0].is_empty());
        assert_eq!(wire.take(Side::Phone, &from_phone), [vec![], packet(ACK, 8, 101, 0, &[])]);
        // One that was broken on its way isn't acknowledged, nor is the one after it taken.
        let [next, after] =
            [8, 9].map(|sequence| packet(ACK, sequence, 101, CONTROL, &message(PASSED)));
        let mut broken = next.clone();
        *broken.last_mut().unwrap() ^= 1;
        assert_eq!(wire.take(Side::Unit, &broken), [vec![], vec![]]);
        assert_eq!(wire.take(Side::Unit, &after), [packet(ACK, 101, 7, 0, &[]), vec![]]);
        let passed = packet(ACK, 9, 101, CONTROL, &message(PASSED));
        assert_eq!(wire.take(Side::Unit, &next)[1], passed);
    }

    #[test]
    fn the_bridge_sends_again_what_a_side_doesnt_acknowledge() {
        let mut wire = Wire::linked();
        let sent = wire.take(Side::Unit, &packet(ACK, 7, 100, CONTROL, &message(PASSED)));
        let to_unit = wire.take(Side::Phone, &packet(ACK, 101, 6, CONTROL, &message(PASSED)));
        wire.now += RESEND;
        assert_eq!(wire.relay.check(wire.now), Ok(()));
        // With what has come meanwhile.
        let again = packet(ACK, 7, 101, CONTROL, &message(PASSED));
        assert_ne!(sent[1], again);
        assert_eq!(wire.output(), [to_unit[0].clone(), again.clone()]);
        // A list of what has come after a gap has it sent at once.
        let gap = packet(ACK | EAK, 101, 6, 0, &[9]);
        assert_eq!(wire.take(Side::Phone, &gap), [vec![], again]);
        // The iPhone acknowledges, the unit never does.
        wire.take(Side::Phone, &packet(ACK, 101, 7, 0, &[]));
        let mut checks = (0..100).map(|_| {
            wire.now += RESEND;
            wire.relay.check(wire.now)
        });
        assert_eq!(checks.find(Result::is_err), Some(Err(Side::Unit)));
    }

    #[test]
    fn negotiations_sent_again_dont_confuse_it() {
        let mut wire = Wire::new();
        // The iPhone's answer is on its way when the unit proposes again.
        wire.take(Side::Unit, &unit_proposes());
        wire.take(Side::Phone, &phone_answers());
        assert_eq!(wire.take(Side::Unit, &unit_proposes())[1], unit_proposes());
        let acknowledgement = packet(ACK, 6, 100, 0, &[]);
        assert_eq!(wire.take(Side::Unit, &acknowledgement)[1], acknowledgement);
        // Its answer to that comes when they are linked.
        let sent = wire.take(Side::Phone, &phone_answers());
        assert_eq!(sent, [vec![], acknowledgement]);
        assert!(wire.relay.is_linked());
    }

    #[test]
    fn a_side_may_start_afresh_at_any_time() {
        let mut wire = Wire::linked();
        // Within a message, too.
        wire.take(Side::Unit, &packet(ACK, 7, 100, CONTROL, &message(PASSED)[..3]));
        wire.link();
        assert_eq!(wire.take(Side::Unit, b"noise"), [vec![], vec![]]);
        let (start, rest) = GREETING.split_at(3);
        assert_eq!(wire.take(Side::Unit, start), [vec![], vec![]]);
        assert_eq!(wire.take(Side::Unit, rest), [vec![], GREETING.to_vec()]);
        wire.link();
        wire.take(Side::Unit, &packet(ACK, 7, 100, CONTROL, &message(LENGTHENED)));
        let reset = wire.take(Side::Unit, &packet(RST, 7, 100, 0, &[]));
        assert_eq!(reset, [vec![], packet(RST, 8, 100, 0, &[])]);
        wire.link();
    }

    #[test]
    fn a_pause_drops_the_start_of_a_packet() {
        let mut wire = Wire::linked();
        let whole = packet(ACK, 7, 100, CONTROL, &message(PASSED));
        wire.take(Side::Unit, &whole[..12]);
        wire.relay.pause(Side::Unit, wire.now, &mut edit);
        assert_eq!(wire.output(), [vec![], vec![]]);
        assert_eq!(wire.take(Side::Unit, &whole)[1], whole);
    }
}
