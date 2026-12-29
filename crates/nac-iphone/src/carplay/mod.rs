//! What the bridge itself does for CarPlay.
//!
//! The firmware expects an iPhone that is its USB host. The iPhone here is a USB device. It finds the
//! unit's CarPlay service and connects to it by itself all the same, if the unit's identification names
//! the right USB interface. [`CarPlay`] stands in the middle of the iAP2 connection and sees to that
//! ([`identification`]); all else passes unchanged ([`relay`]). How far the two have come, and when it
//! is given up, is [`attempt`]'s.

mod attempt;
mod frames;
mod identification;
mod link;
mod message;
mod packet;
mod relay;

/// What the simulated devices share with the bridge.
#[cfg(any(test, feature = "testing"))]
pub(crate) mod wire {
    pub use super::frames::{Segment, announced_port};
    pub use super::identification::{
        CARPLAY_INTERFACE, IDENTIFICATION_ACCEPTED, IDENTIFICATION_INFORMATION,
        IDENTIFICATION_REJECTED, USB_HOST_TRANSPORT,
    };
    pub use super::message::{Message, MessageReader, parameter, parameters};
    pub use super::packet::{ACK, GREETING, Packet, PacketReader, Piece, SYN};
    pub use super::{AUTHENTICATION_FAILED, AUTHENTICATION_SUCCEEDED};
}

use std::fmt;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nac_link::Stop;

use self::attempt::{Attempt, LinkState};
use self::identification::{
    IDENTIFICATION_ACCEPTED, IDENTIFICATION_INFORMATION, IDENTIFICATION_REJECTED,
};
use self::message::Message;
use self::relay::Relay;
use crate::host::lock;
use crate::{Error, POLL, Progress};

/// The iPhone's verdict on the unit's authentication.
pub const AUTHENTICATION_FAILED: u16 = 0xaa04;
pub const AUTHENTICATION_SUCCEEDED: u16 = 0xaa05;

/// How many bytes may wait for a side that takes them too slowly.
const MOST_WAITING: usize = 1 << 20;

/// An end of the bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Unit,
    Phone,
}

impl Side {
    const BOTH: [Self; 2] = [Self::Unit, Self::Phone];

    fn other(self) -> Self {
        match self {
            Self::Unit => Self::Phone,
            Self::Phone => Self::Unit,
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unit => "the head unit",
            Self::Phone => "the iPhone",
        })
    }
}

/// The iAP2 connection of the unit with the iPhone, and how far the two have come. Each side's
/// bytes are given to it by one thread and taken from it by another, so that a side that takes
/// nothing doesn't hold up the other one.
pub(crate) struct CarPlay<'a> {
    conversation: Mutex<Conversation>,
    /// The login may have ended, or there may be bytes for a side.
    moved: Condvar,
    /// The control interface of the iPhone's network for CarPlay.
    interface: u8,
    tell: &'a (dyn Fn(Progress) + Sync),
}

struct Conversation {
    relay: Relay,
    attempt: Attempt,
    /// What the owner of the bridge was told last.
    told: Progress,
}

/// Changes a side's message, and learns from it. Returns what the other side gets now.
fn edit(attempt: &mut Attempt, interface: u8, from: Side, message: Message) -> Message {
    match (from, message.identifier()) {
        (Side::Unit, IDENTIFICATION_INFORMATION) => {
            attempt.is_introduced = true;
            return identification::translate(message, interface);
        }
        (Side::Phone, IDENTIFICATION_ACCEPTED) => attempt.is_identified = true,
        (Side::Phone, IDENTIFICATION_REJECTED) => attempt.refuse(Error::NotIdentified),
        (Side::Phone, AUTHENTICATION_SUCCEEDED) => attempt.is_authenticated = true,
        (Side::Phone, AUTHENTICATION_FAILED) => attempt.refuse(Error::NotAuthenticated),
        _ => {}
    }
    message
}

impl<'a> CarPlay<'a> {
    /// `interface` is the control interface of the iPhone's network for CarPlay. `tell` is called
    /// with each progress after [`Progress::Connecting`].
    pub fn new(interface: u8, tell: &'a (dyn Fn(Progress) + Sync)) -> Self {
        let conversation = Conversation {
            relay: Relay::default(),
            attempt: Attempt::new(Instant::now()),
            told: Progress::Connecting,
        };
        Self { conversation: Mutex::new(conversation), moved: Condvar::new(), interface, tell }
    }

    /// Takes what a side has sent over iAP2, or `None` if it has paused, which each side's has to be
    /// told now and then: that is also when the attempt's time is looked at. An error ends the
    /// bridge.
    pub fn take(&self, from: Side, bytes: Option<&[u8]>) -> Result<(), Error> {
        let (mut conversation, now) = (lock(&self.conversation), Instant::now());
        conversation.take(from, bytes, self.interface, now)?;
        let is_full = |side: &Side| conversation.relay.waiting(*side) > MOST_WAITING;
        if let Some(side) = Side::BOTH.into_iter().find(is_full) {
            return Err(Error::Unacknowledged(side));
        }
        self.moved.notify_all();
        self.tell_progress(conversation, now);
        Ok(())
    }

    /// The next iAP2 bytes for a side, `None` if there are none for a while.
    pub fn next(&self, to: Side, timeout: Duration) -> Option<Vec<u8>> {
        let has_none = |conversation: &mut Conversation| !conversation.relay.has_output(to);
        let waited = self.moved.wait_timeout_while(lock(&self.conversation), timeout, has_none);
        let bytes = waited.unwrap_or_else(PoisonError::into_inner).0.relay.output(to);
        (!bytes.is_empty()).then_some(bytes)
    }

    /// Looks at a frame a side has sent on CarPlay's network. Nobody is woken for it: it brings no
    /// iAP2 bytes, and there are many.
    pub fn watch(&self, from: Side, frame: &[u8]) {
        let (mut conversation, now) = (lock(&self.conversation), Instant::now());
        match from {
            Side::Unit => conversation.attempt.unit_sent(frame),
            Side::Phone => conversation.attempt.phone_sent(frame, now),
        }
        self.tell_progress(conversation, now);
    }

    /// Notes that the iPhone has taken a frame from CarPlay's network.
    pub fn network_is_open(&self) {
        lock(&self.conversation).attempt.network_opened();
    }

    /// Waits until the unit has logged on to the iPhone. Returns whether it has: `stop` ends the wait
    /// too.
    pub fn wait_for_login(&self, stop: &Stop) -> bool {
        let mut conversation = lock(&self.conversation);
        while !conversation.attempt.is_logged_on() {
            if stop.is_stopped() {
                return false;
            }
            let waited = self.moved.wait_timeout(conversation, POLL);
            conversation = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }

    /// Tells the bridge's owner how far the attempt is by now, if that is news.
    fn tell_progress(&self, mut conversation: MutexGuard<'_, Conversation>, now: Instant) {
        let progress = conversation.attempt.progress(now);
        if std::mem::replace(&mut conversation.told, progress) != progress {
            (self.tell)(progress);
        }
    }
}

impl Conversation {
    fn take(
        &mut self,
        from: Side,
        bytes: Option<&[u8]>,
        interface: u8,
        now: Instant,
    ) -> Result<(), Error> {
        let Self { relay, attempt, .. } = self;
        let edit = &mut |from, message| edit(attempt, interface, from, message);
        match bytes {
            Some(bytes) => relay.take(from, bytes, now, edit),
            None if from == Side::Unit => relay.pause(from, now, edit),
            // Its bytes come over TLS, where nothing is missing: the rest is only late.
            None => {}
        }
        let link = match (relay.is_linked(), relay.is_settled(Side::Unit)) {
            (false, _) => LinkState::Down,
            (true, false) => LinkState::Busy,
            (true, true) => LinkState::Settled,
        };
        attempt.advance(link, now)?;
        relay.check(now).map_err(Error::Unacknowledged)
    }
}
