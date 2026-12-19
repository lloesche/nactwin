//! Pure lifecycle domain model, start-ending classification and verdict evaluation.
//!
//! No I/O happens here: the runner feeds observed start records, [`nac_emu::Said`] summaries, VUC
//! observations and guest probes into these types, and [`evaluate_verdict`] produces the final
//! check result. Continuous HMI hold tracking lives in [`crate::hold`].

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use nac_emu::{Ending, Said, Watchdog};
use nac_image::bootloader::BootMode;
use nac_image::update::System;

use crate::hold::ScreenMetrics;
use crate::parse::{GuestLoad, MAX_TRACKED_UNITS, ParsedProbe, UnitStatus};

/// Systemd unit that repairs EFS lower-file tag-1 key ids in place and asks recovery to restart
/// the unit once.
const EFSCK_UNIT: &str = "ssw_efsck.service";
/// Recovery handler instance (`recovery@ssw_efsck:1.service`) invoked when [`EFSCK_UNIT`] fails
/// in production.
const EFSCK_RECOVERY_HANDLER: &str = "ssw_efsck:1";
/// Warning emitted when the first production start was restarted once by [`EFSCK_UNIT`]'s
/// faithful key-id repair and the following production start held the HMI cleanly.
const EFS_REPAIR_RESTART_WARNING: &str = "firmware repaired EFS key ids and restarted once";

/// What kind of boot a start represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartKind {
    Factory,
    Update,
    Production,
    TestSoftware,
}

impl StartKind {
    /// Maps the host bootloader's [`BootMode`] to a [`StartKind`].
    pub fn from_boot_mode(mode: BootMode) -> Self {
        match mode {
            BootMode::FactoryLoad => Self::Factory,
            BootMode::Update => Self::Update,
            BootMode::Normal => Self::Production,
            BootMode::TestSoftware => Self::TestSoftware,
        }
    }

    /// Maps `nac-init`'s announced [`System`] to a [`StartKind`].
    pub fn from_system(system: System) -> Self {
        match system {
            System::FactoryLoading => Self::Factory,
            System::Update => Self::Update,
            System::Production => Self::Production,
        }
    }

    /// Short human-readable label for tables and filenames.
    pub fn label(self) -> &'static str {
        match self {
            Self::Factory => "factory",
            Self::Update => "update",
            Self::Production => "production",
            Self::TestSoftware => "test-software",
        }
    }
}

/// How a single start ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartEnding {
    /// Factory initial loading reported success and the unit was power-cycled into update.
    FactoryComplete,
    /// Factory initial loading failed.
    FactoryFailed(String),
    /// The firmware update announced completion and restarted into production.
    UpdateComplete,
    /// The firmware update failed with the update program's reported reason.
    UpdateFailed(String),
    /// The emulated VUC reset the SoC because the lifesign stopped (reported over the VUC link).
    WatchdogReset,
    /// The guest restarted cleanly without completing factory loading or update.
    PowerCycle,
    /// The guest powered off or QEMU exited cleanly without requesting a restart.
    Shutdown { detail: String },
    /// The machine failed before finishing the start.
    Failed(String),
    /// The production start held the HMI up for the requested hold duration.
    HoldReached,
    /// The overall time budget expired while this start was running.
    BudgetExhausted,
    /// The check was interrupted by the caller (Ctrl-C).
    Interrupted,
}

impl StartEnding {
    /// Concise description suitable for the Markdown timeline table.
    pub fn summary(&self) -> String {
        match self {
            Self::FactoryComplete => "factory complete (power-cycle)".into(),
            Self::FactoryFailed(reason) => format!("factory failed: {reason}"),
            Self::UpdateComplete => "update complete (restart)".into(),
            Self::UpdateFailed(reason) => format!("update failed: {reason}"),
            Self::WatchdogReset => "watchdog reset (VUC lifesign stopped)".into(),
            Self::PowerCycle => "power-cycle / restart".into(),
            Self::Shutdown { detail } => format!("shutdown ({detail})"),
            Self::Failed(reason) => format!("failed: {reason}"),
            Self::HoldReached => "HMI hold reached".into(),
            Self::BudgetExhausted => "time budget spent".into(),
            Self::Interrupted => "interrupted (Ctrl-C)".into(),
        }
    }
}

/// Host load observed around a start or sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostLoad {
    /// Total `qemu-system-x86_64` processes running on the host (including this check's own).
    pub qemu_processes: usize,
    /// Logical CPUs available on the host.
    pub logical_cpus: usize,
    /// Overall host CPU utilisation in percent (`0.0..=100.0`), if available.
    pub cpu_percent: Option<f64>,
}

impl HostLoad {
    /// Combines two host load snapshots by keeping the peak process count and peak CPU percentage.
    pub fn merge_peak(self, other: Self) -> Self {
        let cpu_percent = match (self.cpu_percent, other.cpu_percent) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        Self {
            qemu_processes: self.qemu_processes.max(other.qemu_processes),
            logical_cpus: self.logical_cpus.max(other.logical_cpus),
            cpu_percent,
        }
    }
}

/// A screenshot checkpoint captured during a production start.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenshotCapture {
    /// Checkpoint label (e.g. `1m`, `3m`, `10m`, `final`).
    pub label: String,
    /// Elapsed time into this start when the screenshot was taken.
    pub elapsed: Duration,
    /// Path relative to the report directory for the touchscreen (left) image.
    pub touchscreen_path: Option<String>,
    pub touchscreen: Option<ScreenMetrics>,
    /// Path relative to the report directory for the cluster (right) image.
    pub cluster_path: Option<String>,
    pub cluster: Option<ScreenMetrics>,
    /// Error message if taking or decoding the screenshot failed.
    pub error: Option<String>,
}

/// Most recent HMI unit status snapshot captured during a production start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HmiSnapshot {
    /// Elapsed time into the start when sampled.
    pub elapsed: Duration,
    /// Unit name to systemd active state and `MainPID`.
    pub units: BTreeMap<String, UnitStatus>,
}

/// Complete record of one start of the emulated unit.
#[derive(Debug, Clone, PartialEq)]
pub struct StartRecord {
    /// 1-based sequence number across the lifecycle run.
    pub index: usize,
    pub kind: StartKind,
    pub duration: Duration,
    pub ending: StartEnding,
    /// Count of `watchdog reset` events reported over the VUC link during this start.
    pub vuc_watchdog_resets: u32,
    /// Count of `watchdog logged` events reported over the VUC link during this start.
    pub vuc_watchdog_logged: u32,
    /// Lifecycle modes reached as reported over the VUC link (e.g. `user-on`).
    pub vuc_modes_reached: Vec<String>,
    /// Most recent HMI unit status snapshot from this start.
    pub last_hmi_sample: Option<HmiSnapshot>,
    /// Bounded union of all failed units seen across probes of this start.
    pub failed_units: BTreeSet<String>,
    /// Bounded union of active or failed `recovery@` handler targets seen across probes.
    pub active_recovery_handlers: BTreeSet<String>,
    /// Peak 1-minute guest load observed during this start.
    pub peak_guest_load: Option<GuestLoad>,
    /// Last guest load observed during this start.
    pub last_guest_load: Option<GuestLoad>,
    /// Peak host load observed while this start ran.
    pub host_load: Option<HostLoad>,
    /// Longest continuous interval the HMI stayed up during this start.
    pub max_hmi_hold: Duration,
    /// Screenshots captured at checkpoints during this start.
    pub screenshots: Vec<ScreenshotCapture>,
    /// Relative path to this start's captured serial log in the report directory, if captured.
    pub serial_log_rel: Option<String>,
    /// Relative path to this start's QEMU log in the report directory, if non-empty.
    pub qemu_log_rel: Option<String>,
}

impl StartRecord {
    /// Creates an empty start record with default counters for start `index` of `kind`.
    pub fn new(index: usize, kind: StartKind) -> Self {
        Self {
            index,
            kind,
            duration: Duration::ZERO,
            ending: StartEnding::PowerCycle,
            vuc_watchdog_resets: 0,
            vuc_watchdog_logged: 0,
            vuc_modes_reached: Vec::new(),
            last_hmi_sample: None,
            failed_units: BTreeSet::new(),
            active_recovery_handlers: BTreeSet::new(),
            peak_guest_load: None,
            last_guest_load: None,
            host_load: None,
            max_hmi_hold: Duration::ZERO,
            screenshots: Vec::new(),
            serial_log_rel: None,
            qemu_log_rel: None,
        }
    }

    /// Merges one guest probe into this start's bounded aggregates and updates the latest HMI
    /// snapshot.
    pub fn record_probe(&mut self, elapsed: Duration, probe: ParsedProbe) {
        for unit in probe.failed_units {
            if self.failed_units.len() < MAX_TRACKED_UNITS {
                self.failed_units.insert(unit);
            }
        }
        for target in probe.active_recovery_handlers {
            if self.active_recovery_handlers.len() < MAX_TRACKED_UNITS {
                self.active_recovery_handlers.insert(target);
            }
        }
        if let Some(load) = probe.load {
            self.last_guest_load = Some(load);
            if self.peak_guest_load.is_none_or(|peak| load.one > peak.one) {
                self.peak_guest_load = Some(load);
            }
        }
        if !probe.hmi_units.is_empty() {
            self.last_hmi_sample = Some(HmiSnapshot { elapsed, units: probe.hmi_units });
        }
    }

    /// Updates this start's peak host load observation.
    pub fn record_host_load(&mut self, load: HostLoad) {
        self.host_load = Some(match self.host_load {
            Some(prev) => prev.merge_peak(load),
            None => load,
        });
    }
}

/// Final pass/fail verdict of the lifecycle check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The unit followed the fresh-unit lifecycle (`factory -> update -> production`, or with a
    /// single faithful `ssw_efsck` repair restart before the holding production start) and held
    /// the HMI up for the requested time.
    Pass {
        /// Non-fatal caveats (a single faithful `ssw_efsck` repair restart, or logged watchdog
        /// events while `--watchdog log` was set).
        warnings: Vec<String>,
    },
    /// The lifecycle check did not succeed.
    Fail { reason: String },
    /// The run was stopped early by Ctrl-C.
    Interrupted,
}

impl Verdict {
    /// Short uppercase label for the report header and exit summary.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pass { warnings } if warnings.is_empty() => "PASS",
            Self::Pass { .. } => "PASS (WITH WARNINGS)",
            Self::Fail { .. } => "FAIL",
            Self::Interrupted => "INTERRUPTED",
        }
    }

    /// Whether the check passed (exit code 0).
    pub fn is_pass(&self) -> bool {
        matches!(self, Self::Pass { .. })
    }
}

/// Complete report of a lifecycle check run.
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleReport {
    pub watchdog: Watchdog,
    pub budget: Duration,
    pub hold_target: Duration,
    pub checkpoints: Vec<Duration>,
    pub elapsed: Duration,
    pub host_load_start: HostLoad,
    pub host_load_end: HostLoad,
    pub peak_qemu_processes: usize,
    pub peak_host_cpu_percent: Option<f64>,
    pub starts: Vec<StartRecord>,
    pub verdict: Verdict,
}

/// Classifies how a start ended when it transitions to the next start (restart / power-cycle).
pub fn classify_transition_ending(
    kind: StartKind,
    said: &Said,
    vuc_watchdog_resets: u32,
) -> StartEnding {
    if vuc_watchdog_resets > 0 {
        return StartEnding::WatchdogReset;
    }
    match kind {
        StartKind::Factory if said.factory_succeeded => StartEnding::FactoryComplete,
        StartKind::Update if said.update_complete => StartEnding::UpdateComplete,
        _ => StartEnding::PowerCycle,
    }
}

/// Classifies how a start ended when the machine itself terminated (no further start).
pub fn classify_machine_end(
    kind: StartKind,
    said: &Said,
    vuc_watchdog_resets: u32,
    failure_reason: Option<&str>,
    exit_detail: &str,
) -> StartEnding {
    if vuc_watchdog_resets > 0 {
        return StartEnding::WatchdogReset;
    }
    if let Some(reason) = &said.update_failed {
        return StartEnding::UpdateFailed(reason.clone());
    }
    if kind == StartKind::Factory && said.factory_failed {
        let detail = failure_reason.unwrap_or("factory script reported failure").to_owned();
        return StartEnding::FactoryFailed(detail);
    }
    if let Some(reason) = failure_reason {
        return match kind {
            StartKind::Factory if !said.factory_succeeded => {
                StartEnding::FactoryFailed(reason.to_owned())
            }
            StartKind::Update if !said.update_complete => {
                StartEnding::UpdateFailed(reason.to_owned())
            }
            _ => StartEnding::Failed(reason.to_owned()),
        };
    }
    if said.ending == Some(Ending::PowerOff) {
        return StartEnding::Shutdown { detail: format!("power-off ({exit_detail})") };
    }
    StartEnding::Shutdown { detail: exit_detail.to_owned() }
}

/// Evaluates the overall [`Verdict`] from the recorded starts and configuration.
///
/// A fresh unit must follow the three-start sequence:
/// 1. `Factory` ending in `FactoryComplete`
/// 2. `Update` ending in `UpdateComplete`
/// 3. `Production` ending in `HoldReached`
///
/// One faithful exception is recognised by its triggering unit rather than timing: if the first
/// production start ended in a single VUC watchdog reset triggered by `ssw_efsck.service`
/// (`recovery@ssw_efsck:1.service`) after repairing EFS lower-file key ids (with no other
/// immediate node-restarting recovery handler) and the following production start reaches
/// `HoldReached` cleanly, the check passes with a warning (including any other failed units or
/// recovery handlers observed in start #3).
///
/// Every other missing stage, extra start, failure or VUC watchdog reset (whether it ended the
/// start or was reported over the VUC link during any start, including the final one) is a
/// [`Verdict::Fail`]. Under `--watchdog log`, logged lifesign stops produce a warning on pass.
pub fn evaluate_verdict(
    starts: &[StartRecord],
    watchdog: Watchdog,
    hold_target: Duration,
    interrupted: bool,
) -> Verdict {
    if interrupted || starts.iter().any(|s| matches!(s.ending, StartEnding::Interrupted)) {
        return Verdict::Interrupted;
    }
    if starts.is_empty() {
        return Verdict::Fail { reason: "no start was recorded".into() };
    }

    // One faithful exception: remove a single `ssw_efsck` repair watchdog reset in start #3 when
    // another start follows, then run the original three-start checks on the remaining starts.
    let (excused_repair, checked): (Option<&StartRecord>, Vec<&StartRecord>) = match starts {
        [f, u, repair, rest @ ..] if !rest.is_empty() && is_efsck_repair_restart(repair) => {
            let mut kept = Vec::with_capacity(2 + rest.len());
            kept.push(f);
            kept.push(u);
            kept.extend(rest);
            (Some(repair), kept)
        }
        _ => (None, starts.iter().collect()),
    };

    // Any VUC watchdog reset during any remaining start is always a failure (even on a
    // HoldReached start).
    if let Some(reset) = checked
        .iter()
        .copied()
        .find(|s| matches!(s.ending, StartEnding::WatchdogReset) || s.vuc_watchdog_resets > 0)
    {
        return Verdict::Fail { reason: format_watchdog_reset_reason(reset) };
    }

    // Check the exact three-start fresh-unit sequence: factory -> update -> production.
    if let [s1, s2, s3] = checked.as_slice()
        && s1.kind == StartKind::Factory
        && s1.ending == StartEnding::FactoryComplete
        && s2.kind == StartKind::Update
        && s2.ending == StartEnding::UpdateComplete
        && s3.kind == StartKind::Production
        && s3.ending == StartEnding::HoldReached
    {
        if excused_repair.is_some() && has_efsck_trigger(s3) {
            return Verdict::Fail {
                reason: format!(
                    "start #{} (production) triggered {EFSCK_UNIT} again after a repair restart",
                    s3.index
                ),
            };
        }
        let mut warnings = Vec::new();
        if let Some(repair) = excused_repair {
            warnings.push(format_efsck_repair_warning(repair));
        }
        let logged_events: u32 =
            starts.iter().map(|s| s.vuc_watchdog_logged).fold(0u32, u32::saturating_add);
        if watchdog == Watchdog::Log && logged_events > 0 {
            warnings.push(format!(
                "watchdog reset was disabled (--watchdog log) and {logged_events} lifesign \
                 stop(s) were logged"
            ));
        }
        return Verdict::Pass { warnings };
    }

    // Produce the most specific failure reason for why the sequence did not complete cleanly.
    if let Some(last) = starts.last() {
        match &last.ending {
            StartEnding::FactoryFailed(why) => {
                return Verdict::Fail { reason: format!("factory initial loading failed: {why}") };
            }
            StartEnding::UpdateFailed(why) => {
                return Verdict::Fail { reason: format!("firmware update failed: {why}") };
            }
            StartEnding::Failed(why) => {
                return Verdict::Fail { reason: format!("emulation failed: {why}") };
            }
            StartEnding::BudgetExhausted => {
                let reached_production = starts.iter().any(|s| s.kind == StartKind::Production);
                let best_hold = starts
                    .iter()
                    .filter(|s| s.kind == StartKind::Production)
                    .map(|s| s.max_hmi_hold)
                    .max()
                    .unwrap_or(Duration::ZERO);
                let reason = if !reached_production {
                    format!(
                        "time budget spent before reaching production (last start: {})",
                        last.kind.label()
                    )
                } else {
                    format!(
                        "time budget spent before HMI stayed up for {} (longest hold: {})",
                        crate::duration::format_duration(hold_target),
                        crate::duration::format_duration(best_hold),
                    )
                };
                return Verdict::Fail { reason };
            }
            StartEnding::Shutdown { detail } => {
                return Verdict::Fail {
                    reason: format!("unit shut down during {} start ({detail})", last.kind.label()),
                };
            }
            _ => {}
        }
    }

    let sequence = starts
        .iter()
        .map(|s| format!("#{} {} ({})", s.index, s.kind.label(), s.ending.summary()))
        .collect::<Vec<_>>()
        .join(" -> ");
    Verdict::Fail {
        reason: format!(
            "expected factory -> update -> production hold (3 starts), got {} start(s): {sequence}",
            starts.len()
        ),
    }
}

/// Splits a `recovery@` instance (`<unit>:<strategy>[:…]`) into `(unit, strategy)`.
fn parse_recovery_handler(handler: &str) -> Option<(&str, &str)> {
    let mut parts = handler.split(':');
    let unit = parts.next().filter(|s| !s.is_empty())?;
    let strategy = parts.next().filter(|s| !s.is_empty())?;
    Some((unit, strategy))
}

/// Whether a parsed `(unit, strategy)` pair is [`EFSCK_RECOVERY_HANDLER`].
fn is_efsck_parsed(parsed: (&str, &str)) -> bool {
    Some(parsed) == parse_recovery_handler(EFSCK_RECOVERY_HANDLER)
}

/// Whether `handler` is [`EFSCK_RECOVERY_HANDLER`].
fn is_efsck_handler(handler: &str) -> bool {
    parse_recovery_handler(handler).is_some_and(is_efsck_parsed)
}

/// Whether `start` recorded [`EFSCK_UNIT`] failing or [`EFSCK_RECOVERY_HANDLER`] running/failing.
fn has_efsck_trigger(start: &StartRecord) -> bool {
    start.failed_units.contains(EFSCK_UNIT)
        || start.active_recovery_handlers.iter().any(|h| is_efsck_handler(h))
}

/// Whether `start` recorded an immediate node-restarting recovery handler (strategy `1` or `7`)
/// other than [`EFSCK_RECOVERY_HANDLER`]. Non-immediate strategies (such as `keyprovider:2` or
/// `bluetooth:6:3`) do not request an immediate restart on first failure.
fn has_other_immediate_restart_handler(start: &StartRecord) -> bool {
    start.active_recovery_handlers.iter().any(|h| {
        parse_recovery_handler(h).is_some_and(|p| matches!(p.1, "1" | "7") && !is_efsck_parsed(p))
    })
}

/// Whether `start` is a production start ended by a single VUC watchdog reset triggered by
/// [`EFSCK_UNIT`]'s faithful key-id repair, with no competing immediate-restart recovery handler.
fn is_efsck_repair_restart(start: &StartRecord) -> bool {
    start.kind == StartKind::Production
        && start.ending == StartEnding::WatchdogReset
        && start.vuc_watchdog_resets <= 1
        && has_efsck_trigger(start)
        && !has_other_immediate_restart_handler(start)
}

/// Builds the pass warning for an excused [`EFSCK_UNIT`] repair restart, naming any other failed
/// units or recovery handlers recorded in that start so no fault is hidden.
fn format_efsck_repair_warning(repair: &StartRecord) -> String {
    let mut extras = BTreeSet::new();
    for unit in &repair.failed_units {
        if unit == EFSCK_UNIT {
            continue;
        }
        if let Some(target) =
            unit.strip_prefix("recovery@").and_then(|s| s.strip_suffix(".service"))
            && (is_efsck_handler(target) || repair.active_recovery_handlers.contains(target))
        {
            continue;
        }
        extras.insert(unit.as_str());
    }
    for handler in &repair.active_recovery_handlers {
        if !is_efsck_handler(handler) {
            extras.insert(handler.as_str());
        }
    }
    if extras.is_empty() {
        EFS_REPAIR_RESTART_WARNING.to_owned()
    } else {
        let list = extras.into_iter().collect::<Vec<_>>().join(", ");
        format!("{EFS_REPAIR_RESTART_WARNING} (also failed in start #{}: {list})", repair.index)
    }
}

/// Formats a watchdog-reset failure reason naming the start's failed units and active `recovery@`
/// handlers so the report surfaces which unit triggered the reset.
fn format_watchdog_reset_reason(reset: &StartRecord) -> String {
    let mut reason = if matches!(reset.ending, StartEnding::WatchdogReset) {
        format!("start #{} ({}) ended in a VUC watchdog reset", reset.index, reset.kind.label())
    } else {
        format!(
            "start #{} ({}) recorded {} VUC watchdog reset(s)",
            reset.index,
            reset.kind.label(),
            reset.vuc_watchdog_resets
        )
    };
    if !reset.failed_units.is_empty() {
        let failed = reset.failed_units.iter().cloned().collect::<Vec<_>>().join(", ");
        reason.push_str(&format!("; failed units: {failed}"));
    }
    if !reset.active_recovery_handlers.is_empty() {
        let handlers =
            reset.active_recovery_handlers.iter().cloned().collect::<Vec<_>>().join(", ");
        reason.push_str(&format!("; active recovery handlers: {handlers}"));
    }
    reason
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(index: usize, kind: StartKind, ending: StartEnding) -> StartRecord {
        let mut rec = StartRecord::new(index, kind);
        rec.serial_log_rel = Some(format!("logs/start-{index:02}-{}-serial.log", kind.label()));
        rec.duration = Duration::from_secs(60);
        rec.ending = ending;
        rec
    }

    #[test]
    fn exact_three_start_sequence_passes_without_warnings() {
        let starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            start(3, StartKind::Production, StartEnding::HoldReached),
        ];
        assert_eq!(
            evaluate_verdict(&starts, Watchdog::Reset, Duration::from_secs(900), false),
            Verdict::Pass { warnings: Vec::new() }
        );
    }

    #[test]
    fn extra_starts_missing_stages_or_watchdog_resets_fail() {
        let missing_factory = vec![
            start(1, StartKind::Update, StartEnding::UpdateComplete),
            start(2, StartKind::Production, StartEnding::HoldReached),
        ];
        assert!(
            !evaluate_verdict(&missing_factory, Watchdog::Reset, Duration::from_secs(900), false)
                .is_pass()
        );

        let extra_update = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::PowerCycle),
            start(3, StartKind::Update, StartEnding::UpdateComplete),
            start(4, StartKind::Production, StartEnding::HoldReached),
        ];
        assert!(
            !evaluate_verdict(&extra_update, Watchdog::Reset, Duration::from_secs(900), false)
                .is_pass()
        );

        let mut reset_start = start(3, StartKind::Production, StartEnding::WatchdogReset);
        reset_start.vuc_watchdog_resets = 1;
        reset_start.failed_units.insert("demo-audio.service".into());
        reset_start.active_recovery_handlers.insert("demo-audio:3".into());
        let reset_then_hold = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            reset_start,
            start(4, StartKind::Production, StartEnding::HoldReached),
        ];
        let verdict =
            evaluate_verdict(&reset_then_hold, Watchdog::Reset, Duration::from_secs(900), false);
        assert!(
            matches!(
                verdict,
                Verdict::Fail { ref reason }
                    if reason.contains("watchdog reset")
                        && reason.contains("demo-audio.service")
                        && reason.contains("demo-audio:3")
            ),
            "unexpected verdict: {verdict:?}"
        );
    }

    #[test]
    fn watchdog_reset_recorded_in_final_hold_start_still_fails() {
        let mut prod = start(3, StartKind::Production, StartEnding::HoldReached);
        prod.vuc_watchdog_resets = 1;
        prod.failed_units.insert("broken-svc.service".into());
        prod.active_recovery_handlers.insert("broken-svc:1".into());
        let starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            prod,
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&starts, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL when final HoldReached start recorded a watchdog reset");
        };
        assert!(reason.contains("1 VUC watchdog reset"), "{reason}");
        assert!(reason.contains("broken-svc.service"), "{reason}");
        assert!(reason.contains("broken-svc:1"), "{reason}");
    }

    #[test]
    fn watchdog_log_events_add_a_warning_when_reset_is_disabled() {
        let mut prod = start(3, StartKind::Production, StartEnding::HoldReached);
        prod.vuc_watchdog_logged = 2;
        let starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            prod,
        ];
        let Verdict::Pass { warnings } =
            evaluate_verdict(&starts, Watchdog::Log, Duration::from_secs(900), false)
        else {
            panic!("expected pass with warnings under --watchdog log");
        };
        assert!(warnings.iter().any(|w| w.contains("--watchdog log") && w.contains('2')));
    }

    #[test]
    fn update_failure_and_budget_expiry_produce_descriptive_fail_verdicts() {
        let failed = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateFailed("opkg install failed".into())),
        ];
        assert_eq!(
            evaluate_verdict(&failed, Watchdog::Reset, Duration::from_secs(900), false),
            Verdict::Fail { reason: "firmware update failed: opkg install failed".into() }
        );

        let mut timed_out = start(3, StartKind::Production, StartEnding::BudgetExhausted);
        timed_out.max_hmi_hold = Duration::from_secs(240);
        let starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            timed_out,
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&starts, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!();
        };
        assert!(reason.contains("15m00s") && reason.contains("4m00s"), "{reason}");
    }

    #[test]
    fn start_record_collections_stay_bounded() {
        let mut rec = StartRecord::new(1, StartKind::Production);
        for batch in 0..3 {
            let mut probe = ParsedProbe::default();
            for i in 0..150 {
                probe.failed_units.push(format!("unit-{batch}-{i}.service"));
                probe.active_recovery_handlers.insert(format!("rec-{batch}-{i}"));
            }
            rec.record_probe(Duration::from_secs(batch as u64 * 30), probe);
        }
        assert_eq!(rec.failed_units.len(), MAX_TRACKED_UNITS);
        assert_eq!(rec.active_recovery_handlers.len(), MAX_TRACKED_UNITS);
    }

    #[test]
    fn classifies_transition_and_machine_endings_from_nac_emu_said() {
        assert_eq!(
            classify_transition_ending(StartKind::Production, &Said::default(), 1),
            StartEnding::WatchdogReset
        );
        let done = Said { update_complete: true, ..Said::default() };
        assert_eq!(
            classify_transition_ending(StartKind::Update, &done, 0),
            StartEnding::UpdateComplete
        );
        let fail = Said { update_failed: Some("step failed".into()), ..Said::default() };
        assert_eq!(
            classify_machine_end(StartKind::Update, &fail, 0, None, "exit 0"),
            StartEnding::UpdateFailed("step failed".into())
        );
        let factory_done = Said { factory_succeeded: true, ..Said::default() };
        assert_eq!(
            classify_machine_end(
                StartKind::Factory,
                &factory_done,
                0,
                Some("restarting: spawn error"),
                "restarting: spawn error",
            ),
            StartEnding::Failed("restarting: spawn error".into())
        );
        let off = Said { ending: Some(Ending::PowerOff), ..Said::default() };
        assert_eq!(
            classify_machine_end(StartKind::Production, &off, 0, None, "exit 0"),
            StartEnding::Shutdown { detail: "power-off (exit 0)".into() }
        );
    }

    #[test]
    fn single_efsck_repair_restart_passes_with_named_warning() {
        // Real-unit behaviour: `ssw_efsck.service` fails and its recovery cuts the lifesign,
        // triggering one VUC watchdog reset before the next production start holds cleanly.
        let mut efsck_reset = start(3, StartKind::Production, StartEnding::WatchdogReset);
        efsck_reset.vuc_watchdog_resets = 1;
        efsck_reset.failed_units.insert(EFSCK_UNIT.into());
        efsck_reset.failed_units.insert("recovery@ssw_efsck:1.service".into());
        efsck_reset.active_recovery_handlers.insert(EFSCK_RECOVERY_HANDLER.into());
        let starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            efsck_reset,
            start(4, StartKind::Production, StartEnding::HoldReached),
        ];
        assert_eq!(
            evaluate_verdict(&starts, Watchdog::Reset, Duration::from_secs(900), false),
            Verdict::Pass { warnings: vec![EFS_REPAIR_RESTART_WARNING.into()] }
        );

        // Other failed units and non-immediate recovery handlers (including three-part
        // `<unit>:<strategy>:<count>` handlers like `bluetooth:6:3`) do not disqualify `ssw_efsck`
        // and are appended to the warning so no fault in start #3 is hidden, without duplicating
        // a failed `recovery@<H>.service` already recorded in `active_recovery_handlers`.
        let mut with_other_faults = start(3, StartKind::Production, StartEnding::WatchdogReset);
        with_other_faults.vuc_watchdog_resets = 1;
        with_other_faults.active_recovery_handlers.insert(EFSCK_RECOVERY_HANDLER.into());
        with_other_faults.active_recovery_handlers.insert("keyprovider:2".into());
        with_other_faults.active_recovery_handlers.insert("bluetooth:6:3".into());
        with_other_faults.failed_units.insert("recovery@keyprovider:2.service".into());
        with_other_faults.failed_units.insert("ovip-sys-mirrorlink.service".into());
        let mut hold = start(4, StartKind::Production, StartEnding::HoldReached);
        hold.vuc_watchdog_logged = 1;
        let starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            with_other_faults,
            hold,
        ];
        let Verdict::Pass { warnings } =
            evaluate_verdict(&starts, Watchdog::Log, Duration::from_secs(900), false)
        else {
            panic!("expected PASS (WITH WARNINGS)");
        };
        assert_eq!(
            warnings.first().map(String::as_str),
            Some(
                "firmware repaired EFS key ids and restarted once (also failed in start #3: \
                 bluetooth:6:3, keyprovider:2, ovip-sys-mirrorlink.service)"
            )
        );
        assert!(warnings.iter().any(|w| w.contains("--watchdog log") && w.contains('1')));
    }

    #[test]
    fn non_efsck_or_ambiguous_production_restarts_fail_with_specific_reason() {
        // Production PowerCycle without `ssw_efsck` stays a failure.
        let plain_restart = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            start(3, StartKind::Production, StartEnding::PowerCycle),
            start(4, StartKind::Production, StartEnding::HoldReached),
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&plain_restart, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL on non-efsck production restart");
        };
        assert!(reason.contains("got 4 start(s)"), "{reason}");

        // `PowerCycle` is the catch-all ending for unexplained restarts, so even with `ssw_efsck`
        // recorded it is NOT excused; only a single VUC watchdog reset is.
        let mut efsck_power_cycle = start(3, StartKind::Production, StartEnding::PowerCycle);
        efsck_power_cycle.failed_units.insert(EFSCK_UNIT.into());
        efsck_power_cycle.active_recovery_handlers.insert(EFSCK_RECOVERY_HANDLER.into());
        let power_cycle_starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            efsck_power_cycle,
            start(4, StartKind::Production, StartEnding::HoldReached),
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&power_cycle_starts, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL when ssw_efsck start ended in PowerCycle");
        };
        assert!(reason.contains("got 4 start(s)"), "{reason}");

        // Competing immediate node-restarting handlers (`:1` / `:7`) in `active_recovery_handlers`
        // must fail and surface the competing handler.
        for other in ["iptables:1", "dbus:7"] {
            let mut ambiguous = start(3, StartKind::Production, StartEnding::WatchdogReset);
            ambiguous.vuc_watchdog_resets = 1;
            ambiguous.failed_units.insert(EFSCK_UNIT.into());
            ambiguous.active_recovery_handlers.insert(other.into());
            let starts = vec![
                start(1, StartKind::Factory, StartEnding::FactoryComplete),
                start(2, StartKind::Update, StartEnding::UpdateComplete),
                ambiguous,
                start(4, StartKind::Production, StartEnding::HoldReached),
            ];
            let Verdict::Fail { reason } =
                evaluate_verdict(&starts, Watchdog::Reset, Duration::from_secs(900), false)
            else {
                panic!("expected FAIL when {other} also ran");
            };
            assert!(reason.contains(other), "expected {other} in reason: {reason}");
        }
    }

    #[test]
    fn repeated_or_recurring_efsck_failures_and_post_repair_failures_report_true_cause() {
        let mut repair = start(3, StartKind::Production, StartEnding::WatchdogReset);
        repair.vuc_watchdog_resets = 1;
        repair.failed_units.insert(EFSCK_UNIT.into());

        // Two `ssw_efsck` restarts (5 starts) violate "restarted once" and blame start #4.
        let mut second_repair = start(4, StartKind::Production, StartEnding::WatchdogReset);
        second_repair.vuc_watchdog_resets = 1;
        second_repair.failed_units.insert(EFSCK_UNIT.into());
        let repeated = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            repair.clone(),
            second_repair,
            start(5, StartKind::Production, StartEnding::HoldReached),
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&repeated, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL on repeated ssw_efsck restart");
        };
        assert!(reason.contains("start #4"), "{reason}");

        // `ssw_efsck` failing again on the holding start names start #4 and `ssw_efsck.service`.
        let mut bad_hold = start(4, StartKind::Production, StartEnding::HoldReached);
        bad_hold.failed_units.insert(EFSCK_UNIT.into());
        let recurring = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            repair.clone(),
            bad_hold,
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&recurring, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL when ssw_efsck recurs on start #4");
        };
        assert!(reason.contains("start #4") && reason.contains(EFSCK_UNIT), "{reason}");

        // Budget exhaustion on start #4 after a faithful repair reports budget expiry, not #3.
        let mut timed_out = start(4, StartKind::Production, StartEnding::BudgetExhausted);
        timed_out.max_hmi_hold = Duration::from_secs(120);
        let budget_after_repair = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            repair.clone(),
            timed_out,
        ];
        let Verdict::Fail { reason } = evaluate_verdict(
            &budget_after_repair,
            Watchdog::Reset,
            Duration::from_secs(900),
            false,
        ) else {
            panic!("expected FAIL on budget exhaustion after repair");
        };
        assert!(reason.contains("time budget spent"), "{reason}");

        // Three-start run ending at start #3's `ssw_efsck` reset (no recovery start followed)
        // fails blaming start #3.
        let no_recovery = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            repair.clone(),
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&no_recovery, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL when no start follows ssw_efsck reset");
        };
        assert!(reason.contains("start #3"), "{reason}");

        // Watchdog reset during Factory/Update alongside an `ssw_efsck` start #3 blames #1/#2.
        let mut dirty_update = start(2, StartKind::Update, StartEnding::UpdateComplete);
        dirty_update.vuc_watchdog_resets = 1;
        let reset_in_update = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            dirty_update,
            repair,
            start(4, StartKind::Production, StartEnding::HoldReached),
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&reset_in_update, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL when Update recorded a watchdog reset");
        };
        assert!(reason.contains("start #2"), "{reason}");

        // Multiple watchdog resets inside start #3 or an `ssw_efsck` failure during Update fail.
        let mut double_reset = start(3, StartKind::Production, StartEnding::WatchdogReset);
        double_reset.vuc_watchdog_resets = 2;
        double_reset.failed_units.insert(EFSCK_UNIT.into());
        let starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            start(2, StartKind::Update, StartEnding::UpdateComplete),
            double_reset,
            start(4, StartKind::Production, StartEnding::HoldReached),
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&starts, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL on double watchdog reset in start #3");
        };
        assert!(reason.contains("start #3"), "{reason}");

        let mut update_efsck = start(2, StartKind::Update, StartEnding::PowerCycle);
        update_efsck.failed_units.insert(EFSCK_UNIT.into());
        let starts = vec![
            start(1, StartKind::Factory, StartEnding::FactoryComplete),
            update_efsck,
            start(3, StartKind::Update, StartEnding::UpdateComplete),
            start(4, StartKind::Production, StartEnding::HoldReached),
        ];
        let Verdict::Fail { reason } =
            evaluate_verdict(&starts, Watchdog::Reset, Duration::from_secs(900), false)
        else {
            panic!("expected FAIL on ssw_efsck restart during Update");
        };
        assert!(reason.contains("got 4 start(s)"), "{reason}");
    }
}
