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

/// Minimum UTC step from a host time sync that re-aligns the next pulse immediately (discarding
/// any pending epoch from the old clock). Smaller transport jitter on periodic refreshes is
/// ignored so the 1 Hz pulse cadence stays steady.
const RESYNC_THRESHOLD: Duration = Duration::from_millis(250);

/// The receiver's timetable, on a steady clock ([`Instant`]) aligned to UTC seconds.
///
/// The queued pulse pair `(Instant, SystemTime)` anchors UTC to the steady clock: it starts from
/// the guest's wall clock at [`Schedule::new`], advances in exact integer seconds independent of
/// subsequent guest `stime()` calls, and re-anchors whenever the host's UTC on the position link
/// differs by at least [`RESYNC_THRESHOLD`] ([`Schedule::sync_utc`]).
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

    /// Re-anchors the timetable to `now` = `utc` when `utc` differs from the schedule's current
    /// UTC by at least [`RESYNC_THRESHOLD`]. Routine sub-threshold jitter on periodic host
    /// refreshes is ignored so the 1 Hz cadence and any in-flight epoch stay untouched.
    pub fn sync_utc(&mut self, now: Instant, utc: SystemTime) {
        let needs_resync = match self.utc_at(now) {
            Some(previous) => {
                utc.duration_since(previous).unwrap_or_else(|err| err.duration())
                    >= RESYNC_THRESHOLD
            }
            None => true,
        };
        if needs_resync {
            self.pulse = next_second(now, utc);
            self.epoch = None;
        }
    }

    /// When the next thing is due.
    pub fn deadline(&self) -> Instant {
        self.epoch.map_or(self.pulse.0, |(at, _)| at.min(self.pulse.0))
    }

    /// The next thing due at `now`, oldest first; `None` once nothing is. A time pulse missed by
    /// more than a second (the machine stalled) isn't made up for: the next is at the next UTC
    /// second.
    pub fn due(&mut self, now: Instant) -> Option<Due> {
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
            let step = Duration::from_secs(now.saturating_duration_since(at).as_secs() + 1);
            self.pulse = (at + step, second.checked_add(step).unwrap_or(second));
            return Some(Due::TimePulse(second));
        }
        None
    }

    fn utc_at(&self, now: Instant) -> Option<SystemTime> {
        let (at, second) = self.pulse;
        if now >= at { second.checked_add(now - at) } else { second.checked_sub(at - now) }
    }
}

/// The start of the UTC second after `utc`, which is `now`: when, and which.
fn next_second(now: Instant, utc: SystemTime) -> (Instant, SystemTime) {
    let wait = match utc.duration_since(UNIX_EPOCH) {
        Ok(since) => Duration::from_secs(1) - Duration::from_nanos(u64::from(since.subsec_nanos())),
        Err(before) => match before.duration().subsec_nanos() {
            0 => Duration::from_secs(1),
            rem => Duration::from_nanos(u64::from(rem)),
        },
    };
    (now + wait, utc.checked_add(wait).unwrap_or(utc))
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
        let mut schedule = Schedule::new(start, utc);
        assert_eq!(schedule.deadline(), start + ms(750));
        assert_eq!(schedule.due(start + ms(700)), None);

        let second = UNIX_EPOCH + Duration::from_secs(1001);
        assert_eq!(schedule.due(start + ms(750)), Some(Due::TimePulse(second)));
        assert_eq!(schedule.due(start + ms(750)), None);
        assert_eq!(schedule.deadline(), start + ms(750) + EPOCH_LATENCY);
        assert_eq!(schedule.due(start + ms(870)), Some(Due::Epoch(second)));
        assert_eq!(schedule.deadline(), start + ms(1750));
    }

    #[test]
    fn after_a_stall_the_late_epoch_comes_first_and_missed_pulses_are_skipped() {
        let start = Instant::now();
        let utc = UNIX_EPOCH + Duration::from_secs(1000) + ms(900);
        let mut schedule = Schedule::new(start, utc);
        assert_eq!(
            schedule.due(start + ms(100)),
            Some(Due::TimePulse(UNIX_EPOCH + Duration::from_secs(1001)))
        );
        // Stalled for 3.5 s: the pending epoch, one pulse and its epoch, then the next second.
        let now = start + ms(3600);
        let second = |s| UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(schedule.due(now), Some(Due::Epoch(second(1001))));
        assert_eq!(schedule.due(now), Some(Due::TimePulse(second(1002))));
        assert_eq!(schedule.due(now), Some(Due::Epoch(second(1002))));
        assert_eq!(schedule.due(now), None);
        assert_eq!(schedule.deadline(), start + ms(4100));
        assert_eq!(schedule.due(start + ms(4100)), Some(Due::TimePulse(second(1005))));
    }

    #[test]
    fn host_utc_sync_realigns_after_steps_and_ignores_transport_jitter() {
        let start = Instant::now();
        // Guest wall clock starts shifted +1 h ahead of true UTC (e.g. local CET via stime()).
        let shifted_guest = UNIX_EPOCH + Duration::from_secs(4_600) + ms(250);
        let true_utc = UNIX_EPOCH + Duration::from_secs(1_000) + ms(250);
        let mut schedule = Schedule::new(start, shifted_guest);

        // Host sends true UTC (-3600 s step): schedule immediately realigns to true UTC.
        let t_sync = start + ms(400);
        schedule.sync_utc(t_sync, true_utc + ms(400));

        let sec = |s| UNIX_EPOCH + Duration::from_secs(s);
        let t_pulse = start + ms(750);
        assert_eq!(schedule.due(t_pulse), Some(Due::TimePulse(sec(1_001))));

        // Sub-threshold backward (-50 ms) and forward (+5 ms) jitter between pulse and epoch
        // neither drops the pending epoch nor duplicates the pulse for second 1001.
        schedule.sync_utc(t_pulse + ms(30), sec(1_001) - ms(20));
        schedule.sync_utc(t_pulse + ms(60), sec(1_001) + ms(65));
        assert_eq!(schedule.due(t_pulse + EPOCH_LATENCY), Some(Due::Epoch(sec(1_001))));
        assert_eq!(schedule.due(t_pulse + ms(999)), None);
        assert_eq!(schedule.due(t_pulse + ms(1_000)), Some(Due::TimePulse(sec(1_002))));
        assert_eq!(schedule.due(t_pulse + ms(1_000) + EPOCH_LATENCY), Some(Due::Epoch(sec(1_002))));

        // Sub-second steps >= RESYNC_THRESHOLD (-500 ms, then +950 ms) re-align cleanly without
        // dropping epochs on the new cadence.
        let t_step_back = t_pulse + ms(1_200);
        schedule.sync_utc(t_step_back, sec(1_001) + ms(700));
        assert_eq!(schedule.deadline(), t_step_back + ms(300));
        assert_eq!(schedule.due(t_step_back + ms(300)), Some(Due::TimePulse(sec(1_002))));

        let t_step_fwd = t_step_back + ms(350);
        schedule.sync_utc(t_step_fwd, sec(1_003));
        assert_eq!(schedule.deadline(), t_step_fwd + ms(1_000));
        assert_eq!(schedule.due(t_step_fwd + ms(1_000)), Some(Due::TimePulse(sec(1_004))));
        assert_eq!(
            schedule.due(t_step_fwd + ms(1_000) + EPOCH_LATENCY),
            Some(Due::Epoch(sec(1_004)))
        );

        // Large forward step (+3600 s) also realigns immediately.
        let t_big_fwd = t_step_fwd + ms(1_200);
        schedule.sync_utc(t_big_fwd, sec(4_604) + ms(200));
        assert_eq!(schedule.due(t_big_fwd + ms(800)), Some(Due::TimePulse(sec(4_605))));
    }

    #[test]
    fn pre_epoch_times_align_to_exact_utc_seconds() {
        let start = Instant::now();
        let before_epoch = UNIX_EPOCH - ms(250);
        let mut schedule = Schedule::new(start, before_epoch);
        assert_eq!(schedule.deadline(), start + ms(250));
        assert_eq!(schedule.due(start + ms(250)), Some(Due::TimePulse(UNIX_EPOCH)));
    }
}
