//! Machines run by QEMU through `nac-emu`.
//!
//! The emulator's runtime — QEMU, the guest kernel, the initramfs init (`nac-init`) and the
//! guest components shipped into the firmware — lives in one folder, see [`Runtime`]. The
//! machine keeps its emulated NAND and eMMC in a folder of its own, so the unit's state
//! (installed firmware, settings, persistence) survives restarts, and a firmware update is
//! installed onto the same unit.

use std::fs::File;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nac_emu::{GuestFile, MachineConfig, QEMU_PROGRAM, QemuBackend, Sound, Update};
use nac_image::boot::{DIRANA_DAEMON_PATH, GNSS_DAEMON_PATH, LVDS_DAEMON_PATH, VUC_DAEMON_PATH};
use nac_link::{Deadline, Stop, Traffic};
use nac_mfi::host::{Chip, ChipLink};
use nac_mfi::software::SoftwareChip;
use nac_vuc::config::VucConfig;
use nac_vuc::host::{Shutdown, SupplyFail};
use nac_vuc::power::{FAST_SHUTDOWN_TIMEOUT, MODE_ACK_TIMEOUT, NORMAL_SHUTDOWN_TIMEOUT};

use super::{
    Endpoints, Launcher, Machine, MachineError, MachineState, ShutdownMode, Stage, embedded,
};
use crate::car::{BroadcastSource, Car, CarLinks, CarSettings};
use crate::carplay::{IdentityStore, Stored};
use crate::error_chain;
use crate::firmware::BootImage;
use crate::settings::EffectiveSettings;
use nac_image::factory::CodingReport;
use nac_image::update::System;

/// The environment variable naming the runtime folder, for development runs.
pub const RUNTIME_ENV: &str = "NACTWIN_RUNTIME";

/// Subdirectory inside a machine folder that holds the emulator's per-run logs and runtime files.
pub const RUN_DIR: &str = "run";

/// Where QEMU, the guest kernel and the guest components are.
///
/// The folder holds `kernel`, `nac-init`, `qemu-arm`, `payload/` (files for the guest, by their
/// guest path, e.g. `payload/usr/lib/libwlxs-sw-output.so`), the emulated components' daemons
/// `nac-vucd` (the vehicle controller), `nac-lvdsd` (the touchscreen's LVDS back-channel),
/// `nac-gnssd` (the GNSS receiver) and `nac-diranad` (the Dirana3: AM/FM tuners and audio DSP),
/// installed where the emulation overlay runs them, and optionally `qemu/` with a QEMU
/// build ([`QEMU_PROGRAM`], `.exe` on Windows). Without one, [`QEMU_PROGRAM`] is taken from
/// `PATH`.
#[derive(Clone, Debug)]
pub struct Runtime {
    pub dir: PathBuf,
    pub qemu: QemuBackend,
    /// For the embedded runtime: keeps other programs from removing it while this one runs.
    _in_use: Option<Arc<File>>,
}

impl Runtime {
    /// The runtime folder: `explicit` if given, else `$NACTWIN_RUNTIME`, else `runtime` next to
    /// the executable, else the runtime embedded in the executable, unpacked below `data_dir`.
    pub fn locate(explicit: Option<&Path>, data_dir: &Path) -> Result<Self, MachineError> {
        let beside_executable = || {
            let dir = std::env::current_exe().ok()?.parent()?.join("runtime");
            dir.is_dir().then_some(dir)
        };
        let (dir, in_use) = match explicit
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os(RUNTIME_ENV).map(PathBuf::from))
            .or_else(beside_executable)
        {
            Some(dir) => (dir, None),
            None => {
                let unpacked = embedded::unpack(data_dir)
                    .ok_or_else(|| MachineError::NotFound("no runtime folder".into()))?
                    .map_err(|err| {
                        MachineError::Launch(format!("unpacking the embedded runtime: {err}"))
                    })?;
                (unpacked.dir, Some(Arc::new(unpacked.lock)))
            }
        };
        for file in ["kernel", "nac-init", "qemu-arm"] {
            if !dir.join(file).is_file() {
                return Err(MachineError::NotFound(format!(
                    "{} has no {file} (see --runtime)",
                    dir.display()
                )));
            }
        }
        let qemu_dir = dir.join("qemu");
        let bundled = qemu_dir.join(format!("{QEMU_PROGRAM}{}", std::env::consts::EXE_SUFFIX));
        let qemu_path = if bundled.is_file() {
            bundled
        } else if qemu_dir.exists() {
            return Err(MachineError::NotFound(format!(
                "{} has no {QEMU_PROGRAM}{}",
                qemu_dir.display(),
                std::env::consts::EXE_SUFFIX
            )));
        } else {
            QEMU_PROGRAM.into()
        };
        Ok(Self { qemu: QemuBackend::new(qemu_path), dir, _in_use: in_use })
    }

    /// The guest files: those below `payload/` and the daemons, all installed with mode 0755.
    fn payload(&self) -> std::io::Result<Vec<GuestFile>> {
        let mut files = Vec::new();
        let root = self.dir.join("payload");
        if root.is_dir() {
            collect(&root, &root, &mut files)?;
        }
        for (daemon, guest) in [
            ("nac-vucd", VUC_DAEMON_PATH),
            ("nac-lvdsd", LVDS_DAEMON_PATH),
            ("nac-gnssd", GNSS_DAEMON_PATH),
            ("nac-diranad", DIRANA_DAEMON_PATH),
        ] {
            let host = self.dir.join(daemon);
            if host.is_file() {
                files.push(GuestFile::from_host(guest, host, 0o755)?);
            }
        }
        Ok(files)
    }
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<GuestFile>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(root, &path, files)?;
        } else {
            let relative = path.strip_prefix(root).expect("below the payload root");
            let guest: Vec<_> =
                relative.components().map(|c| c.as_os_str().to_string_lossy()).collect();
            files.push(GuestFile::from_host(format!("/{}", guest.join("/")), &path, 0o755)?);
        }
    }
    Ok(())
}

/// Starts machines with QEMU, each serving free loopback ports.
#[derive(Clone, Debug)]
pub struct QemuLauncher {
    runtime: Runtime,
    machine_dir: PathBuf,
    telematics_box: bool,
    /// Whether the host's USB devices are on the OTG port of a unit that starts now.
    usb_otg: fn() -> bool,
    /// The unit's sound plays on the PC (else nowhere).
    sound: bool,
    broadcast: Option<BroadcastSource>,
    identity: Option<IdentityStore>,
}

impl QemuLauncher {
    /// The machine keeps its NAND and eMMC images and logs in `machine_dir`. It has a
    /// telematics box, as most cars of the unit's time do (see
    /// [`without_telematics_box`](Self::without_telematics_box)). Its radio uses `broadcast`
    /// when a transmitter catalogue is loaded.
    pub fn new(
        runtime: Runtime,
        machine_dir: impl Into<PathBuf>,
        broadcast: Option<BroadcastSource>,
    ) -> Self {
        Self {
            runtime,
            machine_dir: machine_dir.into(),
            telematics_box: true,
            usb_otg: || false,
            sound: true,
            broadcast,
            identity: None,
        }
    }

    /// Machines whose Apple authentication chip has the user's identity in `store`, as it is when
    /// they start; none while that isn't complete.
    pub fn with_identity(self, store: IdentityStore) -> Self {
        Self { identity: Some(store), ..self }
    }

    /// Machines whose sound plays nowhere (test runs).
    pub fn quiet(self) -> Self {
        Self { sound: false, ..self }
    }

    /// Machines for a car without a telematics box.
    pub fn without_telematics_box(self) -> Self {
        Self { telematics_box: false, ..self }
    }

    /// The chip with the user's identity. What is wrong with one was said when it was dropped.
    fn authentication_chip(&self) -> Option<Box<dyn Chip>> {
        match self.identity.as_ref()?.load() {
            Ok(Stored::Complete(identity)) => {
                log::info!("authentication chip with an {} key", identity.key());
                Some(Box::new(SoftwareChip::new(*identity)))
            }
            Ok(_) => None,
            Err(err) => {
                log::warn!("no authentication chip: {}", error_chain(&err));
                None
            }
        }
    }

    /// Machines whose firmware may have an iPhone switch USB roles for wired CarPlay if `usb_otg`
    /// says so when they start: if the USB backend can carry it out by then
    /// ([`nac_usb::UsbBackend::keeps_carplay_mode`]).
    pub fn with_usb_otg(self, usb_otg: fn() -> bool) -> Self {
        Self { usb_otg, ..self }
    }

    fn config(&self, image: &BootImage) -> Result<MachineConfig, MachineError> {
        let dir = &self.machine_dir;
        let update = Update {
            test_software: image.test_software.clone(),
            system: image.update_system.clone(),
            medium: image.medium.clone(),
            resources: image.resources.clone(),
        };
        let mut config = MachineConfig::new(
            self.runtime.dir.join("kernel"),
            self.runtime.dir.join("nac-init"),
            self.runtime.dir.join("qemu-arm"),
            &image.rootfs,
            dir.join("nand.img"),
            update,
            dir.join(RUN_DIR),
        );
        config.emmc.maps = image.maps.clone();
        config.atb = self.telematics_box;
        config.usb_otg = (self.usb_otg)();
        // The unit's sound plays on the PC's default output device, unless quiet.
        config.sound = if self.sound { Sound::Host } else { Sound::Silent };
        config.payload = self
            .runtime
            .payload()
            .map_err(|err| MachineError::Launch(format!("reading the runtime's payload: {err}")))?;
        Ok(config)
    }
}

impl Launcher for QemuLauncher {
    /// Starts QEMU paused, attaches to the system console and then lets the guest run, so the
    /// console sees everything from the kernel's first line.
    fn launch(
        &self,
        image: &BootImage,
        settings: &EffectiveSettings,
        vuc_traffic: Arc<Traffic>,
        cancel: &Stop,
    ) -> Result<Box<dyn Machine>, MachineError> {
        let mut config = self.config(image)?;
        config.coding.clone_from(&settings.coding);
        config.wifi = settings.wifi.clone();
        config.vuc = VucConfig { watchdog: settings.watchdog };
        config.atb_location = settings.place.parked();
        config.paused = true;
        let chip = self.authentication_chip();
        let mut notices = renew_unusable_nand(&config.nand)?;
        notices.extend(renew_unusable_emmc(&config.emmc)?);
        if config.usb_otg {
            log::info!("the unit has an OTG port: an iPhone is set up for CarPlay");
        }
        log::info!("starting QEMU ({:?}) for {}", self.runtime.qemu, image.rootfs.display());
        let launch_error = |err: nac_emu::Error| match err {
            nac_emu::Error::MachineInUse { run_dir } => MachineError::AlreadyRunning { run_dir },
            other => MachineError::Launch(error_chain(&other)),
        };
        let mut machine =
            nac_emu::Machine::start(&config, &self.runtime.qemu, cancel).map_err(launch_error)?;
        if let Some(reason) = machine.silenced() {
            notices.push(format!("Sound is off: {reason}."));
        }
        if let Some(reason) = machine.gpu_fallback() {
            notices.push(format!("Using software graphics: {reason}."));
        }
        let console =
            match machine.connect_console(Deadline::after(CONSOLE_TIMEOUT).with_stop(cancel)) {
                Ok(console) => Some(console),
                Err(nac_emu::Error::Stopped) => {
                    let _ = machine.kill();
                    return Err(launch_error(nac_emu::Error::Stopped));
                }
                Err(err) => {
                    log::warn!("the console misses the start: {}", error_chain(&err));
                    None
                }
            };
        if let Err(err) = machine.resume(Deadline::after(RESUME_TIMEOUT).with_stop(cancel)) {
            let _ = machine.kill();
            return Err(launch_error(err));
        }
        if cancel.is_stopped() {
            let _ = machine.kill();
            return Err(launch_error(nac_emu::Error::Stopped));
        }
        let started = machine.endpoints();
        let endpoints = Endpoints {
            vnc: started.vnc,
            qmp: Some(started.qmp),
            shell: Some(started.shell),
            serial: Some(started.serial),
            serial_log: Some(started.serial_log.clone()),
            vuc: Some(started.vuc),
            touch: Some(started.touch),
            position: Some(started.position),
            usb_gadget: config.usb_otg.then_some(started.usb_gadget),
        };
        log::info!("the car is parked at {:?}", settings.place);
        let car_settings = CarSettings {
            place: settings.place,
            broadcast: self.broadcast.as_ref().map(|b| b.settings(settings)),
        };
        let car = Car::start(
            &car_settings,
            CarLinks { position: started.position, radio: started.radio },
        );
        let chip = chip.map(|chip| ChipLink::spawn(started.mfi, chip));
        let coding = machine.take_coding();
        let mut running =
            QemuMachine::spawn(machine, Some(car), vuc_traffic, endpoints, console, notices)?;
        running.coding = coding;
        running.authentication_chip = chip;
        Ok(Box::new(running))
    }
}

/// Replaces a NAND image the machine can't use (one of an earlier emulator's format) by a
/// factory-fresh one, and says so: the unit's state on its NAND is lost, the root filesystem
/// is installed again at this boot. Nothing for a usable image.
fn renew_unusable_nand(nand: &Path) -> Result<Vec<String>, MachineError> {
    let failed = |err: std::io::Error| {
        MachineError::Launch(format!("checking the NAND image {}: {err}", nand.display()))
    };
    let Some(reason) = nac_emu::nand::unusable(nand).map_err(failed)? else {
        return Ok(Vec::new());
    };
    nac_emu::nand::reset(nand).map_err(failed)?;
    log::warn!("NAND image {} replaced: {reason}", nand.display());
    Ok(vec![format!(
        "The unit's NAND was reset: its image can't be used by this version of the emulator \
         ({reason}). The firmware is installed again at this boot; what the unit had stored on \
         its NAND (settings, persistence) is gone."
    )])
}

/// Replaces an eMMC image of an earlier emulator's layout by a blank one, and says so: the
/// unit's eMMC state is lost, the update sets it up and installs the datastore again at this
/// boot. Nothing for a usable image.
fn renew_unusable_emmc(emmc: &nac_emu::Emmc) -> Result<Vec<String>, MachineError> {
    let failed = |err: std::io::Error| {
        MachineError::Launch(format!("checking the eMMC image {}: {err}", emmc.image.display()))
    };
    let Some(reason) = emmc.unusable().map_err(failed)? else { return Ok(Vec::new()) };
    emmc.reset().map_err(failed)?;
    log::warn!("eMMC image {} replaced: {reason}", emmc.image.display());
    Ok(vec![format!(
        "The unit's eMMC was reset: its image was made for an earlier version of the emulator \
         ({reason}). The update sets it up and installs the datastore again at this boot; what \
         the unit had stored on its eMMC (navigation and phone data, crash reports) is gone."
    )])
}

/// How long a starting QEMU may take to serve the console.
const CONSOLE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long resuming a paused QEMU over QMP may take.
const RESUME_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the machine's worker thread polls QEMU.
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Bounded last-resort wait in [`QemuMachine::drop`] if the machine is dropped while still active.
const DROP_TIMEOUT: Duration = Duration::from_secs(2);

/// What [`QemuMachine`]'s worker thread needs from [`nac_emu::Machine`] (a seam for headless
/// tests).
trait EmuMachine: Send + 'static {
    fn poll(&mut self) -> std::io::Result<Option<nac_emu::End>>;
    fn system(&self) -> Option<System>;
    fn atb(&self) -> Option<nac_atb::Control>;
    fn wifi(&self) -> Option<nac_csr::wifi::Control> {
        None
    }
    fn qemu_log(&self) -> &Path;
    fn stop_handle(&self) -> Stop;
    fn stop(&mut self) -> std::io::Result<nac_emu::End>;
    fn kill(&mut self) -> std::io::Result<nac_emu::End>;
}

impl EmuMachine for nac_emu::Machine {
    fn poll(&mut self) -> std::io::Result<Option<nac_emu::End>> {
        nac_emu::Machine::poll(self)
    }

    fn system(&self) -> Option<System> {
        nac_emu::Machine::system(self)
    }

    fn atb(&self) -> Option<nac_atb::Control> {
        nac_emu::Machine::atb(self)
    }

    fn wifi(&self) -> Option<nac_csr::wifi::Control> {
        Some(nac_emu::Machine::wifi(self))
    }

    fn qemu_log(&self) -> &Path {
        nac_emu::Machine::qemu_log(self)
    }

    fn stop_handle(&self) -> Stop {
        nac_emu::Machine::stop_handle(self)
    }

    fn stop(&mut self) -> std::io::Result<nac_emu::End> {
        nac_emu::Machine::stop(self)
    }

    fn kill(&mut self) -> std::io::Result<nac_emu::End> {
        nac_emu::Machine::kill(self)
    }
}

/// Shutdown urgency, ordered so a more urgent request always supersedes an earlier one.
/// (`NormalShutdown` and `FastShutdown` are mutually exclusive initial choices; `CutPower` and
/// `ForceKill` supersede either via `cut_power` / `force_kill` stop flags.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum StopMode {
    /// BSI sleep already completed (`power off` received): stop QEMU directly without a VUC
    /// shutdown or `fail_supply`.
    PoweredOff,
    /// App close once fully operational: VUC normal shutdown (`VisualOff` → `01 02 01`, with VUC
    /// escalation to `01 11` after 100 s), then `fail_supply` if it didn't power off, then
    /// `stop()`.
    NormalShutdown,
    /// App close during early boot: VUC fast shutdown (`01 11`, 12 s), then `fail_supply` if it
    /// didn't power off, then `stop()`.
    FastShutdown,
    /// Power cut: abort VUC shutdown, `fail_supply`, then `stop()`.
    CutPower,
    /// Second close request or `Drop`: abort VUC waits, skip guest sync/QMP, call `kill()`.
    ForceKill,
}

/// Shared state between the UI thread (non-blocking reads and stop requests) and the worker thread.
struct Shared {
    state: MachineState,
    system: Option<System>,
    telematics_box: Option<nac_atb::Control>,
    wifi: Option<nac_csr::wifi::Control>,
    stop: Option<StopMode>,
}

impl Shared {
    fn is_finished(&self) -> bool {
        matches!(self.state, MachineState::Exited { .. })
    }
}

struct WorkerState {
    shared: Mutex<Shared>,
    /// Signals both stop requests (UI → worker) and worker completion (worker → `Drop`).
    changed: Condvar,
    /// Cuts a VUC shutdown short (see [`Machine::stop`] and [`Machine::force_stop`]).
    cut_power: Stop,
    /// Cuts a supply hold-up and the machine's own blocking steps short (see
    /// [`Machine::force_stop`]).
    force_kill: Stop,
}

impl WorkerState {
    fn new(
        system: Option<System>,
        telematics_box: Option<nac_atb::Control>,
        wifi: Option<nac_csr::wifi::Control>,
        force_kill: Stop,
    ) -> Self {
        Self {
            shared: Mutex::new(Shared {
                state: MachineState::Running,
                system,
                telematics_box,
                wifi,
                stop: None,
            }),
            changed: Condvar::new(),
            cut_power: Stop::default(),
            force_kill,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Escalates the stop mode monotonically and fires the matching stop flags.
    /// Records the new mode before setting any flag, and sets `force_kill` before `cut_power` so
    /// a worker woken out of `vuc_shutdown()` already sees `force_kill` set.
    fn request_stop(&self, mode: StopMode) {
        {
            let mut shared = self.lock();
            if let Some(atb) = shared.telematics_box.as_ref() {
                atb.cancel_hold();
            }
            shared.stop = Some(shared.stop.map_or(mode, |prev| prev.max(mode)));
            self.changed.notify_all();
        }
        if mode >= StopMode::ForceKill {
            self.force_kill.stop();
        }
        if mode >= StopMode::CutPower {
            self.cut_power.stop();
        }
    }

    fn stop_mode(&self) -> Option<StopMode> {
        self.lock().stop
    }

    /// Waits up to `timeout` for a stop request, returning whether one arrived.
    fn wait_stop(&self, timeout: Duration) -> bool {
        let (shared, _) = self
            .changed
            .wait_timeout_while(self.lock(), timeout, |shared| shared.stop.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        shared.stop.is_some()
    }

    /// Records the worker's final state once (subsequent calls are no-ops) and wakes waiters.
    fn finish(&self, reason: String) {
        let mut shared = self.lock();
        if shared.is_finished() {
            return;
        }
        shared.state = MachineState::Exited { reason };
        shared.system = None;
        if let Some(atb) = shared.telematics_box.take() {
            atb.cancel_hold();
        }
        shared.wifi = None;
        self.changed.notify_all();
    }

    fn is_finished(&self) -> bool {
        self.lock().is_finished()
    }

    fn wait_finished_until(&self, deadline: Instant) -> bool {
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return self.is_finished();
        }
        let (shared, _) = self
            .changed
            .wait_timeout_while(self.lock(), timeout, |shared| !shared.is_finished())
            .unwrap_or_else(PoisonError::into_inner);
        shared.is_finished()
    }
}

/// Ensures [`WorkerState`] is marked finished even if the worker unwinds unexpectedly.
struct FinishGuard<'a>(&'a WorkerState);

impl Drop for FinishGuard<'_> {
    fn drop(&mut self) {
        self.0.finish("emulator worker stopped unexpectedly".into());
    }
}

struct QemuMachine {
    coding: Option<CodingReport>,
    /// The Apple authentication chip, if the user has an identity for it.
    authentication_chip: Option<ChipLink>,
    worker_state: Arc<WorkerState>,
    worker: Option<thread::JoinHandle<()>>,
    /// Where the car is, and what its radio receives; they end with the machine.
    car: Option<Car>,
    endpoints: Endpoints,
    console: Option<TcpStream>,
    /// See [`Machine::take_notices`].
    notices: Vec<String>,
}

impl QemuMachine {
    /// Spawns the single worker thread that owns `machine` for its whole life.
    fn spawn<M: EmuMachine>(
        machine: M,
        car: Option<Car>,
        vuc_traffic: Arc<Traffic>,
        endpoints: Endpoints,
        console: Option<TcpStream>,
        notices: Vec<String>,
    ) -> Result<Self, MachineError> {
        let worker_state = Arc::new(WorkerState::new(
            machine.system(),
            machine.atb(),
            machine.wifi(),
            machine.stop_handle(),
        ));
        let vuc = endpoints.vuc.map(|addr| (addr, vuc_traffic));
        let worker = thread::Builder::new()
            .name("qemu-machine".into())
            .spawn({
                let state = Arc::clone(&worker_state);
                move || run_worker(machine, vuc, state)
            })
            .map_err(|err| MachineError::Launch(format!("starting the machine worker: {err}")))?;
        Ok(Self {
            coding: None,
            authentication_chip: None,
            worker_state,
            worker: Some(worker),
            car,
            endpoints,
            console,
            notices,
        })
    }

    /// Ensures the worker has been told to stop and waits until `deadline` to join it, clearing
    /// `self.worker` either way so a subsequent `Drop` does not wait a second time.
    fn finish_before(&mut self, deadline: Instant) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        if !self.worker_state.is_finished() {
            self.force_stop();
        }
        if self.worker_state.wait_finished_until(deadline) {
            let _ = worker.join();
        } else {
            log::warn!("emulator worker did not stop before teardown deadline; leaving it");
        }
    }
}

impl Machine for QemuMachine {
    fn place(&self) -> Option<crate::settings::Place> {
        self.car.as_ref().map(|car| car.place)
    }

    fn move_car(&mut self, fix: nac_gnss::fix::Fix, sky_open: bool) {
        if let Some(car) = &mut self.car {
            car.move_to(fix, sky_open);
        }
    }

    fn take_coding(&mut self) -> Option<CodingReport> {
        self.coding.take()
    }

    fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    fn take_console(&mut self) -> Option<TcpStream> {
        self.console.take()
    }

    fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    fn telematics_box(&self) -> Option<nac_atb::Control> {
        self.worker_state.lock().telematics_box.clone()
    }

    fn wifi(&self) -> Option<nac_csr::wifi::Control> {
        self.worker_state.lock().wifi.clone()
    }

    fn set_road_traffic(&self, on: bool) {
        if let Some(car) = &self.car {
            car.set_road_traffic(on);
        }
    }

    /// The production system has started: what the machine was started with is installed.
    /// The machine's own record is the authoritative one (`nac_emu::bootloader`, written when
    /// the update completes); the host starts the production system only once that record
    /// matches the firmware, so the app's record follows from it.
    fn install_complete(&mut self) -> bool {
        self.worker_state.lock().system == Some(System::Production)
    }

    fn startup(&self) -> Option<Stage> {
        Stage::local(self.worker_state.lock().system)
    }

    fn state(&mut self) -> MachineState {
        let state = self.worker_state.lock().state.clone();
        if self.worker.as_ref().is_some_and(thread::JoinHandle::is_finished)
            && let Some(worker) = self.worker.take()
        {
            let _ = worker.join();
        }
        state
    }

    /// Stops QEMU without a shutdown, as a supply that fails does; a VUC shutdown in progress is
    /// cut short, and the supply fails then.
    fn stop(&mut self) {
        self.worker_state.request_stop(StopMode::CutPower);
    }

    /// Shuts down the firmware according to `mode` and cuts power (stops QEMU).
    fn shutdown(&mut self, mode: ShutdownMode) {
        let stop = match mode {
            ShutdownMode::Normal => StopMode::NormalShutdown,
            ShutdownMode::Fast => StopMode::FastShutdown,
            ShutdownMode::PoweredOff => StopMode::PoweredOff,
        };
        self.worker_state.request_stop(stop);
    }

    /// Forces QEMU to stop right away, cutting any VUC shutdown or hold-up short and skipping
    /// the guest filesystem sync and QMP wait.
    fn force_stop(&mut self) {
        self.worker_state.request_stop(StopMode::ForceKill);
    }

    fn wait_stopped_until(&mut self, deadline: Instant) {
        self.finish_before(deadline);
    }
}

impl Drop for QemuMachine {
    /// Last-resort stop: if the machine is still active when dropped, forces a kill and waits
    /// briefly for the worker thread without blocking the UI thread indefinitely.
    fn drop(&mut self) {
        self.finish_before(Instant::now() + DROP_TIMEOUT);
    }
}

/// How [`watch`] exited: the machine ended on its own, or a stop was requested.
enum Watched {
    Ended(String),
    Stop(StopMode),
}

/// Owns `machine` on a background thread: polls it while running (keeping the UI snapshot current
/// across restarts) and runs the requested shutdown sequence without blocking the UI thread.
fn run_worker<M: EmuMachine>(
    machine: M,
    vuc: Option<(SocketAddr, Arc<Traffic>)>,
    state: Arc<WorkerState>,
) {
    // Declared outside the block owning `machine` so `machine` always drops before `FinishGuard`
    // marks the worker finished (even if `machine` unwinds).
    let _guard = FinishGuard(&state);
    let reason = {
        let mut machine = machine;
        match watch(&mut machine, &state) {
            Watched::Ended(reason) => reason,
            Watched::Stop(mode) => power_down(&mut machine, vuc, mode, &state).into(),
        }
    };
    state.finish(reason);
}

/// Polls `machine` until it ends on its own or a stop is requested.
fn watch<M: EmuMachine>(machine: &mut M, state: &WorkerState) -> Watched {
    loop {
        if let Some(mode) = state.stop_mode() {
            return Watched::Stop(mode);
        }
        match machine.poll() {
            Ok(None) => {
                let mut shared = state.lock();
                shared.system = machine.system();
                shared.telematics_box = machine.atb();
            }
            Ok(Some(end)) => {
                return Watched::Ended(match state.stop_mode() {
                    Some(mode) => stop_reason(mode).into(),
                    None => match end {
                        nac_emu::End::Exited(status) => {
                            format!("QEMU exited ({status}); see {}", machine.qemu_log().display())
                        }
                        nac_emu::End::Failed(reason) => reason,
                    },
                });
            }
            Err(err) => {
                let _ = machine.kill();
                return Watched::Ended(match state.stop_mode() {
                    Some(mode) => stop_reason(mode).into(),
                    None => format!("lost track of QEMU: {err}"),
                });
            }
        }
        let _ = state.wait_stop(POLL_INTERVAL);
    }
}

fn stop_reason(mode: StopMode) -> &'static str {
    match mode {
        StopMode::PoweredOff | StopMode::NormalShutdown | StopMode::FastShutdown => "switched off",
        StopMode::CutPower | StopMode::ForceKill => "stopped",
    }
}

/// Which VUC shutdown sequence [`vuc_shutdown`] runs on a production unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VucShutdown {
    Normal,
    Fast,
}

/// Runs the requested shutdown sequence (VUC normal/fast shutdown or supply failure, then stopping
/// or killing QEMU), re-reading `stop_mode` once after the VUC phase for escalation.
fn power_down<M: EmuMachine>(
    machine: &mut M,
    vuc: Option<(SocketAddr, Arc<Traffic>)>,
    mode: StopMode,
    state: &WorkerState,
) -> &'static str {
    let system = machine.system();
    state.lock().system = None;
    if !matches!(mode, StopMode::ForceKill | StopMode::PoweredOff)
        && let (Some(system), Some((vuc, traffic))) = (system, vuc)
    {
        let kind = match (system, mode) {
            (System::Production, StopMode::NormalShutdown) => Some(VucShutdown::Normal),
            (System::Production, StopMode::FastShutdown) => Some(VucShutdown::Fast),
            _ => None,
        };
        let shut_down = kind
            .is_some_and(|kind| vuc_shutdown(vuc, kind, &state.cut_power, Arc::clone(&traffic)));
        if !shut_down {
            fail_supply(vuc, &state.force_kill, traffic);
        }
    }
    let mode = state.stop_mode().map_or(mode, |next| mode.max(next));
    let stopped = if mode == StopMode::ForceKill { machine.kill() } else { machine.stop() };
    if let Err(err) = stopped {
        log::warn!("stopping QEMU: {err}");
    }
    // Re-read once more so a ForceKill that escalated during `machine.stop()` reports "stopped".
    let mode = state.stop_mode().map_or(mode, |next| mode.max(next));
    stop_reason(mode)
}

/// How long the host waits for a normal shutdown (`VisualOff` ack + 100 s normal limit + 12 s
/// VUC fast-shutdown escalation + margin) so the VUC's own escalation runs before `fail_supply`.
const NORMAL_SHUTDOWN_HOST_TIMEOUT: Duration = MODE_ACK_TIMEOUT
    .saturating_add(NORMAL_SHUTDOWN_TIMEOUT)
    .saturating_add(FAST_SHUTDOWN_TIMEOUT)
    .saturating_add(Duration::from_secs(3));

/// How long the firmware may take for a fast shutdown without SPY (`01 11`, 12 s + margin).
const FAST_SHUTDOWN_HOST_TIMEOUT: Duration =
    FAST_SHUTDOWN_TIMEOUT.saturating_add(Duration::from_secs(3));

/// How long the supply holds up below the head unit's low-voltage threshold before the power is
/// gone. On the unit that is milliseconds; the emulated firmware needs longer to tell its
/// lifecycle manager.
const SUPPLY_HOLDUP: Duration = Duration::from_secs(2);

/// Asks the VUC at `vuc` for `kind` (`Normal` or `Fast`), waiting for `power off` unless `stop`
/// cuts it short: returns whether the head unit powered off.
fn vuc_shutdown(vuc: SocketAddr, kind: VucShutdown, stop: &Stop, traffic: Arc<Traffic>) -> bool {
    let outcome = match kind {
        VucShutdown::Normal => {
            nac_vuc::host::normal_shutdown(vuc, NORMAL_SHUTDOWN_HOST_TIMEOUT, stop, traffic)
        }
        VucShutdown::Fast => {
            nac_vuc::host::fast_shutdown(vuc, FAST_SHUTDOWN_HOST_TIMEOUT, stop, traffic)
        }
    };
    match &outcome {
        Ok(Shutdown::PoweredOff) => log::info!("the head unit has shut down"),
        Ok(Shutdown::TimedOut) => log::warn!("the head unit didn't shut down in time"),
        Ok(Shutdown::Closed) => log::warn!("the VUC link closed before the shutdown ended"),
        Err(err) => log::warn!("shutting down through the VUC link: {err}"),
    }
    matches!(outcome, Ok(Shutdown::PoweredOff))
}

/// Lets the supply of the machine whose VUC is at `vuc` fail: its low-voltage detector reports
/// undervoltage, and the firmware has [`SUPPLY_HOLDUP`] before the power is cut, unless `stop`
/// cuts it short. A VUC that doesn't answer (not running yet, or the machine gone) gets no
/// hold-up. Logs only when undervoltage was actually announced, never when stopped beforehand.
fn fail_supply(vuc: SocketAddr, stop: &Stop, traffic: Arc<Traffic>) {
    match nac_vuc::host::supply_fails(vuc, SUPPLY_HOLDUP, stop, traffic) {
        Ok(SupplyFail::Announced) => log::info!("the supply failed: the head unit lost its power"),
        Ok(SupplyFail::Aborted) => {}
        Err(err) => log::warn!("reporting undervoltage through the VUC link: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use nac_link::testing::accept;

    use super::*;
    use std::io::{self, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    /// A controllable fake emulator whose `poll` blocks on a gate (simulating a slow restart).
    struct StalledEmu {
        entered_poll: Option<mpsc::Sender<()>>,
        release_poll: Option<mpsc::Receiver<()>>,
        stopped: Arc<AtomicBool>,
        killed: Arc<AtomicBool>,
        log: PathBuf,
    }

    impl EmuMachine for StalledEmu {
        fn poll(&mut self) -> io::Result<Option<nac_emu::End>> {
            if let Some(entered) = self.entered_poll.take() {
                let _ = entered.send(());
            }
            if let Some(release) = self.release_poll.take() {
                let _ = release.recv();
            }
            Ok(None)
        }

        fn system(&self) -> Option<System> {
            Some(System::Production)
        }

        fn atb(&self) -> Option<nac_atb::Control> {
            None
        }

        fn qemu_log(&self) -> &Path {
            &self.log
        }

        fn stop_handle(&self) -> Stop {
            Stop::default()
        }

        fn stop(&mut self) -> io::Result<nac_emu::End> {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(nac_emu::End::Failed("stopped".into()))
        }

        fn kill(&mut self) -> io::Result<nac_emu::End> {
            self.killed.store(true, Ordering::SeqCst);
            Ok(nac_emu::End::Failed("killed".into()))
        }
    }

    fn test_endpoints(vuc: Option<SocketAddr>) -> Endpoints {
        Endpoints {
            vnc: "127.0.0.1:1".parse().unwrap(),
            qmp: None,
            shell: None,
            serial: None,
            serial_log: None,
            vuc,
            touch: None,
            position: None,
            usb_gadget: None,
        }
    }

    #[test]
    fn ui_calls_return_immediately_while_the_machine_is_stalled_and_force_stop_kills() {
        let vuc_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        vuc_listener.set_nonblocking(true).unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let killed = Arc::new(AtomicBool::new(false));
        let emu = StalledEmu {
            entered_poll: Some(entered_tx),
            release_poll: Some(release_rx),
            stopped: Arc::clone(&stopped),
            killed: Arc::clone(&killed),
            log: PathBuf::from("qemu.log"),
        };
        let mut machine = QemuMachine::spawn(
            emu,
            None,
            Arc::default(),
            test_endpoints(Some(vuc_listener.local_addr().unwrap())),
            None,
            Vec::new(),
        )
        .unwrap();

        // Wait until the worker is blocked inside `poll` (simulating a stalled restart).
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("worker entered poll");

        let start = Instant::now();
        assert_eq!(machine.state(), MachineState::Running);
        assert_eq!(machine.startup(), None);
        assert!(machine.install_complete());
        assert!(machine.telematics_box().is_none());
        machine.shutdown(ShutdownMode::Fast);
        machine.force_stop();
        assert!(start.elapsed() < Duration::from_millis(200), "UI blocked: {:?}", start.elapsed());

        // Once the stalled poll returns, force_stop skips VUC and calls `kill()` directly.
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while machine.state() == MachineState::Running {
            assert!(Instant::now() < deadline, "worker did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(killed.load(Ordering::SeqCst), "force_stop should call kill()");
        assert!(!stopped.load(Ordering::SeqCst), "force_stop should skip stop()");
        assert_eq!(
            vuc_listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock,
            "force_stop should not connect to VUC"
        );
    }

    #[test]
    fn force_stop_while_switching_off_calls_kill_and_skips_stop() {
        // Fake VUC that greets and holds the link open so `fast_shutdown` is actively waiting.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (greeted_tx, greeted_rx) = mpsc::channel();
        let guest = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut buf = [0; 64];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"hello 1\n");
            let _ = greeted_tx.send(());
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest);
            listener.set_nonblocking(true).unwrap();
            (listener, String::from_utf8_lossy(&rest).into_owned())
        });

        let stopped = Arc::new(AtomicBool::new(false));
        let killed = Arc::new(AtomicBool::new(false));
        let emu = StalledEmu {
            entered_poll: None,
            release_poll: None,
            stopped: Arc::clone(&stopped),
            killed: Arc::clone(&killed),
            log: PathBuf::from("qemu.log"),
        };
        let mut machine =
            QemuMachine::spawn(emu, None, Arc::default(), test_endpoints(Some(addr)), None, vec![])
                .unwrap();

        machine.shutdown(ShutdownMode::Fast);
        greeted_rx.recv_timeout(Duration::from_secs(2)).expect("fast_shutdown greeted VUC");
        machine.force_stop();

        let deadline = Instant::now() + Duration::from_secs(2);
        while machine.state() == MachineState::Running {
            assert!(Instant::now() < deadline, "worker did not exit after force_stop");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(killed.load(Ordering::SeqCst), "force_stop during fast_shutdown must call kill()");
        assert!(
            !stopped.load(Ordering::SeqCst),
            "force_stop during fast_shutdown must skip stop()"
        );
        let (listener, received) = guest.join().unwrap();
        assert!(!received.contains("supply low"), "force_stop must not announce supply low");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock,
            "force_stop must not open a second VUC connection for fail_supply"
        );
    }

    #[test]
    fn poll_error_kills_before_finishing_so_state_never_blocks() {
        struct FailingPollEmu {
            killed: Arc<AtomicBool>,
            log: PathBuf,
        }
        impl EmuMachine for FailingPollEmu {
            fn poll(&mut self) -> io::Result<Option<nac_emu::End>> {
                Err(io::Error::other("poll failed"))
            }
            fn system(&self) -> Option<System> {
                None
            }
            fn atb(&self) -> Option<nac_atb::Control> {
                None
            }
            fn qemu_log(&self) -> &Path {
                &self.log
            }
            fn stop_handle(&self) -> Stop {
                Stop::default()
            }
            fn stop(&mut self) -> io::Result<nac_emu::End> {
                Ok(nac_emu::End::Failed("stopped".into()))
            }
            fn kill(&mut self) -> io::Result<nac_emu::End> {
                self.killed.store(true, Ordering::SeqCst);
                Ok(nac_emu::End::Failed("killed".into()))
            }
        }
        impl Drop for FailingPollEmu {
            fn drop(&mut self) {
                assert!(self.killed.load(Ordering::SeqCst), "must be killed before drop");
            }
        }

        let killed = Arc::new(AtomicBool::new(false));
        let emu = FailingPollEmu { killed: Arc::clone(&killed), log: PathBuf::from("qemu.log") };
        let mut machine =
            QemuMachine::spawn(emu, None, Arc::default(), test_endpoints(None), None, Vec::new())
                .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while machine.state() == MachineState::Running {
            assert!(Instant::now() < deadline, "worker did not report poll error");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(killed.load(Ordering::SeqCst));
    }

    #[test]
    fn wait_stopped_until_bounds_teardown_and_drop_does_not_wait_again() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let emu = StalledEmu {
            entered_poll: Some(entered_tx),
            release_poll: Some(release_rx),
            stopped: Arc::default(),
            killed: Arc::default(),
            log: PathBuf::from("qemu.log"),
        };
        let mut machine =
            QemuMachine::spawn(emu, None, Arc::default(), test_endpoints(None), None, Vec::new())
                .unwrap();

        entered_rx.recv_timeout(Duration::from_secs(2)).expect("worker entered poll");
        let dropping = Instant::now();
        machine.wait_stopped_until(dropping + Duration::from_millis(150));
        drop(machine);
        assert!(dropping.elapsed() < Duration::from_secs(1), "drop hung: {:?}", dropping.elapsed());
        // Let the detached test worker exit cleanly.
        let _ = release_tx.send(());
    }

    #[test]
    fn force_stop_during_stalled_stop_aborts_within_drop_timeout() {
        struct BlockingStopEmu {
            entered_stop: Option<mpsc::Sender<()>>,
            force_kill: Stop,
            log: PathBuf,
        }
        impl EmuMachine for BlockingStopEmu {
            fn poll(&mut self) -> io::Result<Option<nac_emu::End>> {
                Ok(None)
            }
            fn system(&self) -> Option<System> {
                Some(System::Production)
            }
            fn atb(&self) -> Option<nac_atb::Control> {
                None
            }
            fn qemu_log(&self) -> &Path {
                &self.log
            }
            fn stop_handle(&self) -> Stop {
                self.force_kill.clone()
            }
            fn stop(&mut self) -> io::Result<nac_emu::End> {
                if let Some(tx) = self.entered_stop.take() {
                    let _ = tx.send(());
                }
                let _ = Deadline::after(Duration::from_secs(30))
                    .with_stop(&self.force_kill)
                    .sleep(Duration::from_secs(30));
                Ok(nac_emu::End::Failed("stopped".into()))
            }
            fn kill(&mut self) -> io::Result<nac_emu::End> {
                Ok(nac_emu::End::Failed("killed".into()))
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let emu = BlockingStopEmu {
            entered_stop: Some(entered_tx),
            force_kill: Stop::default(),
            log: PathBuf::from("qemu.log"),
        };
        let mut machine =
            QemuMachine::spawn(emu, None, Arc::default(), test_endpoints(None), None, Vec::new())
                .unwrap();

        // Start from FastShutdown (no VUC port so it goes straight to `machine.stop()`), then
        // escalate with `force_stop()` while `stop()` is blocked: must abort promptly and report
        // "stopped" rather than stale "switched off".
        machine.shutdown(ShutdownMode::Fast);
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("worker entered stop");

        let start = Instant::now();
        machine.force_stop();
        let deadline = Instant::now() + DROP_TIMEOUT;
        while machine.state() == MachineState::Running {
            assert!(Instant::now() < deadline, "force_stop did not abort stalled stop in time");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(start.elapsed() < DROP_TIMEOUT, "{:?}", start.elapsed());
        assert_eq!(machine.state(), MachineState::Exited { reason: "stopped".into() });
    }

    #[test]
    fn aborted_restart_during_poll_reads_as_stopped() {
        struct AbortedRestartEmu {
            entered_poll: Option<mpsc::Sender<()>>,
            force_kill: Stop,
            log: PathBuf,
        }
        impl EmuMachine for AbortedRestartEmu {
            fn poll(&mut self) -> io::Result<Option<nac_emu::End>> {
                if let Some(tx) = self.entered_poll.take() {
                    let _ = tx.send(());
                }
                let _ = Deadline::after(Duration::from_secs(30))
                    .with_stop(&self.force_kill)
                    .sleep(Duration::from_secs(30));
                Ok(Some(nac_emu::End::Failed("restarting: the machine was stopped".into())))
            }
            fn system(&self) -> Option<System> {
                None
            }
            fn atb(&self) -> Option<nac_atb::Control> {
                None
            }
            fn qemu_log(&self) -> &Path {
                &self.log
            }
            fn stop_handle(&self) -> Stop {
                self.force_kill.clone()
            }
            fn stop(&mut self) -> io::Result<nac_emu::End> {
                Ok(nac_emu::End::Failed("stopped".into()))
            }
            fn kill(&mut self) -> io::Result<nac_emu::End> {
                Ok(nac_emu::End::Failed("killed".into()))
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let emu = AbortedRestartEmu {
            entered_poll: Some(entered_tx),
            force_kill: Stop::default(),
            log: PathBuf::from("qemu.log"),
        };
        let mut machine =
            QemuMachine::spawn(emu, None, Arc::default(), test_endpoints(None), None, Vec::new())
                .unwrap();

        entered_rx.recv_timeout(Duration::from_secs(2)).expect("worker entered poll");
        machine.force_stop();
        let deadline = Instant::now() + Duration::from_secs(2);
        while machine.state() == MachineState::Running {
            assert!(Instant::now() < deadline, "worker did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(machine.state(), MachineState::Exited { reason: "stopped".into() });
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nactwin-qemu-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn locates_a_runtime_and_collects_its_payload() {
        let dir = temp_dir("runtime");
        assert!(matches!(Runtime::locate(Some(&dir), &dir), Err(MachineError::NotFound(_))));

        std::fs::write(dir.join("kernel"), b"k").unwrap();
        std::fs::write(dir.join("nac-init"), b"i").unwrap();
        std::fs::write(dir.join("qemu-arm"), b"q").unwrap();
        std::fs::create_dir_all(dir.join("payload/usr/lib")).unwrap();
        std::fs::write(dir.join("payload/usr/lib/plugin.so"), b"so").unwrap();

        let runtime = Runtime::locate(Some(&dir), &dir).unwrap();
        assert_eq!(runtime.qemu, QemuBackend::new(QEMU_PROGRAM));
        let payload = runtime.payload().unwrap();
        assert_eq!(payload, [GuestFile::new("/usr/lib/plugin.so", b"so".to_vec(), 0o755)]);

        // A bundled qemu/ folder without QEMU's program is rejected instead of falling back.
        let qemu_dir = dir.join("qemu");
        std::fs::create_dir_all(&qemu_dir).unwrap();
        assert!(matches!(Runtime::locate(Some(&dir), &dir), Err(MachineError::NotFound(_))));
        let bundled = qemu_dir.join(format!("{QEMU_PROGRAM}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&bundled, b"q").unwrap();
        assert_eq!(Runtime::locate(Some(&dir), &dir).unwrap().qemu, QemuBackend::new(bundled));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_machine_keeps_its_nand_and_emmc_in_its_folder_across_versions() {
        let dir = temp_dir("versions");
        std::fs::write(dir.join("kernel"), b"k").unwrap();
        std::fs::write(dir.join("nac-init"), b"i").unwrap();
        std::fs::write(dir.join("qemu-arm"), b"q").unwrap();
        let launcher =
            QemuLauncher::new(Runtime::locate(Some(&dir), &dir).unwrap(), "machine", None);
        let image = |version: Option<&str>| BootImage {
            rootfs: "rootfs.fsn".into(),
            test_software: "tsw.fsn".into(),
            update_system: "update-system.tar".into(),
            medium: "medium.img".into(),
            resources: "resources.tar.gz".into(),
            maps: None,
            version: version.map(str::to_owned),
            themes: None,
        };
        let nand = |version| launcher.config(&image(version)).unwrap().nand;
        assert_eq!(nand(Some("21.08.90.52 NAC")), Path::new("machine/nand.img"));
        assert_eq!(nand(Some("21.09")), Path::new("machine/nand.img"), "an update, same unit");
        let emmc = launcher.config(&image(None)).unwrap().emmc;
        assert_eq!(emmc.image, Path::new("machine/emmc.img"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn normal_shutdown_sends_ignition_off_and_standby_and_skips_supply_fail() {
        use std::io::{BufRead, BufReader};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut lines = Vec::new();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            lines.push(std::mem::take(&mut line));
            stream.write_all(b"hello 1\nmode user-on\n").unwrap();
            for _ in 0..3 {
                reader.read_line(&mut line).unwrap();
                lines.push(std::mem::take(&mut line));
            }
            stream
                .write_all(b"mode visual-off\nreached visual-off\nmode shutdown\npower off\n")
                .unwrap();
            let mut rest = Vec::new();
            let _ = reader.read_to_end(&mut rest);
            listener.set_nonblocking(true).unwrap();
            (listener, lines)
        });

        let stopped = Arc::new(AtomicBool::new(false));
        let killed = Arc::new(AtomicBool::new(false));
        let emu = StalledEmu {
            entered_poll: None,
            release_poll: None,
            stopped: Arc::clone(&stopped),
            killed: Arc::clone(&killed),
            log: PathBuf::from("qemu.log"),
        };
        let mut machine =
            QemuMachine::spawn(emu, None, Arc::default(), test_endpoints(Some(addr)), None, vec![])
                .unwrap();
        machine.shutdown(ShutdownMode::Normal);

        let deadline = Instant::now() + Duration::from_secs(5);
        while machine.state() == MachineState::Running {
            assert!(Instant::now() < deadline, "worker did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(machine.state(), MachineState::Exited { reason: "switched off".into() });
        assert!(stopped.load(Ordering::SeqCst));
        assert!(!killed.load(Ordering::SeqCst));
        let (listener, lines) = guest.join().unwrap();
        assert_eq!(
            lines,
            ["hello 1\n", "ignition off\n", "shutdown-media on\n", "phase standby\n"]
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock,
            "clean normal shutdown must not open a second connection for fail_supply"
        );
    }

    #[test]
    fn normal_shutdown_falls_back_to_supply_low_when_vuc_closes_early() {
        use std::io::{BufRead, BufReader};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            // First connection: normal_shutdown sends ignition off + standby, VUC drops without
            // sending `power off`.
            let mut first = accept(&listener);
            let mut reader = BufReader::new(first.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            first.write_all(b"hello 1\nmode user-on\n").unwrap();
            for _ in 0..3 {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            drop((reader, first));

            // Second connection: host falls back to `supply low`.
            let mut second = accept(&listener);
            let mut reader = BufReader::new(second.try_clone().unwrap());
            line.clear();
            reader.read_line(&mut line).unwrap();
            second.write_all(b"hello 1\n").unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            line
        });

        let stopped = Arc::new(AtomicBool::new(false));
        let killed = Arc::new(AtomicBool::new(false));
        let emu = StalledEmu {
            entered_poll: None,
            release_poll: None,
            stopped: Arc::clone(&stopped),
            killed: Arc::clone(&killed),
            log: PathBuf::from("qemu.log"),
        };
        let mut machine =
            QemuMachine::spawn(emu, None, Arc::default(), test_endpoints(Some(addr)), None, vec![])
                .unwrap();
        machine.shutdown(ShutdownMode::Normal);

        let deadline = Instant::now() + Duration::from_secs(5);
        while machine.state() == MachineState::Running {
            assert!(Instant::now() < deadline, "worker did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(stopped.load(Ordering::SeqCst));
        assert!(!killed.load(Ordering::SeqCst));
        assert_eq!(guest.join().unwrap(), "supply low\n");
    }

    #[test]
    fn non_production_normal_shutdown_skips_vuc_shutdown_and_fails_supply() {
        use std::io::{BufRead, BufReader};

        struct NonProdEmu {
            stopped: Arc<AtomicBool>,
            log: PathBuf,
        }
        impl EmuMachine for NonProdEmu {
            fn poll(&mut self) -> io::Result<Option<nac_emu::End>> {
                Ok(None)
            }
            fn system(&self) -> Option<System> {
                Some(System::Update)
            }
            fn atb(&self) -> Option<nac_atb::Control> {
                None
            }
            fn qemu_log(&self) -> &Path {
                &self.log
            }
            fn stop_handle(&self) -> Stop {
                Stop::default()
            }
            fn stop(&mut self) -> io::Result<nac_emu::End> {
                self.stopped.store(true, Ordering::SeqCst);
                Ok(nac_emu::End::Failed("stopped".into()))
            }
            fn kill(&mut self) -> io::Result<nac_emu::End> {
                Ok(nac_emu::End::Failed("killed".into()))
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            stream.write_all(b"hello 1\n").unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            line
        });

        let stopped = Arc::new(AtomicBool::new(false));
        let emu = NonProdEmu { stopped: Arc::clone(&stopped), log: PathBuf::from("qemu.log") };
        let mut machine =
            QemuMachine::spawn(emu, None, Arc::default(), test_endpoints(Some(addr)), None, vec![])
                .unwrap();
        machine.shutdown(ShutdownMode::Normal);

        let deadline = Instant::now() + Duration::from_secs(5);
        while machine.state() == MachineState::Running {
            assert!(Instant::now() < deadline, "worker did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(stopped.load(Ordering::SeqCst));
        assert_eq!(guest.join().unwrap(), "supply low\n");
    }
}
