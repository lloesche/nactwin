//! Live lifecycle check runner: boots a fresh emulated unit, follows it across factory loading,
//! firmware update and production starts, collects guest probes, host load and dual-screen
//! screenshots, copies per-start logs kept by `nac-emu`, and writes the final Markdown report.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use nac_emu::{End, EndedStart, MAX_CPUS, Machine, MachineConfig, Said, Sound};
use nac_image::bootloader::BootMode;

use crate::duration::{format_checkpoint_tag, format_duration};
use crate::hold::{HmiHoldTracker, HoldUpdate, ScreenMetrics};
use crate::host_load::HostLoadSampler;
use crate::parse::{guest_probe_command, parse_guest_probe};
use crate::report::render_markdown;
use crate::verdict::{
    HostLoad, LifecycleReport, ScreenshotCapture, StartEnding, StartKind, StartRecord,
    classify_machine_end, classify_transition_ending, evaluate_verdict,
};
use crate::vuc_watch::VucWatch;
use crate::{CheckConfig, CheckOutcome, Error};
use nac_emu::screenshot::{measure_touchscreen_png, split_display_png};
use nac_emu::shell;

/// Main loop polling cadence.
const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Delay before the first guest shell probe in any start.
const FIRST_PROBE_DELAY: Duration = Duration::from_secs(25);
/// Cadence between periodic guest shell probes.
const PROBE_INTERVAL: Duration = Duration::from_secs(30);
/// Maximum time allowed for a single guest shell probe command.
const SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Cadence between host load readings during a start.
const HOST_LOAD_INTERVAL: Duration = Duration::from_secs(15);
/// Hard cap on the number of starts recorded in one lifecycle run (guards against crash loops).
const MAX_STARTS: usize = 128;
/// Maximum serial log bytes copied per start (16 MiB).
const MAX_SAVED_SERIAL_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum QEMU log bytes copied per start (256 KiB).
const MAX_SAVED_QEMU_BYTES: u64 = 256 * 1024;

static WORK_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Owns the machine directory for a check run: deletes a temporary directory on drop, or leaves a
/// caller-chosen `--keep-machine` directory in place after QEMU stops.
struct MachineDirGuard {
    path: PathBuf,
    keep: bool,
}

impl MachineDirGuard {
    /// Creates a brand-new, guaranteed-empty directory under `parent`, retrying with the next
    /// sequence number if a stale directory with the same PID name already exists.
    fn create(parent: &Path) -> Result<Self, Error> {
        fs::create_dir_all(parent).map_err(|source| Error::Io {
            what: format!("creating {}", parent.display()),
            source,
        })?;
        for _ in 0..1024 {
            let seq = WORK_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".nac-check-machine-{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path, keep: false }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(Error::Io { what: format!("creating {}", path.display()), source });
                }
            }
        }
        Err(Error::Config(format!(
            "could not allocate a unique temporary machine directory in {}",
            parent.display()
        )))
    }

    /// Prepares `dir` (and `dir/run`) for a kept machine directory that is not deleted on drop.
    fn keep(dir: &Path) -> Result<Self, Error> {
        fs::create_dir_all(dir.join("run"))
            .map_err(|source| Error::Io { what: format!("creating {}", dir.display()), source })?;
        Ok(Self { path: dir.to_owned(), keep: true })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for MachineDirGuard {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        // On Windows, QEMU or lock handles can take a moment to disappear after process exit.
        for attempt in 0..10 {
            match fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return,
                Err(err) if attempt == 9 => {
                    log::warn!(
                        "could not remove temporary machine dir {}: {err}",
                        self.path.display()
                    );
                }
                Err(_) => thread::sleep(Duration::from_millis(150)),
            }
        }
    }
}

/// Tracks host load peaks across the entire lifecycle check.
struct HostTracker {
    sampler: HostLoadSampler,
    peak_qemu_processes: usize,
    peak_cpu_percent: Option<f64>,
}

impl HostTracker {
    fn new() -> Self {
        Self { sampler: HostLoadSampler::new(), peak_qemu_processes: 0, peak_cpu_percent: None }
    }

    fn record(&mut self, load: HostLoad) -> HostLoad {
        self.peak_qemu_processes = self.peak_qemu_processes.max(load.qemu_processes);
        if let Some(pct) = load.cpu_percent {
            self.peak_cpu_percent = Some(self.peak_cpu_percent.map_or(pct, |p| p.max(pct)));
        }
        load
    }

    fn sample(&mut self) -> HostLoad {
        let load = self.sampler.sample();
        self.record(load)
    }
}

/// Shared immutable resources passed into per-start monitoring.
struct MonitorContext<'a> {
    config: &'a CheckConfig,
    checkpoints: &'a [Duration],
    work_dir: &'a Path,
    basic_probe_cmd: &'a str,
    hmi_probe_cmd: &'a str,
    stop: &'a AtomicBool,
}

/// Why the main lifecycle polling loop exited.
enum LoopExit {
    Interrupted,
    BudgetExhausted,
    MachineEnded(End),
    PollError(io::Error),
    HoldReached,
    MaxStartsReached,
}

/// How [`ActiveStart::finish`] classifies the start's ending.
enum FinishMode<'a> {
    Transition,
    MachineEnd(&'a End),
    Fixed(StartEnding),
}

/// In-progress tracking state for the currently executing start of the machine.
struct ActiveStart {
    started_at: Instant,
    vuc_watch: VucWatch,
    next_checkpoint_idx: usize,
    final_attempts: u32,
    next_probe_at: Instant,
    next_host_sample_at: Instant,
    hold: HmiHoldTracker,
    record: StartRecord,
}

impl ActiveStart {
    fn begin(index: usize, kind: StartKind, machine: &Machine, host_load: HostLoad) -> Self {
        let now = Instant::now();
        let mut record = StartRecord::new(index, kind);
        record.record_host_load(host_load);
        log::info!("start #{index}: {} (QEMU pid {:?})", kind.label(), machine.pid());
        Self {
            started_at: now,
            vuc_watch: VucWatch::new(machine.endpoints().vuc),
            next_checkpoint_idx: 0,
            final_attempts: 0,
            next_probe_at: now + FIRST_PROBE_DELAY,
            next_host_sample_at: now + HOST_LOAD_INTERVAL,
            hold: HmiHoldTracker::default(),
            record,
        }
    }

    /// Runs checkpoint screenshots (production only), periodic guest shell probes (every start),
    /// and HMI hold verification (production only). Returns `true` only when a fresh production
    /// probe confirms `held >= config.hold` *and* the final touchscreen capture meets
    /// [`crate::hold::MIN_HMI_LIT_PERCENT`].
    fn step_monitoring(
        &mut self,
        machine: &mut Machine,
        ctx: &MonitorContext<'_>,
        remaining_budget: Duration,
    ) -> bool {
        let is_production = self.record.kind == StartKind::Production;

        if is_production {
            while !ctx.stop.load(Ordering::Relaxed)
                && self.next_checkpoint_idx < ctx.checkpoints.len()
                && self.started_at.elapsed() >= ctx.checkpoints[self.next_checkpoint_idx]
            {
                let cp = ctx.checkpoints[self.next_checkpoint_idx];
                let tag = format_checkpoint_tag(cp);
                log::info!(
                    "start #{}: capturing checkpoint screenshot at {tag}",
                    self.record.index
                );
                let shot = capture_checkpoint(
                    machine,
                    ctx.work_dir,
                    &ctx.config.output_dir,
                    self.record.index,
                    &tag,
                    self.started_at.elapsed(),
                );
                if let Some(metrics) = shot.touchscreen {
                    self.hold.record_screen(metrics, Instant::now());
                }
                self.record.screenshots.push(shot);
                self.next_checkpoint_idx += 1;
            }
        }

        if ctx.stop.load(Ordering::Relaxed) || Instant::now() < self.next_probe_at {
            return false;
        }
        self.next_probe_at = Instant::now() + PROBE_INTERVAL;
        let timeout = SHELL_PROBE_TIMEOUT.min(remaining_budget);
        if timeout.is_zero() {
            return false;
        }

        let probe_cmd = if is_production { ctx.hmi_probe_cmd } else { ctx.basic_probe_cmd };
        let shell_addr = machine.endpoints().shell;
        let output = match shell::run_command(shell_addr, probe_cmd, timeout, ctx.stop) {
            Ok(output) => output,
            Err(err) => {
                if is_production && self.hold.record_probe_failure() {
                    log::warn!(
                        "start #{}: consecutive guest shell probe failures ({err}); resetting HMI \
                         hold timer",
                        self.record.index
                    );
                } else {
                    log::debug!("start #{}: guest shell probe skipped ({err})", self.record.index);
                }
                return false;
            }
        };

        let now = Instant::now();
        let probe = parse_guest_probe(&output.stdout);
        let failed_count = probe.failed_units.len();
        if !is_production {
            self.record.record_probe(self.started_at.elapsed(), probe);
            log::debug!(
                "start #{} ({}): guest probe ok (failed units: {failed_count})",
                self.record.index,
                self.record.kind.label()
            );
            return false;
        }

        self.vuc_watch.poll();
        let vuc_user_on = self.vuc_watch.reached_user_on();
        if self.hold.needs_screen_check(&probe, vuc_user_on, now) {
            match probe_touchscreen(machine, ctx.work_dir) {
                Ok(metrics) => self.hold.record_screen(metrics, now),
                Err(err) => {
                    log::warn!("start #{}: touchscreen probe failed ({err})", self.record.index);
                    self.hold.record_screen_failure();
                }
            }
        }

        let update = self.hold.record_probe(&probe, vuc_user_on, ctx.config.hold, now);
        self.record.record_probe(self.started_at.elapsed(), probe);

        let result = match update {
            HoldUpdate::Up { held, hold_reached: true } => {
                self.final_attempts = self.final_attempts.saturating_add(1);
                let tag = if self.final_attempts == 1 {
                    "final".to_owned()
                } else {
                    format!("final-{}", self.final_attempts)
                };
                log::info!(
                    "start #{}: HMI stayed up for {} — verifying final screen ({tag})",
                    self.record.index,
                    format_duration(held)
                );
                let shot = capture_checkpoint(
                    machine,
                    ctx.work_dir,
                    &ctx.config.output_dir,
                    self.record.index,
                    &tag,
                    self.started_at.elapsed(),
                );
                let confirmed = self.hold.confirm_final_screen(shot.touchscreen, Instant::now());
                self.record.screenshots.push(shot);
                if !confirmed {
                    log::warn!(
                        "start #{}: final touchscreen check below HMI threshold or failed; \
                         resetting hold",
                        self.record.index
                    );
                }
                confirmed
            }
            HoldUpdate::Up { held, hold_reached: false } => {
                log::info!(
                    "start #{}: HMI up (held {} / {}, failed units: {failed_count})",
                    self.record.index,
                    format_duration(held),
                    format_duration(ctx.config.hold),
                );
                false
            }
            HoldUpdate::Reset { reason } => {
                log::warn!("start #{}: HMI hold reset ({reason})", self.record.index);
                false
            }
            HoldUpdate::NotReady => {
                log::info!(
                    "start #{}: HMI not ready yet (vuc_user_on={vuc_user_on}, failed units: \
                     {failed_count})",
                    self.record.index,
                );
                false
            }
        };
        self.record.max_hmi_hold = self.record.max_hmi_hold.max(self.hold.max_hold());
        result
    }

    /// Copies the start's serial and QEMU logs from the exact paths reported by `nac-emu` in
    /// [`EndedStart`] and finalises the [`StartRecord`].
    fn finish(
        mut self,
        output_dir: &Path,
        ended: &EndedStart,
        mode: FinishMode<'_>,
    ) -> StartRecord {
        let vuc_obs = self.vuc_watch.finish();
        if let Some(system) = ended.said.system {
            self.record.kind = StartKind::from_system(system);
        }

        let tag = format!("start-{:02}-{}", self.record.index, self.record.kind.label());
        let serial_rel = format!("logs/{tag}-serial.log");
        let qemu_rel = format!("logs/{tag}-qemu.log");

        match copy_capped(&ended.serial_log, &output_dir.join(&serial_rel), MAX_SAVED_SERIAL_BYTES)
        {
            Ok(true) => self.record.serial_log_rel = Some(serial_rel),
            Ok(false) => {}
            Err(err) => log::warn!("copying {}: {err}", ended.serial_log.display()),
        }
        match copy_capped(&ended.qemu_log, &output_dir.join(&qemu_rel), MAX_SAVED_QEMU_BYTES) {
            Ok(true) => self.record.qemu_log_rel = Some(qemu_rel),
            Ok(false) => {}
            Err(err) => log::warn!("copying {}: {err}", ended.qemu_log.display()),
        }

        self.record.duration = self.started_at.elapsed();
        self.record.max_hmi_hold = self.record.max_hmi_hold.max(self.hold.max_hold());
        let resets = watchdog_resets(vuc_obs.watchdog_resets, ended.said.vuc_reset);
        self.record.vuc_watchdog_resets = resets;
        self.record.vuc_watchdog_logged = vuc_obs.watchdog_logged;
        self.record.vuc_modes_reached = vuc_obs.modes_reached;
        self.record.ending = match mode {
            FinishMode::Transition => {
                classify_transition_ending(self.record.kind, &ended.said, resets)
            }
            FinishMode::MachineEnd(end) => {
                let (failure_reason, exit_detail) = match end {
                    End::Exited(status) => (None, status.to_string()),
                    End::Failed(reason) => (Some(reason.as_str()), reason.clone()),
                };
                classify_machine_end(
                    self.record.kind,
                    &ended.said,
                    resets,
                    failure_reason,
                    &exit_detail,
                )
            }
            FinishMode::Fixed(ending) => ending,
        };
        log::info!(
            "start #{} ({}) ended after {}: {}",
            self.record.index,
            self.record.kind.label(),
            format_duration(self.record.duration),
            self.record.ending.summary()
        );
        self.record
    }
}

// A reset can drop the link before the final notification arrives. The console
// confirms the same reset, so it only contributes when the link recorded none.
fn watchdog_resets(link_count: u32, announced: bool) -> u32 {
    link_count.max(u32::from(announced))
}

/// Runs the full lifecycle check described by `config` until the HMI holds for `config.hold`,
/// the time budget expires, the machine fails/exits, or `stop` is signalled.
pub fn run_check(config: &CheckConfig, stop: &AtomicBool) -> Result<CheckOutcome, Error> {
    validate_config(config)?;

    let logs_dir = config.output_dir.join("logs");
    let shots_dir = config.output_dir.join("screenshots");
    fs::create_dir_all(&logs_dir)
        .map_err(|source| Error::Io { what: format!("creating {}", logs_dir.display()), source })?;
    fs::create_dir_all(&shots_dir).map_err(|source| Error::Io {
        what: format!("creating {}", shots_dir.display()),
        source,
    })?;

    // Declared BEFORE `machine` so `machine` drops (stopping QEMU and releasing locks) first.
    let work_guard = match &config.keep_machine {
        Some(dir) => MachineDirGuard::keep(dir)?,
        None => {
            let work_parent = config.work_dir.as_deref().unwrap_or(&config.output_dir);
            MachineDirGuard::create(work_parent)?
        }
    };

    let mut host = HostTracker::new();
    let mut machine_config = relocate_machine_config(&config.machine, work_guard.path());
    if config.keep_machine.is_some() {
        machine_config.run_dir = work_guard.path().join("run");
    }
    let run_started = Instant::now();

    log::info!(
        "starting lifecycle check (budget {}, hold {}, watchdog {})",
        format_duration(config.budget),
        format_duration(config.hold),
        machine_config.vuc.watchdog
    );
    let mut machine = Machine::start(&machine_config, &config.backend, &nac_link::Stop::default())?;

    let mut checkpoints = config.checkpoints.clone();
    checkpoints.sort();
    checkpoints.dedup();

    let host_load_start = host.sample();
    let first_kind =
        StartKind::from_boot_mode(machine.boot_mode().unwrap_or(BootMode::FactoryLoad));
    let mut active = ActiveStart::begin(1, first_kind, &machine, host_load_start);
    let mut starts = Vec::new();
    let basic_probe_cmd = guest_probe_command(false);
    let hmi_probe_cmd = guest_probe_command(true);
    let monitor_ctx = MonitorContext {
        config,
        checkpoints: &checkpoints,
        work_dir: work_guard.path(),
        basic_probe_cmd: &basic_probe_cmd,
        hmi_probe_cmd: &hmi_probe_cmd,
        stop,
    };

    let (active, exit) = loop {
        if stop.load(Ordering::Relaxed) {
            log::warn!("interrupted: stopping emulator and writing partial report");
            break (Some(active), LoopExit::Interrupted);
        }

        if run_started.elapsed() >= config.budget {
            log::warn!("time budget {} spent", format_duration(config.budget));
            if active.record.kind == StartKind::Production {
                let shot = capture_checkpoint(
                    &mut machine,
                    work_guard.path(),
                    &config.output_dir,
                    active.record.index,
                    "budget-end",
                    active.started_at.elapsed(),
                );
                active.record.screenshots.push(shot);
            }
            break (Some(active), LoopExit::BudgetExhausted);
        }

        active.vuc_watch.poll();

        if Instant::now() >= active.next_host_sample_at {
            active.next_host_sample_at = Instant::now() + HOST_LOAD_INTERVAL;
            active.record.record_host_load(host.sample());
        }

        match machine.poll() {
            Ok(Some(end)) => break (Some(active), LoopExit::MachineEnded(end)),
            Ok(None) => {
                if let Some(ended) = machine.take_ended_start() {
                    let prev_index = active.record.index;
                    starts.push(active.finish(&config.output_dir, &ended, FinishMode::Transition));
                    if starts.len() >= MAX_STARTS {
                        log::warn!("reached maximum of {MAX_STARTS} starts; stopping check");
                        break (None, LoopExit::MaxStartsReached);
                    }
                    let next_kind =
                        StartKind::from_boot_mode(machine.boot_mode().unwrap_or(BootMode::Normal));
                    let host_load = host.sample();
                    active = ActiveStart::begin(prev_index + 1, next_kind, &machine, host_load);
                    continue;
                }
            }
            Err(err) => break (Some(active), LoopExit::PollError(err)),
        }

        if let Some(system) = machine.system() {
            active.record.kind = StartKind::from_system(system);
        }
        let remaining = config.budget.saturating_sub(run_started.elapsed());
        if active.step_monitoring(&mut machine, &monitor_ctx, remaining) {
            break (Some(active), LoopExit::HoldReached);
        }

        thread::sleep(POLL_INTERVAL);
    };

    let interrupted = matches!(exit, LoopExit::Interrupted);
    let _ = machine.stop();
    if let Some(active) = active {
        let ended = machine.take_ended_start().unwrap_or_else(|| EndedStart {
            said: Said::default(),
            serial_log: machine.endpoints().serial_log.clone(),
            qemu_log: machine.qemu_log().to_path_buf(),
        });
        let finish_mode = match &exit {
            LoopExit::Interrupted => FinishMode::Fixed(StartEnding::Interrupted),
            LoopExit::BudgetExhausted => FinishMode::Fixed(StartEnding::BudgetExhausted),
            LoopExit::HoldReached => FinishMode::Fixed(StartEnding::HoldReached),
            LoopExit::MachineEnded(end) => FinishMode::MachineEnd(end),
            LoopExit::PollError(err) => {
                FinishMode::Fixed(StartEnding::Failed(format!("polling QEMU: {err}")))
            }
            LoopExit::MaxStartsReached => FinishMode::Fixed(StartEnding::BudgetExhausted),
        };
        starts.push(active.finish(&config.output_dir, &ended, finish_mode));
    }

    // Drop `machine` before `work_guard` removes the temp directory.
    drop(machine);
    drop(work_guard);

    let host_load_end = host.sample();
    let watchdog = machine_config.vuc.watchdog;
    let verdict = evaluate_verdict(&starts, watchdog, config.hold, interrupted);
    let report = LifecycleReport {
        watchdog,
        budget: config.budget,
        hold_target: config.hold,
        checkpoints,
        elapsed: run_started.elapsed(),
        host_load_start,
        host_load_end,
        peak_qemu_processes: host.peak_qemu_processes,
        peak_host_cpu_percent: host.peak_cpu_percent,
        starts,
        verdict,
    };

    let report_path = config.output_dir.join("report.md");
    let markdown = render_markdown(&report);
    fs::write(&report_path, markdown).map_err(|source| Error::Io {
        what: format!("writing {}", report_path.display()),
        source,
    })?;
    Ok(CheckOutcome { report, report_path })
}

/// Copies up to `max_bytes` from `src` to `dst`. Returns `Ok(true)` if `src` existed and was
/// non-empty, `Ok(false)` if `src` did not exist or was empty.
fn copy_capped(src: &Path, dst: &Path, max_bytes: u64) -> io::Result<bool> {
    let file = match File::open(src) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut dst_file = File::create(dst)?;
    let copied = io::copy(&mut file.take(max_bytes), &mut dst_file)?;
    Ok(copied > 0)
}

fn validate_config(config: &CheckConfig) -> Result<(), Error> {
    if config.budget.is_zero() {
        return Err(Error::Config("time budget must be greater than zero".into()));
    }
    if config.hold.is_zero() {
        return Err(Error::Config("HMI hold duration must be greater than zero".into()));
    }
    if config.hold > config.budget {
        return Err(Error::Config(format!(
            "HMI hold duration ({}) exceeds time budget ({})",
            format_duration(config.hold),
            format_duration(config.budget)
        )));
    }
    let m = &config.machine;
    if !(1..=MAX_CPUS).contains(&m.cpus) {
        return Err(Error::Config(format!("{} CPUs: must be between 1 and {MAX_CPUS}", m.cpus)));
    }
    if m.memory_mib == 0 {
        return Err(Error::Config("memory must be greater than zero".into()));
    }
    for (label, path) in [
        ("kernel", &m.kernel),
        ("init", &m.init),
        ("qemu-arm", &m.qemu_arm),
        ("rootfs", &m.rootfs),
        ("tsw", &m.update.test_software),
        ("update-system", &m.update.system),
        ("medium", &m.update.medium),
        ("resources", &m.update.resources),
    ] {
        if !path.is_file() {
            return Err(Error::Config(format!("missing {label} file: {}", path.display())));
        }
    }
    if let Some(maps) = &m.emmc.maps
        && !maps.is_file()
    {
        return Err(Error::Config(format!("missing maps file: {}", maps.display())));
    }
    Ok(())
}

/// Clones `base` into a fresh headless machine rooted at `machine_dir`.
///
/// Overwrites the machine's mutable/per-instance fields (`nand`, `device_key`, `emmc.image`,
/// `run_dir`, `ports`, `boot_mode`, `share`, `sound`, `paused`) so `nac-check` always boots an
/// isolated fresh unit even when callers pass an unplaced or pre-populated [`MachineConfig`].
fn relocate_machine_config(base: &MachineConfig, machine_dir: &Path) -> MachineConfig {
    let mut mc = base.clone();
    mc.nand = machine_dir.join("nand.img");
    mc.device_key = machine_dir.join("device-key.bin");
    mc.emmc.image = machine_dir.join("emmc.img");
    mc.run_dir = machine_dir.to_path_buf();
    mc.ports = None;
    mc.boot_mode = None;
    mc.share = None;
    mc.sound = Sound::Silent;
    mc.paused = false;
    mc
}

/// Captures a QMP screendump, splits it into touchscreen and cluster PNGs under
/// `<output_dir>/screenshots/`, and removes the temporary combined dump.
fn capture_checkpoint(
    machine: &mut Machine,
    work_dir: &Path,
    output_dir: &Path,
    start_index: usize,
    tag: &str,
    elapsed: Duration,
) -> ScreenshotCapture {
    let raw_path = work_dir.join(format!("screendump-{start_index:02}-{tag}.png"));
    let result = (|| -> Result<ScreenshotCapture, String> {
        machine.screenshot(&raw_path).map_err(|err| format!("QMP screendump: {err}"))?;
        let bytes = fs::read(&raw_path).map_err(|err| format!("reading screendump: {err}"))?;
        let split = split_display_png(&bytes)?;
        let touch_rel = format!("screenshots/start-{start_index:02}-{tag}-touchscreen.png");
        fs::write(output_dir.join(&touch_rel), &split.touchscreen_png)
            .map_err(|err| format!("writing touchscreen PNG: {err}"))?;
        let cluster_rel = match &split.cluster_png {
            Some(png_bytes) => {
                let rel = format!("screenshots/start-{start_index:02}-{tag}-cluster.png");
                fs::write(output_dir.join(&rel), png_bytes)
                    .map_err(|err| format!("writing cluster PNG: {err}"))?;
                Some(rel)
            }
            None => None,
        };
        Ok(ScreenshotCapture {
            label: tag.to_owned(),
            elapsed,
            touchscreen_path: Some(touch_rel),
            touchscreen: Some(split.touchscreen),
            cluster_path: cluster_rel,
            cluster: split.cluster,
            error: None,
        })
    })();
    let _ = fs::remove_file(&raw_path);
    match result {
        Ok(capture) => capture,
        Err(err) => {
            log::warn!("checkpoint screenshot {tag} failed: {err}");
            ScreenshotCapture {
                label: tag.to_owned(),
                elapsed,
                touchscreen_path: None,
                touchscreen: None,
                cluster_path: None,
                cluster: None,
                error: Some(err),
            }
        }
    }
}

/// Performs a lightweight display check without re-encoding or keeping a PNG on disk.
fn probe_touchscreen(machine: &mut Machine, work_dir: &Path) -> Result<ScreenMetrics, String> {
    let raw_path = work_dir.join("probe-screen.png");
    let result = (|| -> Result<ScreenMetrics, String> {
        machine.screenshot(&raw_path).map_err(|err| format!("QMP screendump: {err}"))?;
        let bytes = fs::read(&raw_path).map_err(|err| format!("reading screendump: {err}"))?;
        measure_touchscreen_png(&bytes)
    })();
    let _ = fs::remove_file(&raw_path);
    result
}

#[cfg(test)]
mod tests {
    use nac_emu::{QemuBackend, Update};

    use super::*;

    fn temp_config(dir: &Path) -> CheckConfig {
        fs::create_dir_all(dir).unwrap();
        for name in [
            "bzImage",
            "nac-init",
            "qemu-arm",
            "rootfs.fsn",
            "tsw.fsn",
            "update.tar",
            "medium.img",
            "rct.tar.gz",
        ] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        let update = Update {
            test_software: dir.join("tsw.fsn"),
            system: dir.join("update.tar"),
            medium: dir.join("medium.img"),
            resources: dir.join("rct.tar.gz"),
        };
        let machine = MachineConfig::new(
            dir.join("bzImage"),
            dir.join("nac-init"),
            dir.join("qemu-arm"),
            dir.join("rootfs.fsn"),
            dir.join("nand.img"),
            update,
            dir,
        );
        let backend = QemuBackend::new("qemu-system-x86_64");
        CheckConfig::new(machine, backend, dir.join("out"))
    }

    #[test]
    fn the_console_only_supplies_a_missing_watchdog_reset() {
        assert_eq!(watchdog_resets(0, false), 0);
        assert_eq!(watchdog_resets(0, true), 1);
        assert_eq!(watchdog_resets(1, true), 1);
        assert_eq!(watchdog_resets(2, true), 2);
    }

    #[test]
    fn validates_budget_hold_resources_and_optional_maps() {
        let dir = std::env::temp_dir().join(format!("nac-check-cfg-{}", std::process::id()));
        let base = temp_config(&dir);
        assert!(validate_config(&base).is_ok());

        let mut hold_gt_budget = base.clone();
        hold_gt_budget.budget = Duration::from_secs(60);
        hold_gt_budget.hold = Duration::from_secs(120);
        assert!(validate_config(&hold_gt_budget).is_err());

        let mut bad_cpus = base.clone();
        bad_cpus.machine.cpus = 0;
        assert!(validate_config(&bad_cpus).is_err());
        bad_cpus.machine.cpus = MAX_CPUS + 1;
        assert!(validate_config(&bad_cpus).is_err());

        let mut bad_mem = base.clone();
        bad_mem.machine.memory_mib = 0;
        assert!(validate_config(&bad_mem).is_err());

        let mut missing_qemu_arm = base.clone();
        missing_qemu_arm.machine.qemu_arm = dir.join("missing-qemu-arm");
        assert!(validate_config(&missing_qemu_arm).is_err());

        let mut missing_maps = base.clone();
        missing_maps.machine.emmc.maps = Some(dir.join("missing-maps.img"));
        assert!(validate_config(&missing_maps).is_err());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn relocate_machine_config_enforces_fresh_headless_invariants() {
        let dir = std::env::temp_dir().join(format!("nac-check-reloc-{}", std::process::id()));
        let mut base = temp_config(&dir).machine;
        base.boot_mode = Some(BootMode::Normal);
        base.share = Some(PathBuf::from("."));
        base.sound = Sound::Host;
        base.paused = true;

        let fresh = dir.join("fresh");
        let relocated = relocate_machine_config(&base, &fresh);
        assert_eq!(relocated.boot_mode, None);
        assert_eq!(relocated.share, None);
        assert_eq!(relocated.sound, Sound::Silent);
        assert!(!relocated.paused);
        assert_eq!(relocated.ports, None);
        assert_eq!(relocated.run_dir, fresh);
        assert_eq!(relocated.nand, fresh.join("nand.img"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_capped_truncates_at_limit_and_skips_missing_or_empty_files() {
        let dir = std::env::temp_dir().join(format!("nac-check-copy-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.log");
        let dst = dir.join("dst.log");
        assert!(!copy_capped(&src, &dst, 100).unwrap(), "missing file");
        fs::write(&src, b"").unwrap();
        assert!(!copy_capped(&src, &dst, 100).unwrap(), "empty file");
        fs::write(&src, b"0123456789abcdef").unwrap();
        assert!(copy_capped(&src, &dst, 10).unwrap());
        assert_eq!(fs::read(&dst).unwrap(), b"0123456789");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn host_tracker_keeps_peak_processes_and_cpu() {
        let mut tracker = HostTracker::new();
        tracker.record(HostLoad { qemu_processes: 1, logical_cpus: 16, cpu_percent: Some(20.0) });
        tracker.record(HostLoad { qemu_processes: 3, logical_cpus: 16, cpu_percent: Some(85.5) });
        tracker.record(HostLoad { qemu_processes: 2, logical_cpus: 16, cpu_percent: Some(40.0) });
        assert_eq!(tracker.peak_qemu_processes, 3);
        assert_eq!(tracker.peak_cpu_percent, Some(85.5));
    }
}
