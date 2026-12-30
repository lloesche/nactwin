//! Running the emulated Continental NAC head unit in QEMU.
//!
//! The host provides only a kernel, `nac-init`, the firmware update's images (the root
//! filesystems, the update system, the update medium and the persistence's resources), a NAND
//! image and an eMMC image; everything else happens in the guest (see `guest/crates/nac-init`
//! and `docs/emulator.md`).
//!
//! ```no_run
//! use std::time::Duration;
//! use nac_emu::{Machine, MachineConfig, QEMU_PROGRAM, QemuBackend, Update};
//!
//! let update = Update {
//!     test_software: "tsw.fsn".into(),
//!     system: "update-system.tar".into(),
//!     medium: "medium.img".into(),
//!     resources: "ResourceInstallation.tar.gz".into(),
//! };
//! let config = MachineConfig::new(
//!     "kernel",
//!     "nac-init",
//!     "qemu-arm",
//!     "rootfs.fsn",
//!     "nand.img",
//!     update,
//!     "run",
//! );
//! let backend = QemuBackend::new(QEMU_PROGRAM);
//! let mut machine = Machine::start(&config, &backend, &nac_link::Stop::default())?;
//! machine.connect_qmp(Duration::from_secs(10))?;
//! println!("VNC on {}", machine.endpoints().vnc);
//! machine.wait()?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! - [`MachineConfig`], [`Ports`], [`Endpoints`]: what a machine is made of and serves;
//! - [`Machine`]: a running machine and its lifecycle (it has its run directory to itself, QEMU
//!   is stopped when it is dropped, and a QEMU left behind by a crashed host program is ended at
//!   the next start);
//! - [`Emmc`]: the emulated eMMC, which the update system sets up, and the map image;
//! - the USB host controllers: the primary controller (`usb.0`, carrying the telematics box
//!   [`nac_atb`] where the car has one, [`MachineConfig::atb`], [`Machine::atb`], and host USB
//!   passthrough) and the onboard hub controller (`usb-onboard.0`, Bus 3, carrying the emulated
//!   Microchip USB4604 hub [`nac_usb_hub`]);
//! - the factory station ([`nac_factory`]), run by the machine while the unit is loaded in the
//!   factory (see [`bootloader`]);
//! - [`nand`]: the emulated NAND's image (created when missing; [`nand::unusable`] tells why
//!   an existing one can't be used);
//! - [`Sound`]: where the unit's sound goes;
//! - [`Gpu`]: whether virtio-gpu uses the 2D software path or host-accelerated `virgl`;
//! - [`QemuBackend`]: how QEMU is started on this host;
//! - [`qmp::Qmp`]: QEMU's control protocol (screenshots, resuming, shutdown, block statistics);
//! - [`initramfs`], [`cpio`]: the boot image, including the payload of guest files.

mod accel;
mod atb;
pub mod backend;
mod board;
pub mod bootloader;
pub mod cli;
mod console;
pub mod cpio;
mod csr;
mod device_key;
mod device_tree;
mod emmc;
mod factory;
mod fdt;
mod gpu;
mod image;
pub mod initramfs;
pub mod machine;
pub mod nand;
mod os;
pub mod qcow2;
pub mod qmp;
pub mod screenshot;
pub mod shell;
pub mod sound;
mod start;
pub mod usb;

use std::fs::{self, File, TryLockError};
use std::io;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

pub use accel::{HostAccel, check_host_accel};
use atb::AtbPorts;
pub use backend::QemuBackend;
use board::Board;
pub use board::QEMU_PROGRAM;
pub use console::{Ending, Said};
pub use emmc::Emmc;
pub use gpu::Gpu;
use gpu::Renderer;
pub use initramfs::GuestFile;
pub use machine::{
    DEFAULT_MEMORY_MIB, Endpoints, MAX_CPUS, MachineConfig, Ports, UNIT_CPUS, Update, host_cpus,
};
use nac_image::bootloader::BootMode;
use nac_image::factory::{CodingReport, vehicle_calibration};
use nac_image::update::System;
use nac_link::deadline::{Deadline, SLICE, Stop, stopped};
pub use nac_vuc::config::{VucConfig, Watchdog};
use qmp::{Qmp, QmpError};
pub use sound::{AudioDriver, Sound};
use start::{Outcome, Setup, Start};

/// How long QEMU may take to start serving QMP.
pub(crate) const QEMU_START_TIMEOUT: Duration = Duration::from_secs(30);
/// How long [`Machine::stop`] waits for the guest to flush its filesystems.
const SYNC_TIMEOUT: Duration = Duration::from_secs(5);
/// How long [`Machine::stop`] waits for QEMU to quit before killing it.
const QUIT_TIMEOUT: Duration = Duration::from_secs(5);
/// The file in the run directory that a running machine holds locked.
const LOCK_FILE: &str = ".lock";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{what}")]
    Io { what: String, source: io::Error },
    #[error("invalid machine configuration: {0}")]
    Config(String),
    #[error("{0}")]
    Accel(String),
    #[error("this machine is running in another program (it holds {})", run_dir.display())]
    MachineInUse { run_dir: PathBuf },
    #[error("port {port} ({what}) is in use: another emulator may be running")]
    PortInUse { port: u16, what: &'static str },
    #[error(transparent)]
    Qmp(QmpError),
    #[error("QEMU exited ({status}); see {log}")]
    Exited { status: ExitStatus, log: PathBuf },
    #[error("{0}")]
    Failed(String),
    #[error("the machine was stopped")]
    Stopped,
    #[error(
        "the eMMC image {} can't be used ({reason}): delete it to give the unit a new eMMC",
        image.display()
    )]
    UnusableEmmc { image: PathBuf, reason: nac_image::emmc::EmmcError },
}

fn map_io(source: io::Error, other: impl FnOnce(io::Error) -> Error) -> Error {
    if stopped(&source) { Error::Stopped } else { other(source) }
}

impl From<QmpError> for Error {
    fn from(err: QmpError) -> Self {
        match err {
            QmpError::Io(source) => map_io(source, |source| Self::Qmp(QmpError::Io(source))),
            other => Self::Qmp(other),
        }
    }
}

/// Attaches context to I/O errors, mapping a set [`Stop`] to [`Error::Stopped`].
trait Context<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T, Error>;
}

impl<T> Context<T> for io::Result<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T, Error> {
        self.map_err(|source| map_io(source, |source| Error::Io { what: what(), source }))
    }
}

/// Maps a [`Deadline`] wait result: a set [`Stop`] becomes [`Error::Stopped`], any other failure
/// (timeout) becomes `on_timeout`.
pub(crate) fn or_timeout(
    result: io::Result<()>,
    on_timeout: impl FnOnce() -> Error,
) -> Result<(), Error> {
    result.map_err(|source| map_io(source, |_| on_timeout()))
}

/// How many update or factory starts in a row may end without having completed before the
/// machine gives up: the unit would go on restarting into them.
pub const MAX_FRUITLESS_STARTS: u32 = 3;

/// How a machine ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// The guest powered off, or QEMU exited otherwise.
    Exited(ExitStatus),
    /// The emulation gave up, for the reason given: a failed update or factory loading, a
    /// start that couldn't be made.
    Failed(String),
}

impl std::fmt::Display for End {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            End::Exited(status) => write!(f, "QEMU exited ({status})"),
            End::Failed(reason) => f.write_str(reason),
        }
    }
}

/// Record of a start that has just ended (on transition to the next start, or when the machine
/// ended or was stopped), together with the paths of its serial and QEMU logs after any rotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndedStart {
    /// What the start's console announced before it ended.
    pub said: Said,
    /// Path to this ended start's serial console log (accounting for log rotation).
    pub serial_log: PathBuf,
    /// Path to this ended start's QEMU stdout/stderr log (accounting for log rotation).
    pub qemu_log: PathBuf,
}

/// Where a machine is: running a start, or ended.
enum State {
    Running(Box<Start>),
    Ended(End),
}

/// A running machine. Dropping it stops QEMU.
pub struct Machine {
    /// What each of the machine's starts is made from.
    setup: Setup,
    coding: Option<CodingReport>,
    endpoints: Endpoints,
    /// The current start (the unit's current boot), or how the machine ended.
    state: State,
    /// What the current start's console said, as of the last [`poll`](Self::poll).
    said: Said,
    /// The start that most recently ended, waiting for
    /// [`take_ended_start`](Self::take_ended_start).
    last_ended: Option<EndedStart>,
    /// Update or factory starts in a row that ended without completing.
    fruitless_starts: u32,
    /// Why the machine is silent though its sound was to go to the host.
    silenced: Option<String>,
    /// Why the machine fell back to software rendering though host-GPU rendering was preferred.
    gpu_fallback: Option<String>,
    /// The run directory's lock, held for the machine's whole life (and released after QEMU
    /// has stopped: fields drop after [`Drop::drop`]).
    _lock: RunDirLock,
}

impl Machine {
    /// Prepares the run directory (initramfs, NAND image if missing, checked otherwise) and starts
    /// QEMU.
    ///
    /// Fails with [`Error::MachineInUse`] while another program runs a machine in the same run
    /// directory. Otherwise a QEMU still running from an earlier start (its host program having
    /// crashed) is ended first. The machine serves free ports unless the configuration fixes
    /// them; it fails without starting QEMU if one of those is in use.
    ///
    /// A machine whose sound goes to the host starts silent when the host's sound system can't
    /// play it (QEMU then ends at once): [`Machine::silenced`] says why. Likewise, under
    /// [`Gpu::Auto`] a machine falls back to software rendering when the host lacks a usable
    /// `virgl` path or QEMU exits on startup with a host-GPU initialisation error:
    /// [`Machine::gpu_fallback`] says why.
    ///
    /// The system it boots is the host's choice as the unit's bootloader (see [`bootloader`]);
    /// the guest's restarts start QEMU again, each with its own choice. Setting `cancel` cuts
    /// startup short at its next slice; once running, the machine owns its own [`Stop`] exposed
    /// through [`stop_handle`](Self::stop_handle).
    pub fn start(
        config: &MachineConfig,
        backend: &QemuBackend,
        cancel: &Stop,
    ) -> Result<Self, Error> {
        if cancel.is_stopped() {
            return Err(Error::Stopped);
        }
        let accel = accel::resolve_usermode_accel(backend)?;
        let resolved = config.gpu.check_supported(backend)?;
        let mut renderer = resolved.renderer;
        let mut driver = config.sound.audio_driver();
        let mut silenced = None;
        let mut gpu_fallback = resolved.fallback;
        // The same calibration must reach every boot, including factory and update restarts.
        let resources = &config.update.resources;
        let (archive, coding) = File::open(resources)
            .and_then(|file| vehicle_calibration(file, &config.coding))
            .context(|| {
                format!("preparing the vehicle calibration from {}", resources.display())
            })?;
        let calibration = GuestFile::new(nac_image::emulation::LANGUAGE_ARCHIVE, archive, 0o644);

        loop {
            if cancel.is_stopped() {
                return Err(Error::Stopped);
            }
            match Self::launch(config, backend, accel, driver, renderer, &calibration, cancel) {
                Ok(mut machine) => {
                    machine.coding = Some(coding);
                    machine.silenced = silenced;
                    machine.gpu_fallback = gpu_fallback;
                    return Ok(machine);
                }
                Err(Error::Exited { status, log }) => {
                    let text = fs::read_to_string(&log).unwrap_or_default();
                    if driver.failed_in(&text) {
                        silenced = Some(format!("the host's sound system ({driver}) didn't start"));
                        driver = AudioDriver::None;
                    } else if config.gpu == Gpu::Auto
                        && let Some(line) = renderer.failed_in(&text)
                    {
                        gpu_fallback = Some(format!("host GPU acceleration didn't start ({line})"));
                        renderer = Renderer::Software;
                    } else {
                        return Err(Error::Exited { status, log });
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// A handle that cuts the running machine's blocking steps (restarts, QMP/console waits, and
    /// [`stop`](Self::stop)) short at their next slice.
    pub fn stop_handle(&self) -> Stop {
        self.setup.stop.clone()
    }

    /// Starts QEMU with the sound played through `driver` and graphics rendered via `renderer`.
    fn launch(
        config: &MachineConfig,
        backend: &QemuBackend,
        accel: HostAccel,
        driver: AudioDriver,
        renderer: Renderer,
        calibration: &GuestFile,
        cancel: &Stop,
    ) -> Result<Self, Error> {
        let run_dir = &config.run_dir;
        fs::create_dir_all(run_dir).context(|| format!("creating {}", run_dir.display()))?;
        let lock = lock_run_dir(run_dir)?;
        let pid_file = config.pid_file_path();
        let ended_stale = end_stale_qemu(&pid_file)?;
        if cancel.is_stopped() {
            return Err(Error::Stopped);
        }
        // QEMU may have to run for the tree: that comes before the ports are chosen, which nothing
        // holds until the first start's QEMU serves them, and before anything of the unit changes.
        let base_tree = device_tree::base_tree(config, backend, Board::HOST, accel, cancel)?;
        let ssh_port = config.atb.then_some(config.ssh_forward).flatten().map(|a| a.port());
        let settle = if ended_stale { Duration::from_secs(5) } else { Duration::ZERO };
        let ports = choose_ports(config.ports, ssh_port, settle, cancel)?;

        if let Some(base) = &config.nand_base {
            if let Some(err) = nand::unusable(base)
                .context(|| format!("checking the base NAND image {}", base.display()))?
            {
                return Err(Error::Io {
                    what: format!("checking the base NAND image {}", base.display()),
                    source: io::Error::new(io::ErrorKind::InvalidData, err),
                });
            }
            qcow2::create_overlay(&config.nand, base)
                .context(|| format!("creating the NAND overlay {}", config.nand.display()))?;
        } else {
            if !config.nand.exists() {
                // A new NAND holds no firmware.
                bootloader::forget_installed(config)
                    .context(|| "forgetting the old NAND".into())?;
            }
            nand::prepare(&config.nand)
                .context(|| format!("preparing the NAND image {}", config.nand.display()))?;
        }
        device_key::create(&config.device_key)
            .context(|| format!("creating the SoC's master key {}", config.device_key.display()))?;
        let emmc = &config.emmc;
        let unusable = emmc.unusable().context(|| format!("reading {}", emmc.image.display()))?;
        if let Some(reason) = unusable {
            return Err(Error::UnusableEmmc { image: emmc.image.clone(), reason });
        }
        if let Some(base) = &emmc.base {
            qcow2::create_overlay(&emmc.image, base)
                .context(|| format!("creating the eMMC overlay {}", emmc.image.display()))?;
        } else {
            emmc::create_image(&emmc.image)
                .context(|| format!("creating the eMMC image {}", emmc.image.display()))?;
        }

        let atb_ports =
            config.atb.then(AtbPorts::free).transpose().context(|| "finding free ports".into())?;
        let endpoints = config.endpoints(ports);
        let mut setup = Setup {
            qemu_log: config.run_dir.join("qemu.log"),
            serial_log: endpoints.serial_log.clone(),
            config: config.clone(),
            backend: backend.clone(),
            ports,
            atb_ports,
            pid_file,
            accel,
            base_tree,
            audio_driver: driver,
            renderer,
            wifi: nac_csr::wifi::Control::new(config.wifi.clone()),
            stop: Stop::default(),
        };
        setup.config.payload.push(calibration.clone());
        let start = Start::spawn(&setup, config.paused, cancel)?;
        Ok(Self {
            setup,
            coding: None,
            endpoints,
            state: State::Running(Box::new(start)),
            said: Said::default(),
            last_ended: None,
            fruitless_starts: 0,
            silenced: None,
            gpu_fallback: None,
            _lock: lock,
        })
    }

    /// Takes the catalogue and ignored overrides for this machine's calibration.
    pub fn take_coding(&mut self) -> Option<CodingReport> {
        self.coding.take()
    }

    /// The hardware accelerator backing the machine.
    pub fn accel(&self) -> HostAccel {
        self.setup.accel
    }

    /// The system the current start boots.
    pub fn boot_mode(&self) -> Option<BootMode> {
        match &self.state {
            State::Running(start) => Some(start.boot.mode),
            State::Ended(_) => None,
        }
    }

    /// The system the current start's `nac-init` announced, as of the last
    /// [`poll`](Self::poll); none once the machine has ended.
    pub fn system(&self) -> Option<System> {
        self.said.system
    }

    /// Takes the [`EndedStart`] recorded when the most recent start transitioned or ended, if any.
    pub fn take_ended_start(&mut self) -> Option<EndedStart> {
        self.last_ended.take()
    }

    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// Why the machine is silent though its sound was to go to the host, if it is.
    pub fn silenced(&self) -> Option<&str> {
        self.silenced.as_deref()
    }

    /// Why the machine fell back to software rendering though host-GPU acceleration was
    /// preferred, if it did.
    pub fn gpu_fallback(&self) -> Option<&str> {
        self.gpu_fallback.as_deref()
    }

    /// The telematics box's buttons and state, where the car has one.
    pub fn atb(&self) -> Option<nac_atb::Control> {
        match &self.state {
            State::Running(start) => start.atb.as_ref().map(nac_atb::TelematicsBox::control),
            State::Ended(_) => None,
        }
    }

    /// Live control handle for the emulated chip's single virtual Wi-Fi network.
    pub fn wifi(&self) -> nac_csr::wifi::Control {
        self.setup.wifi.clone()
    }

    /// QEMU's own output (errors and warnings).
    pub fn qemu_log(&self) -> &Path {
        &self.setup.qemu_log
    }

    /// The process id of QEMU.
    pub fn pid(&self) -> Option<u32> {
        match &self.state {
            State::Running(start) => Some(start.child.id()),
            State::Ended(_) => None,
        }
    }

    /// A QMP session, waiting up to `timeout` for QEMU to listen. Only this machine's QEMU
    /// counts: a session is returned only while it runs.
    pub fn connect_qmp(&mut self, timeout: Duration) -> Result<Qmp, Error> {
        let stop = self.setup.stop.clone();
        self.qmp(Deadline::after(timeout).with_stop(&stop))
    }

    fn qmp(&mut self, deadline: Deadline<'_>) -> Result<Qmp, Error> {
        let addr = self.endpoints.qmp;
        self.retry_until(deadline, Duration::from_millis(200), |deadline| {
            Ok(Qmp::connect(addr, deadline.cap(SLICE))?)
        })
    }

    /// A connection to the system console (see [`Endpoints::serial`]), waiting within `deadline`
    /// for QEMU to listen. QEMU serves one client at a time; a machine started
    /// [paused](MachineConfig::paused) prints nothing before it is [resumed](Self::resume), so
    /// a console connected in between receives the guest's output from its first byte.
    pub fn connect_console(&mut self, deadline: Deadline<'_>) -> Result<TcpStream, Error> {
        let addr = self.endpoints.serial;
        self.retry_until(deadline, Duration::from_millis(100), |deadline| {
            deadline
                .cap(SLICE)
                .connect(addr)
                .context(|| format!("connecting to the console at {addr}"))
        })
    }

    /// Repeats `connect`, `pause` apart, until it succeeds or `deadline` passes (then its last
    /// error counts). Fails as soon as `deadline`'s [`Stop`] is set or QEMU has exited: a server
    /// answering after QEMU exits is not this machine's.
    fn retry_until<T>(
        &mut self,
        deadline: Deadline<'_>,
        pause: Duration,
        mut connect: impl FnMut(Deadline<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        loop {
            if deadline.is_stopped() {
                return Err(Error::Stopped);
            }
            let attempt = connect(deadline);
            if deadline.is_stopped() {
                return Err(Error::Stopped);
            }
            match self.qemu_exited().context(|| "checking on QEMU".into())? {
                Some(End::Exited(status)) => {
                    return Err(Error::Exited { status, log: self.setup.qemu_log.clone() });
                }
                Some(End::Failed(reason)) => return Err(Error::Failed(reason)),
                None => {}
            }
            match attempt {
                Ok(connection) => return Ok(connection),
                Err(err) => or_timeout(deadline.sleep(pause), || err)?,
            }
        }
    }

    /// Starts the CPUs of a machine started [paused](MachineConfig::paused) within `deadline`; a
    /// running machine is left as it is.
    pub fn resume(&mut self, deadline: Deadline<'_>) -> Result<(), Error> {
        self.qmp(deadline)?.resume(deadline)?;
        Ok(())
    }

    /// Saves the display as a PNG at `path` on the host.
    pub fn screenshot(&mut self, path: &Path) -> Result<(), Error> {
        let target =
            std::path::absolute(path).context(|| format!("resolving {}", path.display()))?;
        let stop = self.setup.stop.clone();
        let deadline = Deadline::after(Duration::from_secs(5)).with_stop(&stop);
        self.qmp(deadline)?.screendump(&target.to_string_lossy(), deadline)?;
        Ok(())
    }

    /// Advances the machine without waiting, and returns how it ended once it has. A start
    /// ends with the guest's restart, or with the factory switching the unit off after its
    /// initial loading: the machine then goes on to its next start (see [`bootloader`]) and runs
    /// on. It ends when the guest powers off or QEMU exits otherwise, when an update or the
    /// factory's loading fails, and after [`MAX_FRUITLESS_STARTS`] update or factory starts in a
    /// row that didn't complete. Call it regularly.
    pub fn poll(&mut self) -> io::Result<Option<End>> {
        let State::Running(start) = &mut self.state else { return Ok(self.ended()) };
        let exited = start.child.try_wait()?;
        // Read after the exit check: an exited QEMU has written all it will.
        self.said = start.console.said()?;
        let end = match start.outcome(&self.said, exited) {
            Outcome::Running => return Ok(None),
            Outcome::End(end) => {
                let said = self.said.clone();
                self.record_ended(said, 0, 0);
                end
            }
            Outcome::Next => match self.next_start() {
                Ok(start) => {
                    self.state = State::Running(Box::new(start));
                    return Ok(None);
                }
                Err(end) => end,
            },
        };
        // The end is recorded before the start's QEMU is ended, so a failure to end it doesn't
        // lose why the machine ended.
        self.said = Said::default();
        if let State::Running(mut start) = std::mem::replace(&mut self.state, State::Ended(end)) {
            start.kill()?;
        }
        Ok(self.ended())
    }

    /// Ends the current start after recording what it did, and makes the next one; or the end
    /// of the machine, if it shouldn't go on.
    fn next_start(&mut self) -> Result<Start, End> {
        let State::Running(start) = &mut self.state else { unreachable!("a running machine") };
        let failed =
            |what: &str, err: &dyn std::fmt::Display| End::Failed(format!("{what}: {err}"));
        start.kill().map_err(|err| failed("ending the start", &err))?;
        let ended_said = start.console.said().unwrap_or_else(|_| self.said.clone());
        let progressed = match start.record(&self.setup.config, &ended_said) {
            Ok(progressed) => progressed,
            Err(err) => {
                self.record_ended(ended_said, 0, 0);
                return Err(End::Failed(err.to_string()));
            }
        };
        self.fruitless_starts = if progressed { 0 } else { self.fruitless_starts + 1 };
        if self.fruitless_starts >= MAX_FRUITLESS_STARTS {
            self.record_ended(ended_said, 0, 0);
            return Err(End::Failed(format!(
                "{} update or factory starts in a row didn't complete",
                self.fruitless_starts
            )));
        }
        self.said = Said::default();
        let qemu_len_before = fs::metadata(&self.setup.qemu_log).map(|m| m.len()).unwrap_or(0);
        match Start::spawn(&self.setup, false, &self.setup.stop) {
            Ok(next) => {
                self.record_ended(ended_said, 1, 1);
                Ok(next)
            }
            Err(err) => {
                // `Start::spawn` rotates `serial.log` and later `qemu.log`; pick age 1 when
                // rotated so callers get the ended start's logs.
                let serial_age = u32::from(
                    fs::metadata(&self.setup.serial_log).is_ok_and(|m| m.len() == 0)
                        && start::earlier_log(&self.setup.serial_log, 1).is_file(),
                );
                let qemu_age = u32::from(
                    qemu_len_before > 0
                        && start::earlier_log(&self.setup.qemu_log, 1)
                            .metadata()
                            .is_ok_and(|m| m.len() == qemu_len_before),
                );
                self.record_ended(ended_said, serial_age, qemu_age);
                Err(failed("restarting", &err))
            }
        }
    }

    /// How the machine ended, if it has.
    fn ended(&self) -> Option<End> {
        match &self.state {
            State::Running(_) => None,
            State::Ended(end) => Some(end.clone()),
        }
    }

    /// How the machine ended, or how the current start's QEMU did, without advancing the
    /// machine.
    fn qemu_exited(&mut self) -> io::Result<Option<End>> {
        match &mut self.state {
            State::Ended(end) => Ok(Some(end.clone())),
            State::Running(start) => Ok(start.child.try_wait()?.map(End::Exited)),
        }
    }

    /// Waits for the machine to end, through its starts.
    pub fn wait(&mut self) -> io::Result<End> {
        loop {
            if let Some(end) = self.poll()? {
                return Ok(end);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Stops the machine the way one would switch off a computer with care: has the guest
    /// flush its filesystems through its root shell (best effort; a guest that is still
    /// booting doesn't answer), then asks QEMU to quit over QMP, and kills it if that doesn't
    /// work. Takes up to about ten seconds. The telematics box stops with it.
    ///
    /// The flush only saves the latest changes: the emulated flash is written through to the
    /// disk image, so even a hard stop leaves UBI and UBIFS consistent (see `docs/emulator.md`).
    ///
    /// The pid file goes once QEMU has exited, however it got there.
    pub fn stop(&mut self) -> io::Result<End> {
        let end = self.shut_down();
        // No other start can have written it since: this machine holds the run directory.
        let _ = fs::remove_file(&self.setup.pid_file);
        end
    }

    /// Stops the machine immediately without syncing guest filesystems or waiting for QMP.
    /// The emulated flash is written through to the disk image, so a hard stop still leaves
    /// UBI and UBIFS consistent (see `docs/emulator.md`).
    pub fn kill(&mut self) -> io::Result<End> {
        let end = self.kill_now();
        let _ = fs::remove_file(&self.setup.pid_file);
        end
    }

    fn kill_now(&mut self) -> io::Result<End> {
        let outcome = match &mut self.state {
            State::Ended(end) => return Ok(end.clone()),
            State::Running(start) => start.kill().map(End::Exited),
        };
        match outcome {
            Ok(end) => Ok(self.end_with(end)),
            Err(err) => {
                // Transition to `State::Ended` even on error so `Drop` never runs a sync/QMP
                // `stop()` after a forced kill.
                self.end_with(End::Failed(format!("killing QEMU: {err}")));
                Err(err)
            }
        }
    }

    /// [`stop`](Self::stop) but for the pid file. The machine has ended afterwards, however it
    /// got there: the start's QEMU and the programs on its links are gone.
    fn shut_down(&mut self) -> io::Result<End> {
        if let Some(end) = self.qemu_exited()? {
            return Ok(self.end_with(end));
        }
        if self.setup.stop.is_stopped() {
            return self.kill_now();
        }
        let _ = shell::sync_filesystems(
            self.endpoints.shell,
            Deadline::after(SYNC_TIMEOUT).with_stop(&self.setup.stop),
        );
        if let Some(end) = self.qemu_exited()? {
            return Ok(self.end_with(end));
        }
        if self.setup.stop.is_stopped() {
            return self.kill_now();
        }
        if let State::Running(start) = &self.state {
            start.request_stop_hub();
        }
        let quit_deadline = Deadline::after(Duration::from_secs(2)).with_stop(&self.setup.stop);
        let quit_sent = Qmp::connect(self.endpoints.qmp, quit_deadline)
            .and_then(|mut qmp| qmp.quit(quit_deadline))
            .is_ok();
        if quit_sent
            && let State::Running(start) = &mut self.state
            && let Ok(status) =
                Deadline::after(QUIT_TIMEOUT).with_stop(&self.setup.stop).wait(&mut start.child)
        {
            return Ok(self.end_with(End::Exited(status)));
        }
        self.kill_now()
    }

    /// Records the start that just finished for [`take_ended_start`](Self::take_ended_start).
    fn record_ended(&mut self, said: Said, serial_age: u32, qemu_age: u32) {
        self.last_ended = Some(EndedStart {
            said,
            serial_log: start::earlier_log(&self.setup.serial_log, serial_age),
            qemu_log: start::earlier_log(&self.setup.qemu_log, qemu_age),
        });
    }

    /// Ends the machine with `end`, unless it has ended already; the end that counts.
    fn end_with(&mut self, end: End) -> End {
        if matches!(self.state, State::Running(_)) {
            let prev_said = std::mem::take(&mut self.said);
            if let State::Running(mut start) = std::mem::replace(&mut self.state, State::Ended(end))
            {
                let _ = start.kill();
                let said = start.console.said().unwrap_or(prev_said);
                self.record_ended(said, 0, 0);
            }
        }
        self.ended().expect("ended")
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// A run directory taken for a machine, until this is dropped.
///
/// Dropping it unlocks the file rather than only closing it: on Unix a child process that this
/// program is just starting has a copy of the open file until it runs its own program, and a lock
/// lasts until the last copy is closed. The next machine would find the directory in use.
#[derive(Debug)]
struct RunDirLock(File);

impl Drop for RunDirLock {
    fn drop(&mut self) {
        // Closing the file is what is left if this fails.
        let _ = self.0.unlock();
    }
}

/// Takes the run directory `run_dir` for a machine: an exclusive lock on its lock file. Fails
/// with [`Error::MachineInUse`] while another program, or another machine of this one, holds it.
fn lock_run_dir(run_dir: &Path) -> Result<RunDirLock, Error> {
    let path = run_dir.join(LOCK_FILE);
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .context(|| format!("opening {}", path.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(RunDirLock(lock)),
        Err(TryLockError::WouldBlock) => Err(Error::MachineInUse { run_dir: run_dir.to_owned() }),
        Err(TryLockError::Error(err)) => Err(err).context(|| format!("locking {}", path.display())),
    }
}

/// Ends any stale QEMU left running from an earlier crashed host process in `run_dir` (via its
/// `qemu.pid` file). Callers must already hold an exclusive lock on the directory.
pub fn end_stale_qemu_in_run_dir(run_dir: &Path) -> Result<bool, Error> {
    end_stale_qemu(&run_dir.join("qemu.pid"))
}

/// Ends the QEMU that wrote `pid_file`, if it still runs, and removes the file. Returns whether
/// there was one. The pid file is in the machine's run directory, which the caller holds (see
/// [`lock_run_dir`]), so such a QEMU was started for this machine and outlived its host program,
/// or is the caller's own. Only that very process is ended (see [`os::PidFile`]), never one that
/// has since been given its number.
fn end_stale_qemu(pid_file: &Path) -> Result<bool, Error> {
    let Some(recorded) = read_pid_file(pid_file)? else {
        // Missing, or naming no process.
        return match fs::remove_file(pid_file) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                Err(err).context(|| format!("removing {}", pid_file.display()))
            }
            _ => Ok(false),
        };
    };
    let ended = os::kill_qemu(&recorded).context(|| {
        format!("ending the QEMU (pid {}) left running from {}", recorded.pid, pid_file.display())
    })?;
    fs::remove_file(pid_file).context(|| format!("removing {}", pid_file.display()))?;
    Ok(ended)
}

/// The pid file at `pid_file`, unless it is missing or names no process.
fn read_pid_file(pid_file: &Path) -> Result<Option<os::PidFile>, Error> {
    let read = || Ok::<_, io::Error>((fs::read_to_string(pid_file)?, fs::metadata(pid_file)?));
    let (text, metadata) = match read() {
        Ok(read) => read,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).context(|| format!("reading {}", pid_file.display())),
    };
    // QEMU on Windows overwrites the file without truncating it: only the first line counts.
    let Some(pid) = text.lines().next().and_then(|line| line.trim().parse().ok()) else {
        return Ok(None);
    };
    let written = metadata.modified().context(|| format!("dating {}", pid_file.display()))?;
    Ok(Some(os::PidFile { pid, path: pid_file.to_string_lossy().into_owned(), written }))
}

/// The machine's ports: those the configuration fixes, or free ones. The fixed ones, SSH's (if
/// forwarded) among them, must be free or become so within `settle`; the others were just found
/// free.
fn choose_ports(
    fixed: Option<Ports>,
    ssh_port: Option<u16>,
    settle: Duration,
    stop: &Stop,
) -> Result<Ports, Error> {
    let ports = match fixed {
        Some(ports) => ports,
        None => Ports::free().context(|| "finding free ports".into())?,
    };
    let ssh = ssh_port.map(|port| (port, "SSH"));
    let named = ports.named();
    ensure_distinct(&named.iter().copied().chain(ssh).collect::<Vec<_>>())?;
    let unchecked = fixed.into_iter().flat_map(Ports::named).chain(ssh);
    await_free(&unchecked.collect::<Vec<_>>(), settle, stop)?;
    Ok(ports)
}

/// Refuses port 0 and a port given twice.
fn ensure_distinct(named: &[(u16, &'static str)]) -> Result<(), Error> {
    for (i, &(port, what)) in named.iter().enumerate() {
        if port == 0 {
            return Err(Error::Config(format!("port 0 is not a valid fixed port for {what}")));
        }
        if let Some(&(_, other)) = named[i + 1..].iter().find(|&&(p, _)| p == port) {
            return Err(Error::Config(format!("port {port} is given for both {what} and {other}")));
        }
    }
    Ok(())
}

/// Checks that `ports` can be listened on, waiting up to `settle` for them to be released. QEMU
/// would otherwise fail to start, or the machine's clients reach another emulator.
///
/// Probes always bind `127.0.0.1` (never `0.0.0.0`) so host firewall prompts are not triggered; a
/// loopback probe cannot detect a conflict held exclusively on a non-loopback LAN address.
fn await_free(ports: &[(u16, &'static str)], settle: Duration, stop: &Stop) -> Result<(), Error> {
    let deadline = Deadline::after(settle).with_stop(stop);
    for &(port, what) in ports {
        while TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
            or_timeout(deadline.sleep(Duration::from_millis(200)), || Error::PortInUse {
                port,
                what,
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_in_use_is_reported_until_it_is_released() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let busy = taken.local_addr().unwrap().port();
        let stop = Stop::default();
        let err = await_free(&[(busy, "QMP")], Duration::ZERO, &stop).unwrap_err();
        assert!(matches!(err, Error::PortInUse { port, what: "QMP" } if port == busy), "{err}");
        drop(taken);
        // A child process that another test is just starting may hold a copy for a moment.
        await_free(&[(busy, "QMP")], Duration::from_secs(30), &stop).unwrap();
    }

    #[test]
    fn a_port_given_twice_or_port_0_is_refused() {
        let ports = Ports::free().unwrap();
        let refused = |ports, ssh_port| match choose_ports(
            Some(ports),
            ssh_port,
            Duration::ZERO,
            &Stop::default(),
        ) {
            Err(Error::Config(reason)) => reason,
            other => panic!("{other:?}"),
        };
        let twice = refused(Ports { serial: ports.shell, ..ports }, None);
        assert!(twice.contains("shell and serial console"), "{twice}");
        let twice = refused(ports, Some(ports.qmp));
        assert!(twice.contains("QMP and SSH"), "{twice}");
        assert!(refused(ports, Some(0)).contains("port 0"));
    }

    #[test]
    fn a_busy_ssh_port_is_reported_while_the_other_ports_are_free_ones() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let busy = taken.local_addr().unwrap().port();
        let choose = |ssh_port| choose_ports(None, ssh_port, Duration::ZERO, &Stop::default());
        let err = choose(Some(busy)).unwrap_err();
        assert!(matches!(err, Error::PortInUse { port, what: "SSH" } if port == busy), "{err}");
        choose(None).unwrap();
    }

    #[test]
    fn a_busy_fixed_port_is_reported() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        // The first port checked, so no other one can be reported instead.
        let shell = taken.local_addr().unwrap().port();
        let ports = Ports { shell, ..Ports::free().unwrap() };
        assert_eq!(ports.named()[0].0, shell);
        let err = choose_ports(Some(ports), None, Duration::ZERO, &Stop::default()).unwrap_err();
        assert!(matches!(err, Error::PortInUse { port, .. } if port == shell), "{err}");
    }

    #[test]
    fn a_run_directory_is_held_by_one_machine_at_a_time() {
        let dir = std::env::temp_dir().join(format!("nac-emu-lock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let first = lock_run_dir(&dir).unwrap();
        let err = lock_run_dir(&dir).unwrap_err();
        assert!(matches!(&err, Error::MachineInUse { run_dir } if *run_dir == dir), "{err}");
        // As in a child process that is just starting.
        let copy = first.0.try_clone().unwrap();
        drop(first);
        drop(lock_run_dir(&dir).unwrap());
        drop(copy);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stale_pid_file_of_another_program_is_just_removed() {
        let dir = std::env::temp_dir().join(format!("nac-emu-pid-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("qemu.pid");
        assert!(!end_stale_qemu(&pid_file).unwrap(), "no file");

        // This test process is no QEMU; the trailing line is what Windows QEMU leaves behind.
        fs::write(&pid_file, format!("{}\n99\n", std::process::id())).unwrap();
        let recorded = read_pid_file(&pid_file).unwrap().unwrap();
        assert_eq!(recorded.pid, std::process::id());
        assert!(!end_stale_qemu(&pid_file).unwrap());
        assert!(!pid_file.exists());

        fs::write(&pid_file, "garbage").unwrap();
        assert!(read_pid_file(&pid_file).unwrap().is_none());
        assert!(!end_stale_qemu(&pid_file).unwrap());
        assert!(!pid_file.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
