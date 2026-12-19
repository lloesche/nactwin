//! One start of the machine: the system the host, as the unit's bootloader, chooses for it, the
//! QEMU that boots it, and the programs on QEMU's other links for as long as it runs. A machine
//! goes through a start per boot of the unit (see [`crate::bootloader`]).

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::Duration;

use nac_factory::Station;
use nac_image::bootloader::{Boot, BootMode};
use nac_link::deadline::{Deadline, SLICE, Stop};

use crate::atb::{self, AtbPorts};
use crate::bootloader::{Choice, Installed};
use crate::console::{ConsoleWatch, Ending, Said};
use crate::csr::{self, CsrPort};
use crate::gpu::Renderer;
use crate::machine::{self, MachineConfig, Ports, QemuPaths};
use crate::qmp::Qmp;
use crate::sound::AudioDriver;
use crate::{
    Context, End, Error, QEMU_START_TIMEOUT, QemuBackend, bootloader, device_tree, end_stale_qemu,
    factory, or_timeout, os,
};

/// What each of a machine's starts is made from: its configuration and how its QEMU runs.
pub(crate) struct Setup {
    pub config: MachineConfig,
    pub backend: QemuBackend,
    pub ports: Ports,
    pub atb_ports: Option<AtbPorts>,
    pub paths: QemuPaths,
    pub qemu_log: PathBuf,
    pub serial_log: PathBuf,
    /// QEMU's pid file, on the host and as QEMU names it: how a QEMU in WSL is ended.
    pub pid_file: PathBuf,
    pub qemu_pid_file: String,
    pub audio_driver: AudioDriver,
    pub renderer: Renderer,
    /// Shared cancellation flag: once set, startup, restarts and shutdown end at the next slice.
    pub stop: Stop,
}

/// A running start. Dropped, it ends its QEMU (where it still runs) and the programs on its
/// links: a start that fails half-way leaves nothing running.
pub(crate) struct Start {
    pub boot: Boot,
    /// The firmware the start was chosen for: what it installs, if it is an update.
    firmware: Installed,
    pub child: Child,
    /// What the guest said on its console during this start.
    pub console: ConsoleWatch,
    pub atb: Option<nac_atb::TelematicsBox>,
    factory: Option<Station>,
    /// How the factory station failed, once it has.
    station_failure: Option<String>,
    backend: QemuBackend,
    pid_file: PathBuf,
    qemu_pid_file: String,
    _kill_on_exit: os::KillOnExit,
}

/// What a start comes to, as of now.
pub(crate) enum Outcome {
    Running,
    /// It has ended as the unit's starts do (a restart, the factory switching the unit off):
    /// the machine goes on to its next start.
    Next,
    /// It has ended the machine.
    End(End),
}

impl Start {
    /// Chooses the start's system, starts QEMU for it (`paused`, where asked) and the
    /// programs on its links: the factory station in a factory loading start, the telematics
    /// box where the car has one, and the Bluetooth and Wi-Fi chip.
    pub fn spawn(setup: &Setup, paused: bool, stop: &Stop) -> Result<Self, Error> {
        if stop.is_stopped() {
            return Err(Error::Stopped);
        }
        let config = &setup.config;
        let Choice { mode, firmware } =
            bootloader::choose(config).context(|| "choosing the system to start".into())?;
        let boot = Boot { mode, reason: config.run_reason };
        // The factory loads the unit outside a car: no telematics box.
        let atb_ports = setup.atb_ports.filter(|_| mode != BootMode::FactoryLoad);
        let factory_port = (mode == BootMode::FactoryLoad)
            .then(factory::free_port)
            .transpose()
            .context(|| "finding a free port".into())?;
        let csr_port = CsrPort::free().context(|| "finding a free port".into())?;

        // Whatever can fail before QEMU runs does so first. The station connects to the link
        // once QEMU serves it.
        let atb_log = atb_ports.map(|_| create(&config.atb_log_path())).transpose()?;
        let csr_log = create_log(&config.csr_log_path())?;
        let factory = factory_port
            .map(|port| {
                let log = create(&config.factory_log_path())?;
                factory::start(port, &config.update.resources, log)
                    .context(|| "starting the factory station".into())
            })
            .transpose()?;
        // QEMU writes the console log afresh; begun before it starts, an earlier start's words
        // can't be taken for this one's.
        create_log(&setup.serial_log)?;
        let (child, kill_on_exit) =
            spawn_qemu(setup, boot, paused, atb_ports, factory_port, csr_port, stop)?;
        // From here on, a failure drops `start`, which ends its QEMU.
        let mut start = Self {
            boot,
            firmware,
            child,
            console: ConsoleWatch::new(&setup.serial_log),
            atb: None,
            factory,
            station_failure: None,
            backend: setup.backend.clone(),
            pid_file: setup.pid_file.clone(),
            qemu_pid_file: setup.qemu_pid_file.clone(),
            _kill_on_exit: kill_on_exit,
        };
        // An audio driver or host-GPU backend (`egl-headless` / `virgl`) that fails ends QEMU
        // before it serves QMP; a client on the box's USB redirection before QEMU has finished
        // starting makes it crash.
        if setup.audio_driver != AudioDriver::None
            || setup.renderer == Renderer::Virgl
            || atb_ports.is_some()
        {
            start.wait_for_qemu(setup, stop)?;
        }
        if stop.is_stopped() {
            return Err(Error::Stopped);
        }
        if let (Some(ports), Some(log)) = (atb_ports, atb_log) {
            let atb = atb::start(ports, log).context(|| "starting the telematics box".into())?;
            start.atb = Some(atb);
        }
        // The chip serves its link until this start's QEMU ends it.
        csr::start(csr_port, csr_log).context(|| "starting the Bluetooth and Wi-Fi chip".into())?;
        Ok(start)
    }

    /// Waits until QEMU serves QMP: it has finished starting. A client on the box's USB
    /// redirection before that makes QEMU crash.
    fn wait_for_qemu(&mut self, setup: &Setup, stop: &Stop) -> Result<(), Error> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], setup.ports.qmp));
        let deadline = Deadline::after(QEMU_START_TIMEOUT).with_stop(stop);
        loop {
            if Qmp::connect(addr, deadline.cap(SLICE)).is_ok() {
                return Ok(());
            }
            if stop.is_stopped() {
                return Err(Error::Stopped);
            }
            if let Some(status) = self.child.try_wait().context(|| "checking on QEMU".into())? {
                return Err(Error::Exited { status, log: setup.qemu_log.clone() });
            }
            or_timeout(deadline.sleep(Duration::from_millis(200)), || {
                Error::Config("QEMU didn't serve QMP in time".into())
            })?;
        }
    }

    /// What the start has come to, given what its console said and whether its QEMU has
    /// exited.
    pub fn outcome(&mut self, said: &Said, exited: Option<ExitStatus>) -> Outcome {
        if let Some(station) = self.factory.as_mut().filter(|station| station.is_finished())
            && let Err(err) = station.stop()
        {
            // The station's result is taken once; kept, it isn't lost.
            self.station_failure = Some(err.to_string());
        }
        outcome(self.boot.mode, said, exited, self.station_failure.as_deref())
    }

    /// Records what the start did that the unit remembers: the update it completed (the
    /// firmware the start was chosen for), or the factory loading. Returns whether the start
    /// got the unit on: an update or a factory loading that didn't complete didn't.
    pub fn record(&self, config: &MachineConfig, said: &Said) -> Result<bool, Error> {
        match self.boot.mode {
            BootMode::Update if said.update_complete => {
                bootloader::record_installed(config, &self.firmware)
                    .context(|| "recording the installed firmware".into())?;
                Ok(true)
            }
            BootMode::FactoryLoad if said.factory_succeeded => {
                bootloader::record_factory_loaded(config)
                    .context(|| "recording the factory loading".into())?;
                Ok(true)
            }
            BootMode::Update | BootMode::FactoryLoad => Ok(false),
            BootMode::Normal | BootMode::TestSoftware => Ok(true),
        }
    }

    /// Ends the start: its QEMU, where it still runs (one in WSL through its pid file, as
    /// killing `wsl.exe` would leave it behind), and the programs on its links.
    pub fn kill(&mut self) -> io::Result<ExitStatus> {
        let ended = match self.child.try_wait()? {
            Some(_) => Ok(()),
            None => {
                let ended = match self.backend {
                    QemuBackend::Wsl { .. } => {
                        end_stale_qemu(&self.pid_file, &self.qemu_pid_file, &self.backend)
                            .map(drop)
                            .map_err(io::Error::other)
                    }
                    QemuBackend::Native { .. } => Ok(()),
                };
                let killed = self.child.kill();
                ended.and(killed)
            }
        };
        let status = self.child.wait();
        self.stop_peers();
        ended.and(status)
    }

    /// Stops the programs on the start's links.
    pub fn stop_peers(&mut self) {
        if let Some(atb) = &mut self.atb {
            atb.stop();
        }
        if let Some(mut station) = self.factory.take() {
            let _ = station.stop();
        }
    }
}

impl Drop for Start {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

/// What a start in `mode` has come to, given what its console said, whether its QEMU has
/// exited and how its factory station failed, if it did.
fn outcome(
    mode: BootMode,
    said: &Said,
    exited: Option<ExitStatus>,
    station_failure: Option<&str>,
) -> Outcome {
    let failed = |reason: String| Outcome::End(End::Failed(reason));
    if let (BootMode::Update, Some(what)) = (mode, &said.update_failed) {
        return failed(format!("the firmware update failed: {what}"));
    }
    if mode == BootMode::FactoryLoad && said.factory_failed {
        return failed("the factory's initial loading failed (see the console)".into());
    }
    if mode == BootMode::FactoryLoad && said.factory_succeeded {
        // The factory switches the loaded unit off.
        return Outcome::Next;
    }
    if let Some(err) = station_failure {
        return failed(format!("the factory station failed: {err}"));
    }
    match exited {
        None => Outcome::Running,
        Some(_) if said.ending == Some(Ending::Restart) => Outcome::Next,
        Some(status) => Outcome::End(End::Exited(status)),
    }
}

fn create(path: &Path) -> Result<File, Error> {
    File::create(path).context(|| format!("creating {}", path.display()))
}

/// How many earlier starts' logs are kept beside the current start's: enough for a new unit's
/// factory loading, update and first production start.
const EARLIER_LOGS: u32 = 4;

/// Begins a start's log at `path` (`serial.log`), keeping the [`EARLIER_LOGS`] before it: the
/// last start's becomes `serial.1.log`, the one before `serial.2.log`, and the oldest is dropped.
fn create_log(path: &Path) -> Result<File, Error> {
    for age in (0..EARLIER_LOGS).rev() {
        let from = earlier_log(path, age);
        match fs::rename(&from, earlier_log(path, age + 1)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                return Err(err).context(|| format!("keeping {}", from.display()));
            }
            _ => {}
        }
    }
    create(path)
}

/// The log at `path` of the start `age` starts back: `serial.2.log` for `serial.log` and 2, the
/// current one for 0.
pub(crate) fn earlier_log(path: &Path, age: u32) -> PathBuf {
    if age == 0 {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name = match path.extension() {
        Some(extension) => format!("{stem}.{age}.{}", extension.to_string_lossy()),
        None => format!("{stem}.{age}"),
    };
    path.with_file_name(name)
}

/// Starts QEMU for a start that boots `boot`, with the telematics box's links at `atb_ports`
/// and the factory link at `factory_port` where it has them, and the chip's link at `csr_port`,
/// tied to this process.
fn spawn_qemu(
    setup: &Setup,
    boot: Boot,
    paused: bool,
    atb_ports: Option<AtbPorts>,
    factory_port: Option<u16>,
    csr_port: CsrPort,
    stop: &Stop,
) -> Result<(Child, os::KillOnExit), Error> {
    let config = &MachineConfig { paused, ..setup.config.clone() };
    let Setup { backend, paths, .. } = setup;
    let mut args = machine::qemu_args(
        config,
        boot,
        setup.ports,
        atb_ports,
        paths,
        setup.audio_driver,
        setup.renderer,
    )
    .map_err(Error::Config)?;
    args.extend(factory_port.into_iter().flat_map(factory::qemu_args));
    args.extend(csr::qemu_args(csr_port));

    // The unit's board identity and the bootloader's `/chosen` properties on the board's tree.
    let dump_args =
        machine::device_tree_dump_args(config, boot, paths, &paths.board_tree, setup.renderer)
            .map_err(Error::Config)?;
    let dump_deadline = Deadline::after(QEMU_START_TIMEOUT).with_stop(stop);
    let board = backend
        .command(&dump_args)
        .and_then(|command| device_tree::dump(command, &config.board_tree_path(), dump_deadline))
        .context(|| format!("making the board's device tree ({backend:?})"))?;
    let tree = device_tree::prepare(&board, boot).map_err(Error::Config)?;
    let device_tree = config.device_tree_path();
    fs::write(&device_tree, tree).context(|| format!("writing {}", device_tree.display()))?;
    if stop.is_stopped() {
        return Err(Error::Stopped);
    }

    let log = create_log(&setup.qemu_log)?;
    let mut child = backend
        .command(&args)
        .context(|| format!("starting QEMU ({backend:?})"))?
        .stdin(Stdio::null())
        .stdout(log.try_clone().context(|| "duplicating the log handle".into())?)
        .stderr(log)
        .spawn()
        .context(|| format!("starting QEMU ({backend:?})"))?;
    let kill_on_exit = os::KillOnExit::new(&child).or_else(|err| {
        let _ = child.kill();
        let _ = child.wait();
        Err(err).context(|| "tying QEMU to this process".into())
    })?;
    Ok((child, kill_on_exit))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(outcome: Outcome) -> Option<End> {
        match outcome {
            Outcome::End(end) => Some(end),
            Outcome::Running | Outcome::Next => None,
        }
    }

    #[test]
    fn each_start_keeps_the_logs_of_the_starts_before() {
        let dir = std::env::temp_dir().join(format!("nac-emu-start-logs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("serial.log");
        for start in 1..=EARLIER_LOGS + 2 {
            let mut file = create_log(&log).unwrap();
            io::Write::write_all(&mut file, format!("start {start}").as_bytes()).unwrap();
        }
        let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
        assert_eq!(read("serial.log").as_deref(), Some("start 6"));
        assert_eq!(read("serial.1.log").as_deref(), Some("start 5"));
        assert_eq!(read("serial.4.log").as_deref(), Some("start 2"));
        assert_eq!(read("serial.5.log"), None, "the oldest is dropped");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failure_on_the_console_ends_the_machine() {
        let said = Said { update_failed: Some("unpack /x y.tar.gz".into()), ..Said::default() };
        let end = ended(outcome(BootMode::Update, &said, None, None));
        assert_eq!(end, Some(End::Failed("the firmware update failed: unpack /x y.tar.gz".into())));

        let said = Said { factory_failed: true, ..Said::default() };
        assert!(ended(outcome(BootMode::FactoryLoad, &said, None, None)).is_some());
        let station = "netdev stream frame of 0 bytes";
        let end = ended(outcome(BootMode::FactoryLoad, &Said::default(), None, Some(station)));
        assert_eq!(
            end,
            Some(End::Failed("the factory station failed: netdev stream frame of 0 bytes".into()))
        );
    }

    #[test]
    fn restarts_and_the_factory_go_on_to_the_next_start() {
        let said = Said { factory_succeeded: true, ..Said::default() };
        assert!(matches!(outcome(BootMode::FactoryLoad, &said, None, None), Outcome::Next));
        assert!(matches!(outcome(BootMode::Normal, &said, None, None), Outcome::Running));
        let status = exited();
        let restart = Said { ending: Some(Ending::Restart), ..Said::default() };
        assert!(matches!(outcome(BootMode::Update, &restart, Some(status), None), Outcome::Next));
        let off = Said { ending: Some(Ending::PowerOff), ..Said::default() };
        let end = ended(outcome(BootMode::Normal, &off, Some(status), None));
        assert_eq!(end, Some(End::Exited(status)));
    }

    /// The status of a process that has exited.
    fn exited() -> ExitStatus {
        let mut command = if cfg!(windows) {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "exit 0"]);
            command
        } else {
            std::process::Command::new("true")
        };
        command.status().unwrap()
    }
}
