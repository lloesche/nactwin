//! Running emulated unit handle: lifecycle, guest commands, file uploads, touchscreen taps,
//! dual-screen screenshots, simulated car controls, and abrupt power loss + reboot.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nac_emu::qmp::Qmp;
use nac_emu::screenshot::split_display_png;
use nac_emu::shell::{ShellError, ShellOutput, put_file, run_command};
use nac_emu::{Endpoints, Gpu, Machine, MachineConfig, QemuBackend, Watchdog};
use nac_link::deadline::{Deadline, Stop};
use nac_lvds::host::TouchLink;
use nac_lvds::panel::{Finger, OUTPUT_HEIGHT, OUTPUT_WIDTH};
use nac_vuc::can::DriveButton;

use crate::Error;
use crate::base::{BaseLock, PreparedBase, resolve_base_dir};
use crate::car::{AidResponse, Car, CarSession, PositionFeeder, SharedCar};
use crate::picture::Picture;
use crate::slots::{UnitSlot, configured_max_units, slot_root_beside};

/// Default time allowed for a prepared unit to boot to `operational` and answer on `hvc0`.
pub const DEFAULT_BOOT_TIMEOUT: Duration = Duration::from_secs(180);
/// Default time to wait for a free concurrency slot before failing.
pub const DEFAULT_SLOT_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Hold time for a touchscreen tap (`down` -> sleep -> `up`).
const TAP_HOLD: Duration = Duration::from_millis(80);
/// Maximum time `tap` waits for `TouchLink` to finish greeting `nac-lvdsd`.
const TOUCH_READY_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout for a QMP `screendump` command.
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(10);
/// Polling interval for [`TestUnit::wait_for_picture`].
const PICTURE_POLL_INTERVAL: Duration = Duration::from_millis(400);
/// Polling interval for the background [`Machine`] lifecycle thread.
const MACHINE_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Maximum number of trailing lines included from `serial.log` / `qemu.log` on failure.
const FAILURE_LOG_LINES: usize = 30;

static SHOT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Which of the head unit's two LVDS displays to capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// LVDS1: 800×480 main touchscreen.
    Touch,
    /// LVDS2: 800×480 panoramic instrument-cluster feed.
    Cluster,
}

/// Configuration overrides for [`TestUnit::start_with`].
#[derive(Clone, Debug)]
pub struct Options {
    /// Override for the prepared base machine directory (defaults to `$NACTWIN_TEST_MACHINE`).
    pub base_dir: Option<PathBuf>,
    /// Optional override for the firmware files directory (normally inside `base_dir/firmware/`).
    pub firmware_dir: Option<PathBuf>,
    /// Optional override for the runtime directory (normally inside `base_dir/runtime/`).
    pub runtime_dir: Option<PathBuf>,
    /// VUC watchdog mode (defaults to [`Watchdog::Log`] so host load during parallel tests does
    /// not trigger spurious resets).
    pub watchdog: Watchdog,
    /// How the unit draws (defaults to [`Gpu::Software`], which works on every computer). Films and
    /// animations need the computer's graphics card: in software they reach about one picture a
    /// second.
    pub gpu: Gpu,
    /// Maximum time to wait for boot readiness on start and reboot.
    pub boot_timeout: Duration,
    /// Maximum time to wait for a free concurrency slot.
    pub slot_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            base_dir: None,
            firmware_dir: None,
            runtime_dir: None,
            watchdog: Watchdog::Log,
            gpu: Gpu::Software,
            boot_timeout: DEFAULT_BOOT_TIMEOUT,
            slot_timeout: DEFAULT_SLOT_TIMEOUT,
        }
    }
}

/// Owns the background [`Machine`] polling thread; dropping it signals an immediate QEMU kill
/// and joins the thread even if a later setup step fails or panics.
struct PollerGuard {
    stop: Stop,
    wake: Arc<(Mutex<bool>, Condvar)>,
    exited: Arc<AtomicBool>,
    end_reason: Arc<Mutex<Option<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl PollerGuard {
    fn spawn(machine: Machine) -> Result<Self, Error> {
        let stop = machine.stop_handle();
        let poller_stop = stop.clone();
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let poller_wake = Arc::clone(&wake);
        let exited = Arc::new(AtomicBool::new(false));
        let poller_exited = Arc::clone(&exited);
        let end_reason = Arc::new(Mutex::new(None));
        let poller_reason = Arc::clone(&end_reason);

        let handle = thread::Builder::new()
            .name("nac-testbed-emu".into())
            .spawn(move || {
                poll_machine_loop(machine, poller_stop, poller_wake, poller_exited, poller_reason)
            })
            .map_err(|source| Error::Io { what: "spawning machine poll thread".into(), source })?;

        Ok(Self { stop, wake, exited, end_reason, handle: Some(handle) })
    }

    fn end_reason(&self) -> Option<String> {
        self.end_reason.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn kill_now(&mut self) {
        self.stop.stop();
        {
            let mut stopped = self.wake.0.lock().unwrap_or_else(|e| e.into_inner());
            *stopped = true;
            self.wake.1.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PollerGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

/// Active QEMU instance + host link workers for one boot of a [`TestUnit`].
struct Running {
    endpoints: Endpoints,
    poller: PollerGuard,
    car: CarSession,
    position: PositionFeeder,
    touch: TouchLink,
}

impl Running {
    fn spawn(
        config: &MachineConfig,
        backend: &QemuBackend,
        shared_car: &Arc<(Mutex<SharedCar>, Condvar)>,
    ) -> Result<Self, Error> {
        let cancel = Stop::default();
        let machine = Machine::start(config, backend, &cancel)?;
        let endpoints = machine.endpoints().clone();
        // `PollerGuard` kills QEMU and joins the thread on drop if `CarSession::spawn` fails.
        let poller = PollerGuard::spawn(machine)?;
        let car = CarSession::spawn(endpoints.vuc, Arc::clone(shared_car))
            .map_err(|source| Error::Io { what: "spawning VUC worker thread".into(), source })?;
        let position = PositionFeeder::spawn(endpoints.position, Arc::clone(shared_car)).map_err(
            |source| Error::Io { what: "spawning position feeder thread".into(), source },
        )?;
        let touch = TouchLink::spawn(endpoints.touch, || {});

        Ok(Self { endpoints, poller, car, position, touch })
    }

    /// Abruptly kills QEMU immediately (before tearing down host links so the guest has zero
    /// extra time to flush dirty pages) and joins all worker threads.
    fn kill(mut self) {
        self.poller.kill_now();
        self.car.stop();
        self.position.stop();
        drop(self.touch);
    }
}

fn poll_machine_loop(
    mut machine: Machine,
    stop: Stop,
    wake: Arc<(Mutex<bool>, Condvar)>,
    exited: Arc<AtomicBool>,
    end_reason: Arc<Mutex<Option<String>>>,
) {
    while !stop.is_stopped() {
        match machine.poll() {
            Ok(Some(end)) => {
                *end_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(end.to_string());
                break;
            }
            Err(err) => {
                *end_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("polling QEMU: {err}"));
                break;
            }
            Ok(None) => {
                let guard = wake.0.lock().unwrap_or_else(|e| e.into_inner());
                if *guard {
                    break;
                }
                let _ = wake.1.wait_timeout(guard, MACHINE_POLL_INTERVAL);
            }
        }
    }
    // Always hard-kill on stop so `cut_power` and `Drop` never flush guest page cache or hang.
    let _ = machine.kill();
    exited.store(true, Ordering::Release);
}

/// A headless emulated NAC head unit running on a throwaway QCOW2 overlay of a prepared base
/// machine.
///
/// Dropping a `TestUnit` always kills QEMU, joins all worker threads, removes the throwaway
/// overlays, releases the slot lock, and releases the shared base lock — even when the test panics.
pub struct TestUnit {
    config: MachineConfig,
    backend: QemuBackend,
    boot_timeout: Duration,
    shared_car: Arc<(Mutex<SharedCar>, Condvar)>,
    running: Option<Running>,
    // Field drop order matters: `Drop::drop` kills QEMU and clears overlays inside `slot` before
    // `slot` unlocks `slot-N.lock` and `_base_lock` releases the shared base lock.
    slot: UnitSlot,
    _base_lock: BaseLock,
}

impl TestUnit {
    /// Starts a headless unit using `$NACTWIN_TEST_MACHINE`. Fails with [`Error::MissingBase`]
    /// if the environment variable is unset or the prepared machine is incomplete.
    pub fn start() -> Result<Self, Error> {
        Self::start_with(Options::default())
    }

    /// Starts a headless unit with custom [`Options`].
    pub fn start_with(options: Options) -> Result<Self, Error> {
        let base_dir = resolve_base_dir(options.base_dir.as_deref())?;
        let (base, base_lock) = PreparedBase::load(
            &base_dir,
            options.firmware_dir.as_deref(),
            options.runtime_dir.as_deref(),
        )?;

        let max_units = configured_max_units()?;
        let slot_root = slot_root_beside(&base.base_dir);
        let slot = UnitSlot::acquire(&slot_root, max_units, options.slot_timeout)?;
        let config = base.stage(slot.dir(), options.watchdog, options.gpu)?;
        let shared_car = Arc::new((Mutex::new(SharedCar::default()), Condvar::new()));

        let mut unit = Self {
            config,
            backend: base.backend,
            boot_timeout: options.boot_timeout,
            shared_car,
            running: None,
            slot,
            _base_lock: base_lock,
        };
        unit.boot_current()?;
        Ok(unit)
    }

    /// Boots QEMU against the current overlay storage and waits until the unit is ready (`hvc0`
    /// root shell answering and VUC reporting `operational`).
    fn boot_current(&mut self) -> Result<(), Error> {
        let running = match Running::spawn(&self.config, &self.backend, &self.shared_car) {
            Ok(running) => running,
            Err(err) => return Err(self.boot_failed(err.to_string())),
        };
        let deadline = Instant::now() + self.boot_timeout;
        let shell_addr = running.endpoints.shell;
        let exited = Arc::clone(&running.poller.exited);
        let vuc_ready = running.car.wait_ready(deadline, &exited);
        self.running = Some(running);

        if exited.load(Ordering::Acquire) {
            let reason = self
                .running
                .as_ref()
                .and_then(|r| r.poller.end_reason())
                .unwrap_or_else(|| "QEMU exited before the unit finished booting".into());
            return Err(self.boot_failed(reason));
        }
        if !vuc_ready {
            return Err(self.boot_failed(format!(
                "unit did not reach operational within {:?}",
                self.boot_timeout
            )));
        }

        // Confirm the guest root shell on hvc0 is responsive before handing control to the test.
        loop {
            if exited.load(Ordering::Acquire) {
                let reason = self
                    .running
                    .as_ref()
                    .and_then(|r| r.poller.end_reason())
                    .unwrap_or_else(|| "QEMU exited while waiting for guest shell".into());
                return Err(self.boot_failed(reason));
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(self.boot_failed(format!(
                    "guest shell did not answer within {:?}",
                    self.boot_timeout
                )));
            };
            let probe = left.min(Duration::from_secs(10));
            if let Ok(out) = run_command(shell_addr, "true", probe, &exited)
                && out.exit_code == 0
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Captures the trailing lines of `serial.log` and `qemu.log` before `Drop` clears the slot.
    fn boot_failed(&self, reason: String) -> Error {
        let serial_tail = read_log_tail(&self.config.run_dir.join("serial.log"));
        let qemu_tail = read_log_tail(&self.config.run_dir.join("qemu.log"));
        Error::BootFailed { reason, serial_tail, qemu_tail }
    }

    /// Builds [`Error::UnitEnded`] with QEMU's exit reason and log tails when the unit stops
    /// unexpectedly in the middle of a test.
    fn unit_ended(&self, running: &Running) -> Error {
        let reason =
            running.poller.end_reason().unwrap_or_else(|| "QEMU exited unexpectedly".into());
        let serial_tail = read_log_tail(&self.config.run_dir.join("serial.log"));
        let qemu_tail = read_log_tail(&self.config.run_dir.join("qemu.log"));
        Error::UnitEnded { reason, serial_tail, qemu_tail }
    }

    /// Runs `command` in the guest root shell (`hvc0`) and returns its stdout and exit code within
    /// `timeout`.
    pub fn exec(&self, command: &str, timeout: Duration) -> Result<ShellOutput, Error> {
        let running = self.running_live()?;
        match run_command(running.endpoints.shell, command, timeout, &running.poller.exited) {
            Ok(out) => Ok(out),
            Err(ShellError::Cancelled | ShellError::Closed)
                if running.poller.exited.load(Ordering::Acquire) =>
            {
                Err(self.unit_ended(running))
            }
            Err(err) => Err(Error::Shell(err)),
        }
    }

    /// Copies raw bytes into `guest_path` on the unit with POSIX permissions `mode` (e.g.
    /// `0o755`), creating parent directories and renaming atomically into place.
    pub fn put_bytes(
        &self,
        data: &[u8],
        guest_path: &str,
        mode: u32,
        timeout: Duration,
    ) -> Result<(), Error> {
        let running = self.running_live()?;
        match put_file(
            running.endpoints.shell,
            data,
            guest_path,
            mode,
            timeout,
            &running.poller.exited,
        ) {
            Ok(()) => Ok(()),
            Err(ShellError::Cancelled | ShellError::Closed)
                if running.poller.exited.load(Ordering::Acquire) =>
            {
                Err(self.unit_ended(running))
            }
            Err(err) => Err(Error::Shell(err)),
        }
    }

    /// Copies a host file at `local_path` into `guest_path` on the unit with POSIX permissions
    /// `mode` (e.g. `0o755`).
    pub fn put_file(
        &self,
        local_path: &Path,
        guest_path: &str,
        mode: u32,
        timeout: Duration,
    ) -> Result<(), Error> {
        let data = fs::read(local_path).map_err(|source| Error::Io {
            what: format!("reading host file {}", local_path.display()),
            source,
        })?;
        self.put_bytes(&data, guest_path, mode, timeout)
    }

    /// Repeatedly evaluates `condition` until it returns `Ok(Some(value))`, returns an error, or
    /// `timeout` elapses.
    pub fn wait_until<T>(
        &self,
        timeout: Duration,
        poll_interval: Duration,
        mut condition: impl FnMut(&Self) -> Result<Option<T>, Error>,
    ) -> Result<T, Error> {
        let deadline = Instant::now() + timeout;
        let sleep = poll_interval.max(Duration::from_millis(20));
        loop {
            if let Some(value) = condition(self)? {
                return Ok(value);
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(Error::ConditionTimeout(timeout));
            };
            thread::sleep(sleep.min(left));
        }
    }

    /// Updates the simulated car's state (ignition, speed, RPM, gear, handbrake, driving
    /// telemetry, driving-aid lamps) and immediately sends the updated state to the unit.
    pub fn set_car(&self, mutate: impl FnOnce(&mut Car<'_>)) -> Result<(), Error> {
        self.running_live()?.car.set_car(mutate);
        Ok(())
    }

    /// Configures how the simulated car answers presses of `button` from the head unit
    /// (`Normal`, `Late(Duration)`, `Never`, or `Fault`).
    pub fn answer(&self, button: DriveButton, response: AidResponse) -> Result<(), Error> {
        self.running_live()?.car.answer(button, response);
        Ok(())
    }

    /// Taps the 800×480 touchscreen (`LVDS1`) at pixel coordinates `(x, y)`.
    ///
    /// Waits briefly if the touch link is still completing its greeting; returns
    /// [`Error::TouchNotReady`] if the link never becomes ready instead of dropping the tap.
    pub fn tap(&self, x: u16, y: u16) -> Result<(), Error> {
        if x >= OUTPUT_WIDTH || y >= OUTPUT_HEIGHT {
            return Err(Error::Config(format!(
                "touch coordinates ({x}, {y}) out of {OUTPUT_WIDTH}x{OUTPUT_HEIGHT} bounds"
            )));
        }
        let running = self.running_live()?;
        let deadline = Instant::now() + TOUCH_READY_TIMEOUT;
        while !running.touch.is_ready() {
            if running.poller.exited.load(Ordering::Acquire) {
                return Err(self.unit_ended(running));
            }
            if Instant::now() >= deadline {
                return Err(Error::TouchNotReady);
            }
            thread::sleep(Duration::from_millis(50));
        }
        running.touch.touch(vec![Finger { slot: 0, x, y }]);
        thread::sleep(TAP_HOLD);
        running.touch.touch(Vec::new());
        Ok(())
    }

    /// Captures a PNG screenshot of either the touchscreen ([`Screen::Touch`]) or the instrument
    /// cluster feed ([`Screen::Cluster`]) via QMP.
    pub fn screenshot(&self, screen: Screen) -> Result<Vec<u8>, Error> {
        let running = self.running_live()?;
        let qmp_addr = running.endpoints.qmp;
        let seq = SHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let raw_path = self.slot.dir().join(format!("shot-{seq}.png"));
        let abs_path = std::path::absolute(&raw_path).map_err(|source| Error::Io {
            what: format!("resolving {}", raw_path.display()),
            source,
        })?;

        let result = (|| -> Result<Vec<u8>, Error> {
            let deadline = Deadline::after(SCREENSHOT_TIMEOUT);
            let mut qmp = Qmp::connect(qmp_addr, deadline)?;
            qmp.screendump(&abs_path.to_string_lossy(), deadline)?;
            let raw = fs::read(&abs_path).map_err(|source| Error::Io {
                what: format!("reading screendump {}", abs_path.display()),
                source,
            })?;
            let split = split_display_png(&raw).map_err(Error::Screenshot)?;
            match screen {
                Screen::Touch => Ok(split.touchscreen_png),
                Screen::Cluster => split
                    .cluster_png
                    .ok_or_else(|| Error::Screenshot("display frame has no cluster half".into())),
            }
        })();
        let _ = fs::remove_file(&raw_path);
        match result {
            Ok(png) => Ok(png),
            Err(_) if running.poller.exited.load(Ordering::Acquire) => {
                Err(self.unit_ended(running))
            }
            Err(err) => Err(err),
        }
    }

    /// Polls `screen` via [`TestUnit::screenshot`] until `predicate` returns `true` for the
    /// decoded [`Picture`], or `timeout` elapses.
    pub fn wait_for_picture(
        &self,
        screen: Screen,
        timeout: Duration,
        mut predicate: impl FnMut(&Picture) -> bool,
    ) -> Result<Picture, Error> {
        self.wait_until(timeout, PICTURE_POLL_INTERVAL, |unit| {
            let png = unit.screenshot(screen)?;
            let picture = Picture::from_png(png).map_err(Error::Screenshot)?;
            Ok(predicate(&picture).then_some(picture))
        })
    }

    /// Cuts the unit's 12 V power immediately: kills QEMU without syncing guest filesystems or
    /// running a clean shutdown. All writes already flushed to the QCOW2 overlays remain on disk;
    /// unflushed guest page-cache writes are lost. An eMMC that loses data it has already
    /// confirmed written is not covered by this emulation.
    ///
    /// Call [`reboot`](Self::reboot) afterwards to power the unit back on against the same storage.
    pub fn cut_power(&mut self) -> Result<(), Error> {
        if let Some(running) = self.running.take() {
            running.kill();
        }
        Ok(())
    }

    /// Boots the unit again on the exact same throwaway storage (`emmc.qcow2` and `nand.qcow2`).
    /// If the unit is still running, power is cut first.
    pub fn reboot(&mut self) -> Result<(), Error> {
        self.cut_power()?;
        self.boot_current()
    }

    /// Path to this slot's throwaway working directory (QCOW2 overlays, `run/serial.log`,
    /// `run/qemu.log`), cleared automatically when this [`TestUnit`] is dropped.
    pub fn work_dir(&self) -> &Path {
        self.slot.dir()
    }

    /// Returns the running handle, failing with [`Error::PoweredOff`] after [`cut_power`] or
    /// [`Error::UnitEnded`] if QEMU exited unexpectedly mid-test.
    fn running_live(&self) -> Result<&Running, Error> {
        let running = self.running.as_ref().ok_or(Error::PoweredOff)?;
        if running.poller.exited.load(Ordering::Acquire) {
            return Err(self.unit_ended(running));
        }
        Ok(running)
    }
}

impl Drop for TestUnit {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            running.kill();
        }
        self.slot.cleanup_dir();
    }
}

fn read_log_tail(path: &Path) -> String {
    let Ok(bytes) = fs::read(path) else { return String::new() };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(FAILURE_LOG_LINES);
    lines[start..].join("\n")
}
