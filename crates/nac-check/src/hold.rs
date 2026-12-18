//! Pure HMI-up and continuous-hold state machine for a single production start.
//!
//! No I/O happens here: the runner feeds touchscreen pixel measurements and guest probes into
//! [`HmiHoldTracker`] and acts on the returned [`HoldUpdate`].

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::parse::{ParsedProbe, REQUIRED_HMI_UNITS};

/// Consecutive failed guest shell probes before an in-progress HMI hold is invalidated.
pub const MAX_CONSECUTIVE_PROBE_FAILURES: u32 = 2;
/// How often the touchscreen frame is re-checked while holding the HMI up.
pub const SCREEN_RECHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Minimum percentage (`0.0..=100.0`) of non-black touchscreen pixels required to treat the HMI
/// as rendered rather than dark or showing only an early boot splash / status bar.
///
/// Observed on the emulated unit: the early touchscreen boot splash / status bar lights under ~5%
/// of the 800×480 framebuffer (and the welcome logo alone ~11%), whereas the rendered HMI screens
/// paint over 80%. Requiring 25% rejects both dark screens and boot splashes while leaving wide
/// headroom for dark-themed HMI menus.
pub const MIN_HMI_LIT_PERCENT: f64 = 25.0;

/// Pixel metrics for one 800×480 display output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenMetrics {
    pub width: u32,
    pub height: u32,
    pub non_black_pixels: u64,
    pub total_pixels: u64,
}

impl ScreenMetrics {
    /// Fraction of pixels that are not pure black (`0.0..=100.0`).
    pub fn lit_percent(self) -> f64 {
        if self.total_pixels == 0 {
            0.0
        } else {
            ((self.non_black_pixels as f64 / self.total_pixels as f64) * 100.0).clamp(0.0, 100.0)
        }
    }

    /// Whether any pixel on the screen is non-black.
    pub fn is_painted(self) -> bool {
        self.non_black_pixels > 0
    }

    /// Whether the touchscreen passes the [`MIN_HMI_LIT_PERCENT`] threshold for a rendered HMI.
    pub fn is_hmi_lit(self) -> bool {
        self.lit_percent() >= MIN_HMI_LIT_PERCENT
    }
}

/// Whether all [`REQUIRED_HMI_UNITS`] reported `active` in `probe`.
pub fn hmi_units_active(probe: &ParsedProbe) -> bool {
    REQUIRED_HMI_UNITS
        .iter()
        .all(|&unit| probe.hmi_units.get(unit).is_some_and(|status| status.active == "active"))
}

/// Determines whether the HMI is currently up based on a guest probe, touchscreen pixel metrics
/// and whether the VUC link reported `user-on` in this start.
pub fn is_hmi_up(
    probe: &ParsedProbe,
    touchscreen: Option<ScreenMetrics>,
    vuc_user_on: bool,
) -> bool {
    vuc_user_on && hmi_units_active(probe) && touchscreen.is_some_and(ScreenMetrics::is_hmi_lit)
}

/// Result of feeding one guest probe into [`HmiHoldTracker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldUpdate {
    /// HMI is confirmed up; `hold_reached` is `true` once `held >= hold_target`.
    Up { held: Duration, hold_reached: bool },
    /// HMI was holding but reset due to a restart, PID change, new active recovery handler,
    /// uptime drop, or screen loss.
    Reset { reason: String },
    /// HMI is not up yet.
    NotReady,
}

/// Cohesive state for an in-progress continuous HMI hold so partial resets are unrepresentable.
#[derive(Debug)]
struct ActiveHold {
    since: Instant,
    tracked_pids: BTreeMap<String, u32>,
    /// Active/failed `recovery@` handlers observed on the immediately preceding probe.
    prev_recovery: BTreeSet<String>,
}

/// Timestamped touchscreen reading.
#[derive(Debug, Clone, Copy)]
struct ScreenReading {
    metrics: ScreenMetrics,
    checked_at: Instant,
}

/// Pure state machine tracking continuous HMI uptime within a single production start.
///
/// Advances the hold timer only on fresh, successful guest probes where:
/// - the VUC link has reported `reached user-on` in this start;
/// - every [`REQUIRED_HMI_UNITS`] entry is `active` with a stable `MainPID`;
/// - no new active `recovery@` handler appeared since the previous probe and guest `/proc/uptime`
///   did not drop;
/// - a recent touchscreen reading (no older than [`SCREEN_RECHECK_INTERVAL`]) meets
///   [`MIN_HMI_LIT_PERCENT`], confirmed again on the final screenshot before declaring hold.
#[derive(Debug, Default)]
pub struct HmiHoldTracker {
    active: Option<ActiveHold>,
    max_hold: Duration,
    consecutive_probe_failures: u32,
    last_screen: Option<ScreenReading>,
    last_uptime_secs: Option<f64>,
}

impl HmiHoldTracker {
    /// Returns whether a fresh touchscreen check should be taken before evaluating `probe`.
    pub fn needs_screen_check(&self, probe: &ParsedProbe, vuc_user_on: bool, now: Instant) -> bool {
        if !vuc_user_on || !hmi_units_active(probe) {
            return false;
        }
        match self.last_screen {
            Some(reading) if reading.metrics.is_hmi_lit() => {
                now.saturating_duration_since(reading.checked_at) >= SCREEN_RECHECK_INTERVAL
            }
            _ => true,
        }
    }

    /// Records a newly measured touchscreen frame. Does not clear `active` directly so
    /// [`record_probe`](Self::record_probe) can emit [`HoldUpdate::Reset`] when a screen goes
    /// dark mid-hold.
    pub fn record_screen(&mut self, metrics: ScreenMetrics, now: Instant) {
        self.last_screen = Some(ScreenReading { metrics, checked_at: now });
    }

    /// Clears the cached touchscreen reading after a failed screen probe so a stale lit frame
    /// can never advance the hold timer.
    pub fn record_screen_failure(&mut self) {
        self.last_screen = None;
    }

    /// Evaluates a fresh guest probe against the hold target at `now`.
    pub fn record_probe(
        &mut self,
        probe: &ParsedProbe,
        vuc_user_on: bool,
        hold_target: Duration,
        now: Instant,
    ) -> HoldUpdate {
        self.consecutive_probe_failures = 0;

        // Detect an unseen guest reboot via `/proc/uptime` dropping backwards.
        let uptime_dropped = match (self.last_uptime_secs, probe.uptime_secs) {
            (Some(prev), Some(curr)) => curr + 1.0 < prev,
            _ => false,
        };
        if let Some(curr) = probe.uptime_secs {
            self.last_uptime_secs = Some(curr);
        }

        if let Some(active) = &self.active {
            if uptime_dropped {
                self.reset_hold();
                return HoldUpdate::Reset { reason: "guest uptime dropped between probes".into() };
            }
            if let Some(target) =
                probe.active_recovery_handlers.difference(&active.prev_recovery).next()
            {
                let reason = format!("active recovery handler for {target} appeared");
                self.reset_hold();
                return HoldUpdate::Reset { reason };
            }
            if let Some(unit) = changed_required_pid(probe, &active.tracked_pids) {
                self.reset_hold();
                return HoldUpdate::Reset {
                    reason: format!("required HMI unit {unit} changed MainPID between probes"),
                };
            }
        }

        let fresh_screen = self
            .last_screen
            .filter(|r| now.saturating_duration_since(r.checked_at) <= SCREEN_RECHECK_INTERVAL)
            .map(|r| r.metrics);

        if is_hmi_up(probe, fresh_screen, vuc_user_on) {
            let since = match &mut self.active {
                Some(active) => {
                    // Advance baseline to the latest probe so a cleared handler that re-appears
                    // later is detected as a new activation.
                    active.prev_recovery = probe.active_recovery_handlers.clone();
                    active.since
                }
                None => {
                    self.active = Some(ActiveHold {
                        since: now,
                        tracked_pids: collect_required_pids(probe),
                        prev_recovery: probe.active_recovery_handlers.clone(),
                    });
                    now
                }
            };
            let held = now.saturating_duration_since(since);
            let hold_reached = held >= hold_target;
            // Do not commit `max_hold >= hold_target` until `confirm_final_screen` succeeds.
            if !hold_reached {
                self.max_hold = self.max_hold.max(held);
            }
            HoldUpdate::Up { held, hold_reached }
        } else {
            let was_holding = self.active.is_some();
            self.reset_hold();
            if was_holding {
                HoldUpdate::Reset { reason: "HMI units, VUC user-on or screen dropped out".into() }
            } else {
                HoldUpdate::NotReady
            }
        }
    }

    /// Records a failed guest shell probe; after [`MAX_CONSECUTIVE_PROBE_FAILURES`] failures in a
    /// row, invalidates any in-progress hold and cached screen state.
    pub fn record_probe_failure(&mut self) -> bool {
        self.consecutive_probe_failures = self.consecutive_probe_failures.saturating_add(1);
        if self.consecutive_probe_failures >= MAX_CONSECUTIVE_PROBE_FAILURES {
            self.reset_hold();
            true
        } else {
            false
        }
    }

    /// Verifies the final screenshot captured at hold completion; commits `max_hold` only when
    /// the final frame meets [`MIN_HMI_LIT_PERCENT`], otherwise invalidates the hold and returns
    /// `false`.
    pub fn confirm_final_screen(&mut self, screen: Option<ScreenMetrics>, now: Instant) -> bool {
        match (screen, &self.active) {
            (Some(metrics), Some(active)) if metrics.is_hmi_lit() => {
                let held = now.saturating_duration_since(active.since);
                self.max_hold = self.max_hold.max(held);
                self.record_screen(metrics, now);
                true
            }
            _ => {
                self.reset_hold();
                false
            }
        }
    }

    /// Longest confirmed continuous HMI hold observed during this start.
    pub fn max_hold(&self) -> Duration {
        self.max_hold
    }

    fn reset_hold(&mut self) {
        self.active = None;
        self.last_screen = None;
    }
}

fn collect_required_pids(probe: &ParsedProbe) -> BTreeMap<String, u32> {
    let mut pids = BTreeMap::new();
    for &unit in REQUIRED_HMI_UNITS {
        if let Some(pid) = probe.hmi_units.get(unit).and_then(|s| s.main_pid) {
            pids.insert(unit.to_owned(), pid);
        }
    }
    pids
}

fn changed_required_pid(
    probe: &ParsedProbe,
    tracked: &BTreeMap<String, u32>,
) -> Option<&'static str> {
    REQUIRED_HMI_UNITS.iter().copied().find(|&unit| {
        tracked.get(unit).copied() != probe.hmi_units.get(unit).and_then(|s| s.main_pid)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::UnitStatus;

    fn active_hmi_probe(base_pid: u32) -> ParsedProbe {
        let mut probe = ParsedProbe { uptime_secs: Some(100.0), ..ParsedProbe::default() };
        for (i, &unit) in REQUIRED_HMI_UNITS.iter().enumerate() {
            probe.hmi_units.insert(
                unit.to_owned(),
                UnitStatus { active: "active".into(), main_pid: Some(base_pid + i as u32) },
            );
        }
        probe
    }

    fn lit_hmi_screen() -> ScreenMetrics {
        ScreenMetrics {
            width: 800,
            height: 480,
            non_black_pixels: 300_000,
            total_pixels: 800 * 480,
        }
    }

    fn splash_screen() -> ScreenMetrics {
        // ~10.9% lit (welcome splash) — below MIN_HMI_LIT_PERCENT (25%).
        ScreenMetrics { width: 800, height: 480, non_black_pixels: 42_000, total_pixels: 800 * 480 }
    }

    fn dark_screen() -> ScreenMetrics {
        ScreenMetrics { non_black_pixels: 0, ..lit_hmi_screen() }
    }

    #[test]
    fn hmi_up_requires_vuc_user_on_active_units_and_lit_threshold() {
        let mut probe = active_hmi_probe(100);
        assert!(hmi_units_active(&probe));
        assert!(!is_hmi_up(&probe, None, true), "unverified screen");
        assert!(!is_hmi_up(&probe, Some(dark_screen()), true), "dark screen");
        assert!(!is_hmi_up(&probe, Some(splash_screen()), true), "boot splash below 25%");
        assert!(!is_hmi_up(&probe, Some(lit_hmi_screen()), false), "missing VUC user-on");
        assert!(is_hmi_up(&probe, Some(lit_hmi_screen()), true));

        probe.hmi_units.insert(
            "wayland.service".into(),
            UnitStatus { active: "failed".into(), main_pid: None },
        );
        assert!(!is_hmi_up(&probe, Some(lit_hmi_screen()), true));
    }

    #[test]
    fn pid_change_and_uptime_drop_reset_the_hold() {
        let t0 = Instant::now();
        let hold = Duration::from_secs(120);
        let mut tracker = HmiHoldTracker::default();
        let p0 = active_hmi_probe(500);
        tracker.record_screen(lit_hmi_screen(), t0);
        assert_eq!(
            tracker.record_probe(&p0, true, hold, t0),
            HoldUpdate::Up { held: Duration::ZERO, hold_reached: false }
        );

        // MainPID of a required HMI unit changes between probes -> crash loop detected.
        let mut p1 = p0.clone();
        p1.uptime_secs = Some(130.0);
        p1.hmi_units.insert(
            "wayland.service".into(),
            UnitStatus { active: "active".into(), main_pid: Some(999) },
        );
        let res = tracker.record_probe(&p1, true, hold, t0 + Duration::from_secs(30));
        assert!(matches!(res, HoldUpdate::Reset { ref reason } if reason.contains("MainPID")));

        // Re-establish hold, then drop guest uptime (unobserved reset).
        let t2 = t0 + Duration::from_secs(40);
        tracker.record_screen(lit_hmi_screen(), t2);
        assert!(matches!(tracker.record_probe(&p1, true, hold, t2), HoldUpdate::Up { .. }));
        let mut p2 = p1.clone();
        p2.uptime_secs = Some(25.0);
        let res = tracker.record_probe(&p2, true, hold, t2 + Duration::from_secs(30));
        assert!(matches!(res, HoldUpdate::Reset { ref reason } if reason.contains("uptime")));
    }

    #[test]
    fn per_target_recovery_comparison_detects_new_replaced_and_reappeared_handlers() {
        let t0 = Instant::now();
        let hold = Duration::from_secs(300);
        let mut tracker = HmiHoldTracker::default();

        // Start hold with audio-demo already active from boot.
        let mut p0 = active_hmi_probe(500);
        p0.active_recovery_handlers.insert("audio-demo".into());
        tracker.record_screen(lit_hmi_screen(), t0);
        assert!(matches!(tracker.record_probe(&p0, true, hold, t0), HoldUpdate::Up { .. }));

        // Same active handler stays steady -> hold continues.
        let mut p1 = p0.clone();
        p1.uptime_secs = Some(130.0);
        assert!(matches!(
            tracker.record_probe(&p1, true, hold, t0 + Duration::from_secs(30)),
            HoldUpdate::Up { held, .. } if held == Duration::from_secs(30)
        ));

        // Different target appears while previous clears (same set size!) -> must reset.
        let mut p2 = active_hmi_probe(500);
        p2.uptime_secs = Some(160.0);
        p2.active_recovery_handlers.insert("nav-demo".into());
        let res = tracker.record_probe(&p2, true, hold, t0 + Duration::from_secs(60));
        assert!(
            matches!(res, HoldUpdate::Reset { ref reason } if reason.contains("nav-demo")),
            "expected nav-demo reset, got {res:?}"
        );

        // Re-establish hold with nav-demo active, let it clear, then re-appear -> must reset.
        let t3 = t0 + Duration::from_secs(70);
        tracker.record_screen(lit_hmi_screen(), t3);
        assert!(matches!(tracker.record_probe(&p2, true, hold, t3), HoldUpdate::Up { .. }));

        let mut p3_clear = active_hmi_probe(500);
        p3_clear.uptime_secs = Some(190.0);
        assert!(matches!(
            tracker.record_probe(&p3_clear, true, hold, t3 + Duration::from_secs(30)),
            HoldUpdate::Up { .. }
        ));

        let mut p4_reappear = active_hmi_probe(500);
        p4_reappear.uptime_secs = Some(220.0);
        p4_reappear.active_recovery_handlers.insert("nav-demo".into());
        let res = tracker.record_probe(&p4_reappear, true, hold, t3 + Duration::from_secs(60));
        assert!(
            matches!(res, HoldUpdate::Reset { ref reason } if reason.contains("nav-demo")),
            "expected re-appearance reset, got {res:?}"
        );
    }

    #[test]
    fn dark_screen_failed_recheck_and_unconfirmed_final_screen_invalidate_hold() {
        let t0 = Instant::now();
        let hold = Duration::from_secs(60);
        let probe = active_hmi_probe(200);
        let mut tracker = HmiHoldTracker::default();

        // Dark screen mid-hold must emit HoldUpdate::Reset (not NotReady).
        tracker.record_screen(lit_hmi_screen(), t0);
        assert!(matches!(tracker.record_probe(&probe, true, hold, t0), HoldUpdate::Up { .. }));
        let t1 = t0 + Duration::from_secs(30);
        tracker.record_screen(dark_screen(), t1);
        assert!(matches!(tracker.record_probe(&probe, true, hold, t1), HoldUpdate::Reset { .. }));

        // Failed 60s screen recheck must invalidate stale screen and reset hold.
        let t2 = t1 + Duration::from_secs(10);
        tracker.record_screen(lit_hmi_screen(), t2);
        assert!(matches!(tracker.record_probe(&probe, true, hold, t2), HoldUpdate::Up { .. }));
        let t3 = t2 + SCREEN_RECHECK_INTERVAL + Duration::from_secs(5);
        assert!(tracker.needs_screen_check(&probe, true, t3));
        tracker.record_screen_failure();
        assert!(matches!(tracker.record_probe(&probe, true, hold, t3), HoldUpdate::Reset { .. }));

        // Failed confirm_final_screen must NOT commit max_hold >= hold_target.
        let t4 = t3 + Duration::from_secs(10);
        let mut fresh = HmiHoldTracker::default();
        fresh.record_screen(lit_hmi_screen(), t4);
        assert!(matches!(fresh.record_probe(&probe, true, hold, t4), HoldUpdate::Up { .. }));
        let t_mid = t4 + Duration::from_secs(30);
        assert!(matches!(
            fresh.record_probe(&probe, true, hold, t_mid),
            HoldUpdate::Up { held, hold_reached: false } if held == Duration::from_secs(30)
        ));
        let t_end = t4 + hold;
        fresh.record_screen(lit_hmi_screen(), t_end);
        assert!(matches!(
            fresh.record_probe(&probe, true, hold, t_end),
            HoldUpdate::Up { hold_reached: true, .. }
        ));
        assert!(!fresh.confirm_final_screen(Some(splash_screen()), t_end));
        assert!(fresh.max_hold() < hold, "unconfirmed final hold must not count as full hold");
    }

    #[test]
    fn wedged_guest_resets_the_hold_after_consecutive_probe_failures() {
        let t0 = Instant::now();
        let hold = Duration::from_secs(60);
        let probe = active_hmi_probe(200);
        let mut tracker = HmiHoldTracker::default();

        tracker.record_screen(lit_hmi_screen(), t0);
        assert!(matches!(tracker.record_probe(&probe, true, hold, t0), HoldUpdate::Up { .. }));
        assert!(!tracker.record_probe_failure());
        assert!(tracker.record_probe_failure());

        let t1 = t0 + Duration::from_secs(100);
        assert!(tracker.needs_screen_check(&probe, true, t1));
        assert_eq!(tracker.record_probe(&probe, true, hold, t1), HoldUpdate::NotReady);
    }

    #[test]
    fn screen_metrics_lit_percent_is_clamped() {
        let clamped =
            ScreenMetrics { width: 10, height: 10, non_black_pixels: 500, total_pixels: 100 };
        assert_eq!(clamped.lit_percent(), 100.0);
        let empty = ScreenMetrics { width: 0, height: 0, non_black_pixels: 0, total_pixels: 0 };
        assert_eq!(empty.lit_percent(), 0.0);
    }
}
