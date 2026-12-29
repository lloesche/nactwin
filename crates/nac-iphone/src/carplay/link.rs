//! The bridge's end of an iAP2 link: its numbers, acknowledgements and resends.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::packet::{ACK, OVERHEAD, Packet};

/// What the other end takes, as it says when the link is negotiated.
#[derive(Clone, Debug)]
pub struct Limits {
    /// How many packets may be under way without an acknowledgement.
    window: usize,
    /// How long a packet's payload may be.
    payload: usize,
    /// `None` for a link that relies on what is below it and acknowledges nothing.
    resends: Option<Resends>,
}

#[derive(Clone, Debug)]
struct Resends {
    /// How long an acknowledgement may take.
    after: Duration,
    /// How often in a row it may be missing.
    most: u8,
}

impl Limits {
    /// From a negotiation's payload.
    pub fn parse(payload: &[u8]) -> Option<Self> {
        // The version comes first; the times are in milliseconds, the second for acknowledgements.
        let &[_, window, length_high, length_low, after_high, after_low, _, _, most, ..] = payload
        else {
            return None;
        };
        let after = u16::from_be_bytes([after_high, after_low]);
        let length = usize::from(u16::from_be_bytes([length_high, length_low]));
        Some(Self {
            // More couldn't be told apart by their numbers.
            window: window.clamp(1, 127).into(),
            payload: length.saturating_sub(OVERHEAD).max(1),
            resends: (after > 0 && most > 0)
                .then(|| Resends { after: Duration::from_millis(after.into()), most }),
        })
    }
}

/// A session's data, for a packet of its own.
struct Data {
    session: u8,
    payload: Vec<u8>,
}

/// The bridge's end of the link with one side.
pub struct Link {
    limits: Limits,
    /// The number of the newest packet the other end has acknowledged. Those under way follow it.
    acknowledged: u8,
    under_way: VecDeque<Data>,
    waiting: VecDeque<Data>,
    /// The number of the newest packet that has come in order.
    received: u8,
    /// Whether the other end is to be told of that.
    owes: bool,
    /// When the packets under way are sent again.
    resend_at: Option<Instant>,
    resends: u8,
}

impl Link {
    /// After a negotiation in which the other end was told the number `sent` and told `received`.
    pub fn new(limits: Limits, sent: u8, received: u8) -> Self {
        Self {
            limits,
            acknowledged: sent,
            under_way: VecDeque::new(),
            waiting: VecDeque::new(),
            received,
            owes: false,
            resend_at: None,
            resends: 0,
        }
    }

    fn sent(&self) -> u8 {
        self.acknowledged.wrapping_add(self.under_way.len() as u8)
    }

    /// Takes the number of a packet with data that has come. Returns whether it is the next one:
    /// others have come before, or follow one that is missing and will be sent again.
    pub fn accept(&mut self, sequence: u8) -> bool {
        self.owes = true;
        let is_next = sequence == self.received.wrapping_add(1);
        if is_next {
            self.received = sequence;
        }
        is_next
    }

    /// Has the other end told again up to where its packets have come.
    pub fn confirm(&mut self) {
        self.owes = true;
    }

    /// Takes an acknowledgement.
    pub fn acknowledge(&mut self, number: u8, now: Instant) {
        let count = usize::from(number.wrapping_sub(self.acknowledged));
        // Any other number is an old one.
        if (1..=self.under_way.len()).contains(&count) {
            self.under_way.drain(..count);
            self.acknowledged = number;
            self.resends = 0;
            self.resend_at = None;
            self.wait_for_acknowledgement(now);
        }
    }

    /// Whether the other end has all it was sent, as far as it says that.
    pub fn is_settled(&self) -> bool {
        self.under_way.is_empty() && self.waiting.is_empty()
    }

    /// How many bytes wait for room.
    pub fn backlog(&self) -> usize {
        self.waiting.iter().map(|data| data.payload.len()).sum()
    }

    /// Queues data that has to stay in one packet, as the other side sent it.
    pub fn queue(&mut self, session: u8, payload: Vec<u8>) {
        self.waiting.push_back(Data { session, payload });
    }

    /// Queues a message, in as many packets as it needs.
    pub fn queue_message(&mut self, session: u8, message: &[u8]) {
        for payload in message.chunks(self.limits.payload) {
            self.queue(session, payload.to_vec());
        }
    }

    /// Adds to `out` what can be sent now.
    pub fn write(&mut self, now: Instant, out: &mut Vec<u8>) {
        while self.under_way.len() < self.limits.window
            && let Some(data) = self.waiting.pop_front()
        {
            let sequence = self.sent().wrapping_add(1);
            out.extend(self.packet(sequence, &data).encode());
            if self.limits.resends.is_some() {
                self.under_way.push_back(data);
                self.wait_for_acknowledgement(now);
            } else {
                self.acknowledged = sequence;
            }
            // Every packet acknowledges.
            self.owes = false;
        }
        if std::mem::take(&mut self.owes) {
            out.extend(self.control(ACK).encode());
        }
    }

    /// Adds the packets under way to `out` again if their acknowledgement is overdue. Returns
    /// whether the other end still counts as there: it doesn't once that has happened too often.
    pub fn check(&mut self, now: Instant, out: &mut Vec<u8>) -> bool {
        if self.resend_at.is_none_or(|at| now < at) {
            return true;
        }
        if self.limits.resends.as_ref().is_some_and(|resends| self.resends >= resends.most) {
            return false;
        }
        self.resends += 1;
        self.resend(now, out);
        true
    }

    /// Adds the packets under way to `out` again: the other end is there, but misses one.
    pub fn resend(&mut self, now: Instant, out: &mut Vec<u8>) {
        for (step, data) in (1..).zip(&self.under_way) {
            out.extend(self.packet(self.acknowledged.wrapping_add(step), data).encode());
        }
        self.resend_at = None;
        self.wait_for_acknowledgement(now);
    }

    /// A packet without data: it has the number of the last one with data.
    pub fn control(&self, control: u8) -> Packet {
        Packet {
            control,
            sequence: self.sent(),
            acknowledged: self.received,
            session: 0,
            payload: None,
        }
    }

    fn packet(&self, sequence: u8, Data { session, payload }: &Data) -> Packet {
        Packet {
            control: ACK,
            sequence,
            acknowledged: self.received,
            session: *session,
            payload: Some(payload.clone()),
        }
    }

    fn wait_for_acknowledgement(&mut self, now: Instant) {
        if let Some(Resends { after, .. }) = self.limits.resends
            && !self.under_way.is_empty()
        {
            self.resend_at.get_or_insert(now + after);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::iap2::packet;

    const AFTER: Duration = Duration::from_secs(1);
    const SESSION: u8 = 10;

    /// To an end that takes `window` packets of 4 bytes of data, and resends as often.
    fn link(window: u8, most: u8) -> Link {
        let after = (AFTER.as_millis() as u16).to_be_bytes();
        let payload = [1, window, 0, OVERHEAD as u8 + 4, after[0], after[1], 0, 23, most, 3];
        Link::new(Limits::parse(&payload).unwrap(), 254, 20)
    }

    fn written(link: &mut Link, now: Instant) -> Vec<u8> {
        let mut out = Vec::new();
        link.write(now, &mut out);
        out
    }

    /// What is sent again, `None` if the other end is given up.
    fn checked(link: &mut Link, now: Instant) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        link.check(now, &mut out).then_some(out)
    }

    #[test]
    fn a_long_message_needs_several_packets_and_the_window() {
        let (mut link, now) = (link(2, 3), Instant::now());
        link.queue_message(SESSION, b"abcdefghij");
        let [first, second, third] = [(255, &b"abcd"[..]), (0, b"efgh"), (1, b"ij")]
            .map(|(sequence, data)| packet(ACK, sequence, 20, SESSION, data));
        assert_eq!(written(&mut link, now), [first, second].concat());
        link.acknowledge(250, now);
        assert!(written(&mut link, now).is_empty(), "an old acknowledgement");
        link.acknowledge(255, now);
        assert_eq!(written(&mut link, now), third);
    }

    #[test]
    fn what_isnt_acknowledged_is_sent_again_but_not_for_good() {
        let (mut link, start) = (link(5, 2), Instant::now());
        link.queue(SESSION, b"a".to_vec());
        link.queue(SESSION, b"b".to_vec());
        let sent = written(&mut link, start);
        assert_eq!(checked(&mut link, start), Some(Vec::new()));
        assert_eq!(checked(&mut link, start + AFTER), Some(sent));
        assert_eq!(checked(&mut link, start + AFTER), Some(Vec::new()));
        // One that says it misses something isn't silent.
        for _ in 0..5 {
            link.resend(start + AFTER, &mut Vec::new());
        }
        // The first has come, and the count starts anew.
        link.acknowledge(255, start + AFTER);
        let second = packet(ACK, 0, 20, SESSION, b"b");
        for times in 2..4 {
            assert_eq!(checked(&mut link, start + AFTER * times), Some(second.clone()));
        }
        assert_eq!(checked(&mut link, start + AFTER * 4), None);
    }

    #[test]
    fn a_link_without_acknowledgements_waits_for_none() {
        let (mut link, now) = (link(1, 0), Instant::now());
        link.queue(SESSION, b"a".to_vec());
        link.queue(SESSION, b"b".to_vec());
        let sent = [packet(ACK, 255, 20, SESSION, b"a"), packet(ACK, 0, 20, SESSION, b"b")];
        assert_eq!(written(&mut link, now), sent.concat());
        assert_eq!(checked(&mut link, now + AFTER * 100), Some(Vec::new()));
    }

    #[test]
    fn only_the_next_packet_is_taken_and_each_is_acknowledged() {
        let (mut link, now) = (link(5, 3), Instant::now());
        for (sequence, is_next, acknowledged) in [(21, true, 21), (21, false, 21), (23, false, 21)]
        {
            assert_eq!(link.accept(sequence), is_next);
            assert_eq!(written(&mut link, now), packet(ACK, 254, acknowledged, 0, &[]));
        }
        assert!(written(&mut link, now).is_empty());
    }
}
