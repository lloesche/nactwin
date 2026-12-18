//! The VUC as the head unit's watchdog: it watches the SoC's lifesign and resets the SoC when
//! the lifesign stops.
//!
//! On the unit, the kernel's watchdog proxy toggles a lifesign line to the VUC every second for
//! as long as user space keeps `/dev/watchdog` alive (systemd, every few seconds), and as long
//! as nobody has disabled it, which is how the firmware's lifecycle manager and its recovery
//! have the unit reset. Two state lines tell the VUC how far the SoC got: the kernel runs, then
//! user space has opened the watchdog ([`SocState`]). The lines are GPIOs (see
//! `docs/conti-devices.md`).
//!
//! [`Lifesign`] is the VUC's side, pure logic: edges and time in, a reset out. It watches from
//! the first edge it sees, and only while supervising: the VUC leaves a unit that it has asked
//! to shut down alone (its watchdog is closed by then). The emulated VUC runs on the SoC it
//! watches, so it may itself be held up and miss edges: when its clock runs out, it asks the
//! kernel how long ago the lifesign last rose ([`parse_timestamp`]) and resets only if that was
//! long enough ago ([`Lifesign::check`]).
//!
//! The real VUC's application (part of the firmware update) samples the lifesign line every
//! 400 ms and resets the SoC when 25 samples in a row read the same level: when the line has
//! stayed still for 10 s, [`LIFESIGN_TIMEOUT`].

use std::fmt;
use std::time::{Duration, Instant};

/// How long the lifesign may stay still before the VUC resets the SoC.
pub const LIFESIGN_TIMEOUT: Duration = Duration::from_secs(10);

/// What the SoC's state lines say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocState {
    /// The kernel runs; user space hasn't opened the watchdog yet (both lines low).
    KernelStarted,
    /// User space keeps the watchdog alive (State1 high).
    BaseRunning,
}

impl SocState {
    /// The state the lines State1 and State2 show, as the unit's device tree assigns them.
    pub fn from_lines(state1: bool, state2: bool) -> Option<Self> {
        match (state1, state2) {
            (false, false) => Some(SocState::KernelStarted),
            (true, false) => Some(SocState::BaseRunning),
            _ => None,
        }
    }
}

impl fmt::Display for SocState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SocState::KernelStarted => "kernel started",
            SocState::BaseRunning => "base running",
        })
    }
}

/// The VUC's watch over the lifesign.
#[derive(Debug, Default)]
pub struct Lifesign {
    level: Option<bool>,
    /// The last edge, or when supervision resumed, whichever is later: the clock's start.
    since: Option<Instant>,
    supervising: bool,
}

impl Lifesign {
    /// A watch that supervises from the first edge.
    pub fn new() -> Self {
        Self { supervising: true, ..Self::default() }
    }

    /// The line's level now. Returns whether it changed (an edge).
    pub fn level(&mut self, level: bool, now: Instant) -> bool {
        let edge = self.level.is_some_and(|old| old != level);
        self.level = Some(level);
        if edge {
            self.since = Some(now);
        }
        edge
    }

    /// Supervises, or stops supervising (the clock starts anew when supervision resumes).
    pub fn supervise(&mut self, on: bool, now: Instant) {
        if on && !self.supervising && self.since.is_some() {
            self.since = Some(now);
        }
        self.supervising = on;
    }

    /// When the lifesign runs out, if it is being watched.
    pub fn deadline(&self) -> Option<Instant> {
        match (self.supervising, self.since) {
            (true, Some(since)) => Some(since + LIFESIGN_TIMEOUT),
            _ => None,
        }
    }

    /// Time has passed: true, once per stop, when the lifesign has stopped (and the SoC is to be
    /// reset, unless the reset is switched off). The next edge starts the watch anew. Once the
    /// clock has run out it
    /// asks `last_rise` how long ago the kernel last raised the lifesign, by its own record (if
    /// it can tell): a lifesign that rose within the timeout keeps the SoC running, edges seen
    /// or not.
    pub fn check(&mut self, now: Instant, last_rise: impl FnOnce() -> Option<Duration>) -> bool {
        if !self.deadline().is_some_and(|deadline| now >= deadline) {
            return false;
        }
        if let Some(age) = last_rise().filter(|&age| age < LIFESIGN_TIMEOUT) {
            self.since = Some(now.checked_sub(age).unwrap_or(now));
            return false;
        }
        self.since = None;
        true
    }
}

/// The kernel's record of the lifesign's last rising edge, `<sec>sec+<nsec>nsec` on the
/// monotonic clock, as a time since boot.
pub fn parse_timestamp(text: &str) -> Option<Duration> {
    let (sec, nsec) = text.trim().strip_suffix("nsec")?.split_once("sec+")?;
    let nsec: u32 = nsec.parse().ok()?;
    (nsec < 1_000_000_000).then_some(())?;
    Some(Duration::new(sec.parse().ok()?, nsec))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toggled(start: Instant, edges: u32) -> Lifesign {
        let mut lifesign = Lifesign::new();
        for second in 0..=edges {
            lifesign.level(second % 2 == 1, start + Duration::from_secs(second.into()));
        }
        lifesign
    }

    #[test]
    fn nothing_is_watched_before_the_first_edge() {
        let start = Instant::now();
        let mut lifesign = Lifesign::new();
        assert!(!lifesign.level(false, start), "a level is no edge");
        assert_eq!(lifesign.deadline(), None);
        assert!(!lifesign.check(start + LIFESIGN_TIMEOUT * 10, || None));
    }

    #[test]
    fn a_toggling_lifesign_keeps_the_soc_running() {
        let start = Instant::now();
        let mut lifesign = toggled(start, 10);
        let last = start + Duration::from_secs(10);
        assert_eq!(lifesign.deadline(), Some(last + LIFESIGN_TIMEOUT));
        assert!(!lifesign.check(last + LIFESIGN_TIMEOUT - Duration::from_millis(1), || None));
    }

    #[test]
    fn a_still_lifesign_is_reported_once_per_stop() {
        let start = Instant::now();
        let mut lifesign = toggled(start, 3);
        let late = start + Duration::from_secs(3) + LIFESIGN_TIMEOUT;
        assert!(lifesign.check(late, || Some(LIFESIGN_TIMEOUT)));
        assert!(!lifesign.check(late + LIFESIGN_TIMEOUT, || None), "once per stop");
        assert_eq!(lifesign.deadline(), None);

        let again = late + LIFESIGN_TIMEOUT * 2;
        lifesign.level(false, again);
        assert_eq!(lifesign.deadline(), Some(again + LIFESIGN_TIMEOUT), "an edge watches anew");
    }

    #[test]
    fn a_lifesign_the_kernel_raised_unseen_keeps_the_soc_running() {
        let start = Instant::now();
        let mut lifesign = toggled(start, 3);
        let late = start + Duration::from_secs(3) + LIFESIGN_TIMEOUT;
        let rose = Duration::from_millis(400);
        assert!(!lifesign.check(late, || Some(rose)));
        assert_eq!(lifesign.deadline(), Some(late - rose + LIFESIGN_TIMEOUT), "from the rise");
    }

    #[test]
    fn a_unit_shutting_down_is_left_alone() {
        let start = Instant::now();
        let mut lifesign = toggled(start, 2);
        lifesign.supervise(false, start + Duration::from_secs(2));
        assert_eq!(lifesign.deadline(), None);
        assert!(!lifesign.check(start + LIFESIGN_TIMEOUT * 10, || None));

        let resumed = start + LIFESIGN_TIMEOUT * 10;
        lifesign.supervise(true, resumed);
        assert_eq!(lifesign.deadline(), Some(resumed + LIFESIGN_TIMEOUT), "a fresh start");
    }

    #[test]
    fn timestamps_are_read_as_the_kernel_writes_them() {
        assert_eq!(parse_timestamp("481sec+360476912nsec\n"), Some(Duration::new(481, 360476912)));
        assert_eq!(parse_timestamp("0sec+0nsec"), Some(Duration::ZERO));
        for bad in ["", "481sec", "481sec+1000000000nsec", "xsec+1nsec", "481+1"] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
    }

    #[test]
    fn states_are_read_from_the_lines() {
        assert_eq!(SocState::from_lines(false, false), Some(SocState::KernelStarted));
        assert_eq!(SocState::from_lines(true, false), Some(SocState::BaseRunning));
        assert_eq!(SocState::from_lines(false, true), None);
    }
}
