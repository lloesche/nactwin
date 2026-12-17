//! Machines run by QEMU through `nac-emu`.
//!
//! The emulator's runtime — QEMU, the guest kernel, the initramfs init (`nac-init`) and the
//! guest components shipped into the firmware — lives in one folder, see [`Runtime`]. Each
//! firmware version gets its own emulated NAND and eMMC in the data folder, so the state of one
//! version's unit (settings, persistence) survives restarts and doesn't leak into another's.

use std::fs::File;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use nac_emu::{Emmc, GuestFile, MachineConfig, QemuBackend};
use nac_image::boot::{LVDS_DAEMON_PATH, VUC_DAEMON_PATH};
use nac_vuc::controller::{SHUTDOWN_TIMEOUT, VISUAL_OFF_TIMEOUT};
use nac_vuc::host::{Abort, SwitchOff};

use super::{Endpoints, Launcher, Machine, MachineError, MachineState, embedded};
use crate::error_chain;
use crate::firmware::BootImage;

/// The environment variable naming the runtime folder, for development runs.
pub const RUNTIME_ENV: &str = "NACTWIN_RUNTIME";

/// Where QEMU, the guest kernel and the guest components are.
///
/// The folder holds `zImage`, `nac-init`, `payload/` (files for the guest, by their guest
/// path, e.g. `payload/usr/lib/libwlxs-sw-output.so`), the emulated components' daemons
/// `nac-vucd` (the vehicle controller) and `nac-lvdsd` (the touchscreen's LVDS back-channel),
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
        for (daemon, guest) in [("nac-vucd", VUC_DAEMON_PATH), ("nac-lvdsd", LVDS_DAEMON_PATH)] {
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
    data_dir: PathBuf,
    telematics_box: bool,
}

impl QemuLauncher {
    /// Machines keep their NAND and eMMC images and logs below `data_dir/machines/`. They have
    /// a telematics box, as most cars of the unit's time do (see
    /// [`without_telematics_box`](Self::without_telematics_box)).
    pub fn new(runtime: Runtime, data_dir: impl Into<PathBuf>) -> Self {
        Self { runtime, data_dir: data_dir.into(), telematics_box: true }
    }

    /// Machines for a car without a telematics box.
    pub fn without_telematics_box(self) -> Self {
        Self { telematics_box: false, ..self }
    }

    fn config(&self, image: &BootImage) -> Result<MachineConfig, MachineError> {
        let name = image.version.as_deref().map_or_else(|| "default".to_owned(), file_name_safe);
        let dir = self.data_dir.join("machines").join(name);
        let mut config = MachineConfig::new(
            self.runtime.dir.join("zImage"),
            self.runtime.dir.join("nac-init"),
            &image.rootfs,
            dir.join("nand.img"),
            dir.join("run"),
        );
        config.emmc = Some(Emmc::new(dir.join("emmc.img"), &image.datastore));
        config.atb = self.telematics_box;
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
    fn launch(&self, image: &BootImage) -> Result<Box<dyn Machine>, MachineError> {
        let mut config = self.config(image)?;
        config.paused = true;
        let notices = match &config.emmc {
            Some(emmc) => renew_unusable_emmc(emmc)?,
            None => Vec::new(),
        };
        log::info!("starting QEMU ({:?}) for {}", self.runtime.qemu, image.rootfs.display());
        let launch_error = |err: nac_emu::Error| MachineError::Launch(error_chain(&err));
        let mut machine =
            nac_emu::Machine::start(&config, &self.runtime.qemu).map_err(launch_error)?;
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
        };
        let telematics_box = machine.atb();
        Ok(Box::new(QemuMachine {
            telematics_box,
            run: Run::Running(Box::new(machine)),
            endpoints,
            console,
            notices,
            stop_reason: "stopped",
            abort_switch_off: Abort::default(),
        }))
    }
}

/// Replaces an eMMC image the guest would refuse (one of an earlier emulator's layout) by a
/// blank one, and says so: the unit's eMMC state is lost, the read-only datastore is filled
/// again from the firmware at this boot. Nothing for a usable image.
fn renew_unusable_emmc(emmc: &Emmc) -> Result<Vec<String>, MachineError> {
    let failed = |err: std::io::Error| {
        MachineError::Launch(format!("checking the eMMC image {}: {err}", emmc.image.display()))
    };
    let Some(reason) = emmc.unusable().map_err(failed)? else { return Ok(Vec::new()) };
    emmc.reset().map_err(failed)?;
    log::warn!("eMMC image {} replaced: {reason}", emmc.image.display());
    Ok(vec![format!(
        "The unit's eMMC was reset: its image was made for an earlier version of the emulator \
         ({reason}). The datastore is installed again from the firmware at this boot; what the \
         unit had stored on its eMMC (navigation and phone data, crash reports) is gone."
    )])
}

/// How long a starting QEMU may take to serve the console.
const CONSOLE_TIMEOUT: Duration = Duration::from_secs(20);

struct QemuMachine {
    run: Run,
    telematics_box: Option<nac_atb::Control>,
    endpoints: Endpoints,
    console: Option<TcpStream>,
    /// See [`Machine::take_notices`].
    notices: Vec<String>,
    /// Why the machine ended, once it has been told to.
    stop_reason: &'static str,
    /// Cuts a switch-off short (see [`Machine::stop`]).
    abort_switch_off: Abort,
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

    fn state(&mut self) -> MachineState {
        match &mut self.run {
            Run::Running(machine) => match machine.try_wait() {
                Ok(None) => MachineState::Running,
                Ok(Some(status)) => MachineState::Exited {
                    reason: format!("QEMU exited ({status}); see {}", machine.qemu_log().display()),
                },
                Err(err) => MachineState::Exited { reason: format!("lost track of QEMU: {err}") },
            },
            Run::Stopping(stopper) if !stopper.is_finished() => MachineState::Running,
            Run::Stopping(_) | Run::Stopped => {
                self.join_stopper();
                MachineState::Exited { reason: self.stop_reason.into() }
            }
        }
    }

    /// Stops QEMU; a switch-off in progress is cut short.
    fn stop(&mut self) {
        self.abort_switch_off.abort();
        self.stop_after(None);
    }

    /// Switches the ignition off through the VUC link and waits for the firmware to shut down
    /// before the power is cut (stopping QEMU), as the car does.
    fn switch_off(&mut self) {
        if matches!(self.run, Run::Running(_)) {
            self.stop_reason = "switched off";
        }
        self.stop_after(self.endpoints.vuc);
    }
}

impl QemuMachine {
    /// Stops QEMU on a thread of its own, first switching off the ignition of the VUC at
    /// `vuc`, if given, and waiting for the firmware to shut down.
    fn stop_after(&mut self, vuc: Option<SocketAddr>) {
        let run = std::mem::replace(&mut self.run, Run::Stopped);
        let Run::Running(mut machine) = run else {
            self.run = run;
            return;
        };
        let abort = self.abort_switch_off.clone();
        let stopper = thread::Builder::new().name("stop-qemu".into()).spawn(move || {
            if let Some(vuc) = vuc {
                switch_off(vuc, &abort);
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
    /// Waits for a stop in progress, cutting a switch-off short; a running machine stops as it
    /// is dropped.
    fn drop(&mut self) {
        self.abort_switch_off.abort();
        self.join_stopper();
    }
}

/// How long the firmware may take to shut down once the ignition is off: as long as the VUC
/// gives it (see `nac_vuc::controller`), and a margin.
const SWITCH_OFF_TIMEOUT: Duration =
    VISUAL_OFF_TIMEOUT.saturating_add(SHUTDOWN_TIMEOUT).saturating_add(Duration::from_secs(5));

/// Switches off the ignition of the VUC at `vuc` and waits for the firmware to shut down, unless
/// `abort` cuts it short. Whatever happens, the power is cut next.
fn switch_off(vuc: SocketAddr, abort: &Abort) {
    match nac_vuc::host::switch_off(vuc, SWITCH_OFF_TIMEOUT, abort) {
        Ok(SwitchOff::PoweredOff) => log::info!("the head unit has shut down"),
        Ok(SwitchOff::TimedOut) => log::warn!("the head unit didn't shut down in time"),
        Ok(SwitchOff::Closed) => log::warn!("the VUC link closed before the shutdown ended"),
        Err(err) => log::warn!("switching off through the VUC link: {err}"),
    }
}

/// A firmware version as a folder name.
fn file_name_safe(version: &str) -> String {
    version.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' }).collect()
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
    fn each_firmware_version_gets_its_own_nand_and_emmc() {
        let dir = temp_dir("versions");
        std::fs::write(dir.join("zImage"), b"k").unwrap();
        std::fs::write(dir.join("nac-init"), b"i").unwrap();
        let launcher = QemuLauncher::new(Runtime::locate(Some(&dir), &dir).unwrap(), "data");
        let image = |version: Option<&str>| BootImage {
            rootfs: "rootfs.fsn".into(),
            datastore: "datastore.tar".into(),
            maps: None,
            version: version.map(str::to_owned),
        };
        let nand = |version| launcher.config(&image(version)).unwrap().nand;
        assert_eq!(
            nand(Some("21.08.90.52 NAC")),
            Path::new("data/machines/21.08.90.52_NAC/nand.img")
        );
        assert_eq!(nand(None), Path::new("data/machines/default/nand.img"));
        let emmc = launcher.config(&image(Some("21.08"))).unwrap().emmc.unwrap();
        assert_eq!(emmc.image, Path::new("data/machines/21.08/emmc.img"));
        assert_eq!(emmc.datastore, Path::new("datastore.tar"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
