//! When the receiver acts: its time pulse at the start of every UTC second, and that second's
//! epoch (the navigation messages) shortly after, as a SiRF receiver reports a second's
//! solution once it has computed it.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long after its time pulse the receiver reports the epoch.
pub const EPOCH_LATENCY: Duration = Duration::from_millis(120);

/// Something the receiver does now, for the UTC second it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    TimePulse(SystemTime),
    Epoch(SystemTime),
}

/// The receiver's timetable, on a steady clock ([`Instant`]) aligned to UTC seconds.
#[derive(Clone, Copy, Debug)]
pub struct Schedule {
    /// The next time pulse: when, and the second it starts.
    pulse: (Instant, SystemTime),
    /// The epoch still to report: when, and its second.
    epoch: Option<(Instant, SystemTime)>,
}

impl Schedule {
    /// The timetable from `now`, which is `utc`: the first time pulse at the next UTC second.
    pub fn new(now: Instant, utc: SystemTime) -> Self {
        Self { pulse: next_second(now, utc), epoch: None }
    }

    /// When the next thing is due.
    pub fn deadline(&self) -> Instant {
        self.epoch.map_or(self.pulse.0, |(at, _)| at.min(self.pulse.0))
    }

    /// The next thing due at `now` (which is `utc`), oldest first; `None` once nothing is. A
    /// time pulse missed by more than a second (the machine stalled) isn't made up for: the
    /// next is at the next UTC second.
    pub fn due(&mut self, now: Instant, utc: SystemTime) -> Option<Due> {
        if let Some((at, second)) = self.epoch
            && at <= now
            && at <= self.pulse.0
        {
            self.epoch = None;
            return Some(Due::Epoch(second));
        }
        if self.pulse.0 <= now {
            let (at, second) = self.pulse;
            self.epoch = Some((at + EPOCH_LATENCY, second));
            self.pulse = next_second(now, utc);
            return Some(Due::TimePulse(second));
        }
        None
    }
}

/// The start of the UTC second after `utc`, which is `now`: when, and which.
fn next_second(now: Instant, utc: SystemTime) -> (Instant, SystemTime) {
    let into = utc
        .duration_since(UNIX_EPOCH)
        .map_or(Duration::ZERO, |since| Duration::from_nanos(u64::from(since.subsec_nanos())));
    let wait = Duration::from_secs(1) - into;
    (now + wait, utc + wait)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_pulse_starts_each_utc_second_and_its_epoch_follows() {
        let start = Instant::now();
        let utc = UNIX_EPOCH + Duration::from_secs(1000) + ms(250);
        let at = |offset: u64| (start + ms(offset), utc + ms(offset));
        let mut schedule = Schedule::new(start, utc);
        assert_eq!(schedule.deadline(), start + ms(750));
        let (now, now_utc) = at(700);
        assert_eq!(schedule.due(now, now_utc), None);

        let second = UNIX_EPOCH + Duration::from_secs(1001);
        let (now, now_utc) = at(750);
        assert_eq!(schedule.due(now, now_utc), Some(Due::TimePulse(second)));
        assert_eq!(schedule.due(now, now_utc), None);
        assert_eq!(schedule.deadline(), start + ms(750) + EPOCH_LATENCY);
        let (now, now_utc) = at(870);
        assert_eq!(schedule.due(now, now_utc), Some(Due::Epoch(second)));
        assert_eq!(schedule.deadline(), start + ms(1750));
    }

    #[test]
    fn after_a_stall_the_late_epoch_comes_first_and_missed_pulses_are_skipped() {
        let start = Instant::now();
        let utc = UNIX_EPOCH + Duration::from_secs(1000) + ms(900);
        let mut schedule = Schedule::new(start, utc);
        assert_eq!(
            schedule.due(start + ms(100), utc + ms(100)),
            Some(Due::TimePulse(UNIX_EPOCH + Duration::from_secs(1001)))
        );
        // Stalled for 3.5 s: the pending epoch, one pulse and its epoch, then the next second.
        let (now, now_utc) = (start + ms(3600), utc + ms(3600));
        let second = |s| UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(schedule.due(now, now_utc), Some(Due::Epoch(second(1001))));
        assert_eq!(schedule.due(now, now_utc), Some(Due::TimePulse(second(1002))));
        assert_eq!(schedule.due(now, now_utc), Some(Due::Epoch(second(1002))));
        assert_eq!(schedule.due(now, now_utc), None);
        assert_eq!(schedule.deadline(), start + ms(4100));
        assert_eq!(
            schedule.due(start + ms(4100), utc + ms(4100)),
            Some(Due::TimePulse(second(1005)))
        );
    }
}
