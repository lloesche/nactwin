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
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use nac_emu::{GuestFile, MachineConfig, QemuBackend, Sound, Update};
use nac_image::boot::{DIRANA_DAEMON_PATH, GNSS_DAEMON_PATH, LVDS_DAEMON_PATH, VUC_DAEMON_PATH};
use nac_link::Traffic;
use nac_vuc::config::VucConfig;
use nac_vuc::controller::{SHUTDOWN_TIMEOUT, VISUAL_OFF_TIMEOUT};
use nac_vuc::host::{Abort, SwitchOff};

use super::{Endpoints, Launcher, Machine, MachineError, MachineState, embedded};
use crate::car::{BroadcastSource, Car, CarLinks, CarSettings};
use crate::error_chain;
use crate::firmware::BootImage;
use crate::settings::EffectiveSettings;
use nac_image::update::System;

/// The environment variable naming the runtime folder, for development runs.
pub const RUNTIME_ENV: &str = "NACTWIN_RUNTIME";

/// Subdirectory inside a machine folder that holds the emulator's per-run logs and runtime files.
pub const RUN_DIR: &str = "run";

/// Where QEMU, the guest kernel and the guest components are.
///
/// The folder holds `zImage`, `nac-init`, `payload/` (files for the guest, by their guest
/// path, e.g. `payload/usr/lib/libwlxs-sw-output.so`), the emulated components' daemons
/// `nac-vucd` (the vehicle controller), `nac-lvdsd` (the touchscreen's LVDS back-channel),
/// `nac-gnssd` (the GNSS receiver) and `nac-diranad` (the Dirana3: AM/FM tuners and audio DSP),
/// installed where the emulation overlay runs them, and optionally `qemu/` with a QEMU
/// build (`qemu-system-arm`, `.exe` on Windows). Without one, `qemu-system-arm` is taken from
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
        for file in ["zImage", "nac-init"] {
            if !dir.join(file).is_file() {
                return Err(MachineError::NotFound(format!(
                    "{} has no {file} (see --runtime)",
                    dir.display()
                )));
            }
        }
        let bundled =
            dir.join("qemu").join(format!("qemu-system-arm{}", std::env::consts::EXE_SUFFIX));
        let qemu_path = if bundled.is_file() { bundled } else { "qemu-system-arm".into() };
        Ok(Self { qemu: QemuBackend::Native { qemu_path }, dir, _in_use: in_use })
    }

    /// Runs QEMU in a WSL distribution instead of the bundled or installed one.
    pub fn with_wsl(self, distro: impl Into<String>) -> Self {
        Self { qemu: QemuBackend::Wsl { distro: distro.into() }, ..self }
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
    /// The unit's sound plays on the PC (else nowhere).
    sound: bool,
    broadcast: Option<BroadcastSource>,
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
            sound: true,
            broadcast,
        }
    }

    /// Machines whose sound plays nowhere (test runs).
    pub fn quiet(self) -> Self {
        Self { sound: false, ..self }
    }

    /// Machines for a car without a telematics box.
    pub fn without_telematics_box(self) -> Self {
        Self { telematics_box: false, ..self }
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
            self.runtime.dir.join("zImage"),
            self.runtime.dir.join("nac-init"),
            &image.rootfs,
            dir.join("nand.img"),
            update,
            dir.join(RUN_DIR),
        );
        config.emmc.maps = image.maps.clone();
        config.atb = self.telematics_box;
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
    ) -> Result<Box<dyn Machine>, MachineError> {
        let mut config = self.config(image)?;
        config.vuc = VucConfig { watchdog: settings.watchdog };
        config.paused = true;
        let mut notices = renew_unusable_nand(&config.nand)?;
        notices.extend(renew_unusable_emmc(&config.emmc)?);
        log::info!("starting QEMU ({:?}) for {}", self.runtime.qemu, image.rootfs.display());
        let launch_error = |err: nac_emu::Error| MachineError::Launch(error_chain(&err));
        let mut machine =
            nac_emu::Machine::start(&config, &self.runtime.qemu).map_err(launch_error)?;
        if let Some(reason) = machine.silenced() {
            notices.push(format!("Sound is off: {reason}."));
        }
        if let Some(reason) = machine.gpu_fallback() {
            notices.push(format!("Using software graphics: {reason}."));
        }
        let console = machine
            .connect_console(CONSOLE_TIMEOUT)
            .inspect_err(|err| log::warn!("the console misses the start: {}", error_chain(err)))
            .ok();
        machine.resume().map_err(launch_error)?;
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
        };
        let telematics_box = machine.atb();
        log::info!("the car is parked at {:?}", settings.place);
        let car_settings = CarSettings {
            place: settings.place,
            broadcast: self.broadcast.as_ref().map(|b| b.settings(&settings.radio_sound)),
        };
        let car = Car::start(
            &car_settings,
            CarLinks { position: started.position, radio: started.radio },
        );
        Ok(Box::new(QemuMachine {
            telematics_box,
            _car: car,
            vuc_traffic,
            run: Run::Running(Box::new(machine)),
            endpoints,
            console,
            notices,
            stop_reason: "stopped",
            abort_switch_off: Abort::default(),
            abort_holdup: Abort::default(),
        }))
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

struct QemuMachine {
    run: Run,
    telematics_box: Option<nac_atb::Control>,
    /// Where the car is, and what its radio receives; they end with the machine.
    _car: Car,
    /// What the host's connections to the VUC link carry (see [`Launcher::launch`]).
    vuc_traffic: Arc<Traffic>,
    endpoints: Endpoints,
    console: Option<TcpStream>,
    /// See [`Machine::take_notices`].
    notices: Vec<String>,
    /// Why the machine ended, once it has been told to.
    stop_reason: &'static str,
    /// Cuts a switch-off short (see [`Machine::stop`]).
    abort_switch_off: Abort,
    /// Cuts the hold-up of a failing supply short: the app is closing.
    abort_holdup: Abort,
}

/// Where a machine is in its life.
enum Run {
    Running(Box<nac_emu::Machine>),
    /// Stopping on a thread of its own: it takes seconds, and the UI mustn't wait.
    Stopping(thread::JoinHandle<()>),
    /// Stopping is done (or the thread is gone).
    Stopped,
}

impl Machine for QemuMachine {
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
        self.telematics_box.clone()
    }

    /// The production system has started: what the machine was started with is installed.
    /// The machine's own record is the authoritative one (`nac_emu::bootloader`, written when
    /// the update completes); the host starts the production system only once that record
    /// matches the firmware, so the app's record follows from it.
    fn install_complete(&mut self) -> bool {
        self.system() == Some(System::Production)
    }

    fn system(&mut self) -> Option<System> {
        match &mut self.run {
            Run::Running(machine) => machine.system(),
            Run::Stopping(_) | Run::Stopped => None,
        }
    }

    fn state(&mut self) -> MachineState {
        match &mut self.run {
            Run::Running(machine) => match machine.poll() {
                Ok(None) => MachineState::Running,
                Ok(Some(nac_emu::End::Exited(status))) => MachineState::Exited {
                    reason: format!("QEMU exited ({status}); see {}", machine.qemu_log().display()),
                },
                Ok(Some(nac_emu::End::Failed(reason))) => MachineState::Exited { reason },
                Err(err) => MachineState::Exited { reason: format!("lost track of QEMU: {err}") },
            },
            Run::Stopping(stopper) if !stopper.is_finished() => MachineState::Running,
            Run::Stopping(_) | Run::Stopped => {
                self.join_stopper();
                MachineState::Exited { reason: self.stop_reason.into() }
            }
        }
    }

    /// Stops QEMU without a shutdown, as a supply that fails does; a switch-off in progress is
    /// cut short, and the supply fails then.
    fn stop(&mut self) {
        self.abort_switch_off.abort();
        self.stop_after(PowerDown::SupplyFails);
    }

    /// Switches the ignition off through the VUC link and waits for the firmware to shut down
    /// before the power is cut (stopping QEMU), as the car does.
    fn switch_off(&mut self) {
        if matches!(self.run, Run::Running(_)) {
            self.stop_reason = "switched off";
        }
        self.stop_after(PowerDown::SwitchOff);
    }
}

/// How a machine's power goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PowerDown {
    /// The ignition goes off, and the power once the firmware has shut down.
    SwitchOff,
    /// The supply fails, without a shutdown.
    SupplyFails,
}

impl QemuMachine {
    /// Stops QEMU on a thread of its own, the power going as `power_down` says. Wherever the
    /// firmware hasn't shut down, its supply fails first (see [`fail_supply`]).
    fn stop_after(&mut self, power_down: PowerDown) {
        let run = std::mem::replace(&mut self.run, Run::Stopped);
        let Run::Running(mut machine) = run else {
            self.run = run;
            return;
        };
        let vuc = self.endpoints.vuc.map(|addr| (addr, Arc::clone(&self.vuc_traffic)));
        let (abort_switch_off, abort_holdup) =
            (self.abort_switch_off.clone(), self.abort_holdup.clone());
        let stopper = thread::Builder::new().name("stop-qemu".into()).spawn(move || {
            if let Some((vuc, traffic)) = vuc {
                let shut_down = power_down == PowerDown::SwitchOff
                    && switch_off(vuc, &abort_switch_off, Arc::clone(&traffic));
                if !shut_down {
                    fail_supply(vuc, &abort_holdup, traffic);
                }
            }
            if let Err(err) = machine.stop() {
                log::warn!("stopping QEMU: {err}");
            }
        });
        match stopper {
            Ok(stopper) => self.run = Run::Stopping(stopper),
            // Without a thread, stop here (the machine was moved into the failed closure and
            // stops as it is dropped).
            Err(err) => log::warn!("stopping QEMU in the background: {err}"),
        }
    }

    fn join_stopper(&mut self) {
        if let Run::Stopping(stopper) = std::mem::replace(&mut self.run, Run::Stopped) {
            let _ = stopper.join();
        }
    }
}

impl Drop for QemuMachine {
    /// Waits for a stop in progress, cutting a switch-off and a hold-up short: the app is
    /// closing. A running machine stops as it is dropped.
    fn drop(&mut self) {
        self.abort_switch_off.abort();
        self.abort_holdup.abort();
        self.join_stopper();
    }
}

/// How long the firmware may take to shut down once the ignition is off: as long as the VUC
/// gives it (see `nac_vuc::controller`), and a margin.
const SWITCH_OFF_TIMEOUT: Duration =
    VISUAL_OFF_TIMEOUT.saturating_add(SHUTDOWN_TIMEOUT).saturating_add(Duration::from_secs(5));

/// How long the supply holds up below the head unit's low-voltage threshold before the power is
/// gone. On the unit that is milliseconds; the emulated firmware needs longer to tell its
/// lifecycle manager.
const SUPPLY_HOLDUP: Duration = Duration::from_secs(2);

/// Switches off the ignition of the VUC at `vuc` and waits for the firmware to shut down, unless
/// `abort` cuts it short: whether it did. Whatever happens, the power is cut next.
fn switch_off(vuc: SocketAddr, abort: &Abort, traffic: Arc<Traffic>) -> bool {
    let outcome = nac_vuc::host::switch_off(vuc, SWITCH_OFF_TIMEOUT, abort, traffic);
    match &outcome {
        Ok(SwitchOff::PoweredOff) => log::info!("the head unit has shut down"),
        Ok(SwitchOff::TimedOut) => log::warn!("the head unit didn't shut down in time"),
        Ok(SwitchOff::Closed) => log::warn!("the VUC link closed before the shutdown ended"),
        Err(err) => log::warn!("switching off through the VUC link: {err}"),
    }
    matches!(outcome, Ok(SwitchOff::PoweredOff))
}

/// Lets the supply of the machine whose VUC is at `vuc` fail: its low-voltage detector reports
/// undervoltage, and the firmware has [`SUPPLY_HOLDUP`] before the power is cut, unless `abort`
/// cuts it short. A VUC that doesn't answer (not running yet, or the machine gone) gets no
/// hold-up.
fn fail_supply(vuc: SocketAddr, abort: &Abort, traffic: Arc<Traffic>) {
    match nac_vuc::host::supply_fails(vuc, SUPPLY_HOLDUP, abort, traffic) {
        Ok(()) => log::info!("the supply failed: the head unit lost its power"),
        Err(err) => log::warn!("reporting undervoltage through the VUC link: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        std::fs::write(dir.join("zImage"), b"k").unwrap();
        std::fs::write(dir.join("nac-init"), b"i").unwrap();
        std::fs::create_dir_all(dir.join("payload/usr/lib")).unwrap();
        std::fs::write(dir.join("payload/usr/lib/plugin.so"), b"so").unwrap();

        let runtime = Runtime::locate(Some(&dir), &dir).unwrap();
        assert_eq!(runtime.qemu, QemuBackend::Native { qemu_path: "qemu-system-arm".into() });
        let payload = runtime.payload().unwrap();
        assert_eq!(payload, [GuestFile::new("/usr/lib/plugin.so", b"so".to_vec(), 0o755)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_machine_keeps_its_nand_and_emmc_in_its_folder_across_versions() {
        let dir = temp_dir("versions");
        std::fs::write(dir.join("zImage"), b"k").unwrap();
        std::fs::write(dir.join("nac-init"), b"i").unwrap();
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
        };
        let nand = |version| launcher.config(&image(version)).unwrap().nand;
        assert_eq!(nand(Some("21.08.90.52 NAC")), Path::new("machine/nand.img"));
        assert_eq!(nand(Some("21.09")), Path::new("machine/nand.img"), "an update, same unit");
        let emmc = launcher.config(&image(None)).unwrap().emmc;
        assert_eq!(emmc.image, Path::new("machine/emmc.img"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
