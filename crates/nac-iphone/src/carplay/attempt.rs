//! How far an attempt to get to CarPlay is, from the moment both ends are in use.
//!
//! An attempt goes through the [`Step`]s one after the other. Each has a deadline that starts when it
//! is reached, and [`Attempt::advance`] is the one place that looks at it: whatever a step waits for
//! in vain, whoever is to blame, the attempt ends there with the reason, and its owner starts another
//! from the beginning.
//!
//! The same goes for CarPlay that has run and ends. An iPhone was seen to connect again by itself
//! after the unit's CarPlay program had restarted, but in that session it answered none of the unit's
//! requests for the screen and sent no picture.
//!
//! While a step waits for the iPhone, that may be asking its user whether to allow CarPlay. It doesn't
//! say so, and another attempt would take the question away. So these steps have more time, and the
//! user is told to look at the iPhone.

use std::time::{Duration, Instant};

use super::Side;
use super::frames::{Segment, announced_port};
use crate::{Error, Progress};

/// How long each step may take. A real login takes a few seconds, and so does the unit's announcement.
const STEP_LIMIT: Duration = Duration::from_secs(20);
/// The same while the iPhone may be asking its user something, and when that is likely.
const PHONE_LIMIT: Duration = Duration::from_secs(40);
const USER_IS_ASKED: Duration = Duration::from_secs(8);
const LOOK_AT_IT: &str = "Look at the iPhone: if it asks, allow CarPlay.";

/// What an attempt waits for, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    /// The unit and the iPhone negotiate their iAP2 link.
    Link,
    /// The iPhone accepts what the unit says it is, and its authentication, and the unit knows.
    Login,
    /// The unit announces its CarPlay service.
    Announcement,
    /// The iPhone finds the service and uses it.
    Connection,
    /// Nothing: it has what it wants.
    Running,
}

/// The iAP2 link, as far as it matters here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    Down,
    /// The unit hasn't acknowledged all it was sent.
    Busy,
    Settled,
}

pub struct Attempt {
    step: Step,
    /// When it was reached.
    since: Instant,
    /// The unit has said what it is.
    pub is_introduced: bool,
    /// The iPhone has accepted that, and the unit's authentication.
    pub is_identified: bool,
    pub is_authenticated: bool,
    /// Why the attempt is over: the iPhone's refusal, or the end of CarPlay.
    end: Option<Error>,
    /// The port of the unit's CarPlay service, once that is announced.
    service: Option<u16>,
    /// Whether the iPhone's network takes frames.
    is_open: bool,
    /// Whether the iPhone has tried to connect to the service.
    has_tried: bool,
    /// The iPhone's port of the connection that last had data from it.
    connection: Option<u16>,
}

impl Attempt {
    pub fn new(now: Instant) -> Self {
        Self {
            step: Step::Link,
            since: now,
            is_introduced: false,
            is_identified: false,
            is_authenticated: false,
            end: None,
            service: None,
            is_open: false,
            has_tried: false,
            connection: None,
        }
    }

    /// Whether the unit has logged on to the iPhone, and knows it.
    pub fn is_logged_on(&self) -> bool {
        self.step > Step::Login
    }

    /// Whether the iPhone is the one to go on, and so may be asking its user.
    fn waits_for_phone(&self) -> bool {
        match self.step {
            Step::Login => self.is_introduced,
            Step::Connection => !self.has_tried,
            Step::Link | Step::Announcement | Step::Running => false,
        }
    }

    pub fn progress(&self, now: Instant) -> Progress {
        if self.step == Step::Running {
            Progress::Connected
        } else if self.waits_for_phone() && now >= self.since + USER_IS_ASKED {
            Progress::WaitsForUser(LOOK_AT_IT)
        } else {
            Progress::Connecting
        }
    }

    /// Ends the attempt with the iPhone's refusal.
    pub fn refuse(&mut self, refusal: Error) {
        self.end.get_or_insert(refusal);
    }

    /// Notes that the iPhone's network takes frames.
    pub fn network_opened(&mut self) {
        if !std::mem::replace(&mut self.is_open, true) {
            log::info!("iPhone: CarPlay's network is open, it takes frames");
        }
    }

    /// Takes one of the unit's frames.
    pub fn unit_sent(&mut self, frame: &[u8]) {
        if let Some(port) = announced_port(frame) {
            if self.service.replace(port).is_none() {
                log::info!("iPhone: the head unit has announced its CarPlay service");
            }
        } else if let Some(segment) = Segment::read(frame)
            && self.service == Some(segment.source_port)
            && segment.ends
        {
            self.connection_ended(segment.target_port, Side::Unit);
        }
    }

    /// Takes one of the iPhone's frames.
    pub fn phone_sent(&mut self, frame: &[u8], now: Instant) {
        let Some(segment) = Segment::read(frame) else { return };
        if self.service != Some(segment.target_port) {
            return;
        }
        if segment.opens && !std::mem::replace(&mut self.has_tried, true) {
            log::info!("iPhone: it connects to the head unit's CarPlay service");
        }
        // Only now the connection stands: the unit's answer may not reach the iPhone.
        if segment.has_data {
            self.connection = Some(segment.source_port);
            if self.step != Step::Running {
                log::info!("iPhone: it uses the head unit's CarPlay service");
                (self.step, self.since) = (Step::Running, now);
            }
        }
        if segment.ends {
            self.connection_ended(segment.source_port, Side::Phone);
        }
    }

    /// Notes that a side has ended the connection from the iPhone's `port`: that is CarPlay's end, if
    /// it was in use.
    fn connection_ended(&mut self, port: u16, by: Side) {
        if self.connection == Some(port) {
            self.end.get_or_insert(Error::CarPlayEnded(by));
        }
    }

    /// Goes on as far as it can. An error is why the attempt is over.
    pub fn advance(&mut self, link: LinkState, now: Instant) -> Result<(), Error> {
        if let Some(end) = self.end.take() {
            return Err(end);
        }
        if link == LinkState::Down {
            if self.is_logged_on() {
                return Err(Error::LinkLost);
            }
            // What was said on another link doesn't count.
            (self.is_identified, self.is_authenticated) = (false, false);
        }
        let reached = self.reached(link);
        if reached > self.step {
            if !self.is_logged_on() && reached > Step::Login {
                log::info!("iPhone: the head unit has logged on");
            }
            (self.step, self.since) = (reached, now);
        }
        match self.limit() {
            Some(limit) if now >= self.since + limit => Err(self.failure()),
            _ => Ok(()),
        }
    }

    /// The step the attempt could be in, by what has happened.
    fn reached(&self, link: LinkState) -> Step {
        let has_login = self.is_identified && self.is_authenticated && link == LinkState::Settled;
        if link == LinkState::Down {
            Step::Link
        } else if !self.is_logged_on() && !has_login {
            Step::Login
        } else if self.service.is_none() {
            Step::Announcement
        } else {
            Step::Connection
        }
    }

    fn limit(&self) -> Option<Duration> {
        match self.step {
            Step::Link | Step::Announcement => Some(STEP_LIMIT),
            Step::Login if !self.is_introduced => Some(STEP_LIMIT),
            Step::Login | Step::Connection => Some(PHONE_LIMIT),
            Step::Running => None,
        }
    }

    /// Why the present step hasn't come to its end.
    fn failure(&self) -> Error {
        Error::NoCarPlay(match self.step {
            Step::Link => "the head unit and the iPhone didn't agree on an iAP2 link",
            Step::Login => "the head unit didn't get through its login to the iPhone",
            Step::Announcement => "the head unit hasn't announced its CarPlay service",
            Step::Connection if self.has_tried => {
                "the iPhone tried to connect to the head unit, but no connection stands"
            }
            Step::Connection if !self.is_open => "the iPhone's CarPlay network stays closed",
            Step::Connection => "the iPhone doesn't connect to the head unit",
            Step::Running => unreachable!("it has no limit"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::network::{self, UNIT_ADDRESS};

    const SYN: u8 = 0x02;
    const RST: u8 = 0x04;
    const ACK: u8 = 0x10;

    /// An attempt whose time the test sets, in seconds.
    struct Timed {
        attempt: Attempt,
        link: LinkState,
        zero: Instant,
    }

    impl Timed {
        fn new() -> Self {
            let zero = Instant::now();
            Self { attempt: Attempt::new(zero), link: LinkState::Down, zero }
        }

        /// One whose unit logs on at once.
        fn logged_on() -> Self {
            let mut timed = Self::new();
            timed.link = LinkState::Settled;
            timed.attempt.is_identified = true;
            timed.attempt.is_authenticated = true;
            timed.advance(0).unwrap();
            assert!(timed.attempt.is_logged_on());
            timed
        }

        /// One whose unit has announced its service.
        fn announced() -> Self {
            let mut timed = Self::logged_on();
            timed.attempt.unit_sent(&network::announcement(120));
            timed.advance(0).unwrap();
            timed
        }

        /// One whose iPhone uses CarPlay.
        fn running() -> Self {
            let mut timed = Self::announced();
            timed.send(0, 7, SYN, b"");
            timed.send(0, 7, ACK, b"GET");
            assert_eq!(timed.progress(0), Progress::Connected);
            timed
        }

        fn at(&self, seconds: u64) -> Instant {
            self.zero + Duration::from_secs(seconds)
        }

        /// The iPhone sends the unit's service something from this port.
        fn send(&mut self, seconds: u64, port: u16, flags: u8, data: &[u8]) {
            let (from, to) = ((UNIT_ADDRESS, port), (UNIT_ADDRESS, network::PORT));
            self.attempt.phone_sent(&network::tcp(from, to, flags, data), self.at(seconds));
        }

        fn progress(&self, seconds: u64) -> Progress {
            self.attempt.progress(self.at(seconds))
        }

        /// That its user is told to look at the iPhone from this second on.
        fn assert_asks_from(&self, second: u64) {
            assert_eq!(self.progress(second - 1), Progress::Connecting);
            assert_eq!(self.progress(second), Progress::WaitsForUser(LOOK_AT_IT));
        }

        fn advance(&mut self, seconds: u64) -> Result<(), Error> {
            self.attempt.advance(self.link, self.at(seconds))
        }

        /// That it ends at the second `at`, for a reason with these words.
        fn assert_ends(&mut self, start: u64, at: u64, reason: &str) {
            let mut ends =
                (start..=200).filter_map(|second| Some((second, self.advance(second).err()?)));
            let (second, end) = ends.next().expect("it ends");
            assert!(second == at && end.to_string().contains(reason), "{second}: {end}");
        }
    }

    #[test]
    fn each_step_has_a_time_of_its_own_and_a_reason() {
        Timed::new().assert_ends(0, 20, "iAP2 link");
        let mut timed = Timed::new();
        assert!(timed.advance(15).is_ok());
        timed.link = LinkState::Settled;
        timed.assert_ends(16, 36, "its login");
        Timed::logged_on().assert_ends(1, 20, "hasn't announced");
        Timed::announced().assert_ends(1, 40, "stays closed");
        let mut timed = Timed::announced();
        timed.attempt.network_opened();
        timed.assert_ends(1, 40, "doesn't connect");
    }

    #[test]
    fn an_iphone_that_takes_its_time_may_be_asking_its_user() {
        let mut login = Timed::new();
        login.link = LinkState::Settled;
        login.advance(0).unwrap();
        assert_eq!(login.progress(19), Progress::Connecting, "the unit's turn");
        login.attempt.is_introduced = true;
        login.assert_asks_from(8);
        login.assert_ends(20, 40, "its login");

        assert_eq!(Timed::logged_on().progress(19), Progress::Connecting, "the unit's turn");

        let mut connection = Timed::announced();
        connection.assert_asks_from(8);
        // It wouldn't connect with a question open.
        connection.send(10, 7, SYN, b"");
        assert_eq!(connection.progress(10), Progress::Connecting);
    }

    #[test]
    fn a_login_needs_both_words_on_one_link_and_the_units_acknowledgement() {
        let mut timed = Timed::new();
        timed.link = LinkState::Busy;
        timed.attempt.is_identified = true;
        timed.advance(0).unwrap();
        // They begin anew.
        timed.link = LinkState::Down;
        timed.advance(0).unwrap();
        timed.link = LinkState::Busy;
        timed.attempt.is_authenticated = true;
        timed.advance(0).unwrap();
        timed.attempt.is_identified = true;
        timed.advance(0).unwrap();
        assert!(!timed.attempt.is_logged_on());
        timed.link = LinkState::Settled;
        timed.advance(0).unwrap();
        assert!(timed.attempt.is_logged_on());
        timed.link = LinkState::Busy;
        assert!(timed.advance(1).is_ok(), "with something else under way");
        timed.link = LinkState::Down;
        assert!(matches!(timed.advance(1), Err(Error::LinkLost)));
    }

    #[test]
    fn a_refusal_ends_it_at_once() {
        let mut timed = Timed::logged_on();
        timed.attempt.refuse(Error::NotAuthenticated);
        assert!(matches!(timed.advance(0), Err(Error::NotAuthenticated)));
    }

    #[test]
    fn only_data_makes_a_connection() {
        let mut timed = Timed::announced();
        timed.send(1, 7, SYN, b"");
        timed.send(1, 7, ACK, b"");
        // One that was never in use is no end of CarPlay.
        timed.send(1, 7, RST, b"");
        assert_eq!(timed.progress(1), Progress::Connecting);
        timed.assert_ends(1, 40, "no connection stands");
        timed.send(39, 7, ACK, b"GET");
        assert_eq!(timed.progress(39), Progress::Connected);
        assert!(timed.advance(200).is_ok());
    }

    #[test]
    fn carplay_that_ends_ends_the_attempt() {
        let mut timed = Timed::running();
        timed.send(60, 8, RST, b"");
        assert!(timed.advance(60).is_ok(), "another connection");
        timed.send(60, 7, RST, b"");
        assert!(matches!(timed.advance(60), Err(Error::CarPlayEnded(Side::Phone))));

        let mut timed = Timed::running();
        let (from, to) = ((UNIT_ADDRESS, network::PORT), (UNIT_ADDRESS, 7));
        timed.attempt.unit_sent(&network::tcp(from, to, RST, b""));
        assert!(matches!(timed.advance(60), Err(Error::CarPlayEnded(Side::Unit))));
    }
}
