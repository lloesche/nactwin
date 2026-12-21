//! One start of the machine: the system the host, as the unit's bootloader, chooses for it, the
//! QEMU that boots it, and the programs on QEMU's other links for as long as it runs. A machine
//! goes through a start per boot of the unit (see [`crate::bootloader`]).

use std::fs::{self, File};
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};
use std::time::Duration;

use nac_factory::Station;
use nac_image::bootloader::{Boot, BootMode};
use nac_link::deadline::{Deadline, SLICE, Stop};
use nac_usb_hub::{HubLinks, Usb4604};

use crate::accel::HostAccel;
use crate::atb::{self, AtbPorts};
use crate::board::Board;
use crate::bootloader::{Choice, Installed};
use crate::console::{ConsoleWatch, Ending, Said};
use crate::csr::{self, CsrChip, CsrPorts};
use crate::fdt::DeviceTree;
use crate::gpu::Renderer;
use crate::machine::{self, LaunchBackends, MachineConfig, Ports, UsbLinks};
use crate::qmp::Qmp;
use crate::sound::AudioDriver;
use crate::{
    Context, End, Error, QEMU_START_TIMEOUT, QemuBackend, bootloader, device_tree, factory,
    or_timeout, os,
};

/// What each of a machine's starts is made from: its configuration and how its QEMU runs.
pub(crate) struct Setup {
    pub config: MachineConfig,
    pub backend: QemuBackend,
    pub ports: Ports,
    pub atb_ports: Option<AtbPorts>,
    pub qemu_log: PathBuf,
    pub serial_log: PathBuf,
    /// QEMU's pid file on the host.
    pub pid_file: PathBuf,
    pub accel: HostAccel,
    /// The board's own device tree, which every start completes.
    pub base_tree: DeviceTree,
    pub audio_driver: AudioDriver,
    pub renderer: Renderer,
    /// Live handle to the emulated chip's virtual Wi-Fi network, shared across restarts.
    pub wifi: nac_csr::wifi::Control,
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
    usb_hub: Option<Usb4604>,
    pub atb: Option<nac_atb::TelematicsBox>,
    csr: Option<CsrChip>,
    factory: Option<Station>,
    /// How the factory station failed, once it has.
    station_failure: Option<String>,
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
        let choice =
            bootloader::choose(config).context(|| "choosing the system to start".into())?;
        crate::initramfs::write(config, &choice)?;
        let mode = choice.mode;
        let boot = Boot { mode, reason: config.run_reason };
        let backends = LaunchBackends {
            board: Board::HOST,
            accel: setup.accel,
            audio_driver: setup.audio_driver,
            renderer: setup.renderer,
        };
        // The factory loads the unit outside a car: no telematics box.
        let atb_ports = setup.atb_ports.filter(|_| mode != BootMode::FactoryLoad);
        let start_ports = StartPorts::free(mode == BootMode::FactoryLoad)
            .context(|| "finding free ports".into())?;
        let args =
            command_line(config, boot, paused, setup.ports, atb_ports, start_ports, backends)
                .map_err(Error::Config)?;

        // Whatever can fail before QEMU runs does so first.
        let tree = config.device_tree_path();
        fs::write(&tree, device_tree::boot_tree(setup.base_tree.clone(), boot))
            .context(|| format!("writing {}", tree.display()))?;
        // The factory station connects to its link once QEMU serves it.
        let atb_log = atb_ports.map(|_| create(&config.atb_log_path())).transpose()?;
        let csr_log = create_log(&config.csr_log_path())?;
        let factory = start_ports
            .factory
            .map(|port| {
                let log = create(&config.factory_log_path())?;
                factory::start(port, &config.update.resources, log)
                    .context(|| "starting the factory station".into())
            })
            .transpose()?;
        // QEMU writes the console log afresh; begun before it starts, an earlier start's words
        // can't be taken for this one's.
        create_log(&setup.serial_log)?;
        if stop.is_stopped() {
            return Err(Error::Stopped);
        }
        let qemu_log = create_log(&setup.qemu_log)?;
        choice.prepare(config).context(|| "forgetting the previous installation".into())?;
        let Choice { firmware, firmware_installed, .. } = choice;
        let (child, kill_on_exit) = setup
            .backend
            .run(&args, &qemu_log)
            .context(|| format!("starting QEMU ({:?})", setup.backend))?;
        // From here on, a failure drops `start`, which ends its QEMU.
        let mut start = Self {
            boot,
            firmware,
            child,
            console: ConsoleWatch::new(&setup.serial_log),
            usb_hub: None,
            atb: None,
            csr: None,
            factory,
            station_failure: None,
            _kill_on_exit: kill_on_exit,
        };
        if firmware_installed {
            bootloader::begin_map_update(config, &start.firmware)
                .context(|| "recording the pending map update".into())?;
        }
        // Wait until QEMU serves QMP before attaching any `usb-redir` peer (onboard hub or
        // telematics box): a failing hardware accelerator (`whpx` / `kvm`), audio driver or
        // host-GPU backend (`egl-headless` / `virgl`) ends QEMU before QMP comes up, and a client
        // connecting before QEMU finishes starting can crash QEMU.
        start.wait_for_qemu(setup, stop)?;
        if stop.is_stopped() {
            return Err(Error::Stopped);
        }
        // Start the onboard USB4604 hub and HFC on their own thread (matching the telematics
        // box): it attaches the hub before the HFC so Linux enumerates them on `usb-onboard.0` at
        // Bus 3, device addresses 2 and 3, without blocking a paused (`-S`) start before `resume`.
        let usb_hub = Usb4604::start(start_ports.hub)
            .context(|| "starting the emulated onboard USB hub".into())?;
        start.usb_hub = Some(usb_hub);
        if let (Some(ports), Some(log)) = (atb_ports, atb_log) {
            let atb = atb::start(ports, config.atb_location, log)
                .context(|| "starting the telematics box".into())?;
            start.atb = Some(atb);
        }
        // The chip serves its link until this start's QEMU ends it.
        let csr = csr::start(start_ports.csr, setup.wifi.clone(), csr_log)
            .context(|| "starting the Bluetooth and Wi-Fi chip".into())?;
        start.csr = Some(csr);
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
    /// exited. Signals the hub to stop when the updater completes, before the guest restarts.
    pub fn outcome(&mut self, said: &Said, exited: Option<ExitStatus>) -> Outcome {
        if self.boot.mode == BootMode::Update && said.update_complete {
            self.request_stop_hub();
        }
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

    /// Disconnect the hub before QEMU closes its sockets during an intentional shutdown.
    pub fn request_stop_hub(&self) {
        if let Some(hub) = &self.usb_hub {
            hub.request_stop();
        }
    }

    /// Ends the start: its QEMU, where it still runs, and the programs on its links.
    pub fn kill(&mut self) -> io::Result<ExitStatus> {
        let ended = match self.child.try_wait()? {
            Some(_) => Ok(()),
            None => {
                self.request_stop_hub();
                self.child.kill()
            }
        };
        let status = self.child.wait();
        self.stop_peers();
        ended.and(status)
    }

    /// Stops the programs on the start's links.
    pub fn stop_peers(&mut self) {
        if let Some(mut csr) = self.csr.take() {
            csr.stop();
        }
        if let Some(atb) = &mut self.atb {
            atb.stop();
        }
        self.usb_hub.take();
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

/// Loopback ports allocated per start. [`StartPorts::free`] keeps all probe listeners bound until
/// every port number is chosen so the OS hands out distinct numbers, then drops them so QEMU can
/// bind those ports.
#[derive(Debug, Clone, Copy)]
struct StartPorts {
    factory: Option<u16>,
    hub: HubLinks,
    csr: CsrPorts,
}

impl StartPorts {
    fn free(with_factory: bool) -> io::Result<Self> {
        let bind = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
        let factory = with_factory.then(bind).transpose()?;
        let hub = bind()?;
        let hfc = bind()?;
        let csr_link = bind()?;
        let csr_wifi_net = bind()?;
        let ports = Self {
            factory: factory.as_ref().map(|l| l.local_addr().map(|a| a.port())).transpose()?,
            hub: HubLinks { hub: hub.local_addr()?, hfc: hfc.local_addr()? },
            csr: CsrPorts {
                link: csr_link.local_addr()?.port(),
                wifi_net: csr_wifi_net.local_addr()?.port(),
            },
        };
        drop((factory, hub, hfc, csr_link, csr_wifi_net));
        Ok(ports)
    }
}

/// The complete QEMU command line (without the executable) for a start that boots `boot`: the
/// machine, the factory station's link where the start has one, and the Bluetooth and Wi-Fi
/// chip's link.
fn command_line(
    config: &MachineConfig,
    boot: Boot,
    paused: bool,
    ports: Ports,
    atb_ports: Option<AtbPorts>,
    start_ports: StartPorts,
    backends: LaunchBackends,
) -> Result<Vec<String>, String> {
    let usb_links = UsbLinks { hub: start_ports.hub, atb: atb_ports };
    let mut args = machine::qemu_args(config, boot, paused, ports, usb_links, backends)?;
    args.extend(start_ports.factory.into_iter().flat_map(factory::qemu_args));
    args.extend(csr::qemu_args(start_ports.csr));
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::MAX_CPUS;
    use crate::machine::tests::{HUB_LINKS, PORTS, SOFTWARE, assert_recorded, config};

    const START_PORTS: StartPorts =
        StartPorts { factory: None, hub: HUB_LINKS, csr: CsrPorts { link: 4553, wifi_net: 4554 } };

    #[test]
    fn the_command_line_of_a_plain_start_is_as_recorded() {
        let boot = Boot::default();
        let args = command_line(&config(), boot, false, PORTS, None, START_PORTS, SOFTWARE);
        assert_recorded(args, "plain-start");
    }

    #[test]
    fn the_command_line_of_a_factory_loading_is_as_recorded() {
        let boot = Boot { mode: BootMode::FactoryLoad, ..Boot::default() };
        let start_ports = StartPorts { factory: Some(4555), ..START_PORTS };
        let backends = LaunchBackends { audio_driver: AudioDriver::DirectSound, ..SOFTWARE };
        let args = command_line(&config(), boot, false, PORTS, None, start_ports, backends);
        assert_recorded(args, "factory-loading");
    }

    #[test]
    fn the_command_line_of_a_start_with_every_option_is_as_recorded() {
        let mut config = config();
        config.cpus = MAX_CPUS;
        config.memory_mib = 3072;
        config.emmc.maps = Some("/fw/maps,1.img".into());
        config.share = Some("/repo,1".into());
        config.ssh_forward = Some((Ipv4Addr::LOCALHOST, 2222).into());
        config.kernel_args.push("systemd.log_level=debug".into());
        config.qemu_args.extend(["-d".to_owned(), "guest_errors".to_owned()]);
        let atb = Some(AtbPorts { usb: 4601, network: 4602, mqtt: 4603 });
        let backends =
            LaunchBackends { accel: HostAccel::Kvm, renderer: Renderer::Virgl, ..SOFTWARE };
        let args = command_line(&config, Boot::default(), true, PORTS, atb, START_PORTS, backends);
        assert_recorded(args, "every-option");
    }

    const AARCH64: LaunchBackends =
        LaunchBackends { board: Board::AARCH64, accel: HostAccel::Hvf, ..SOFTWARE };

    #[test]
    fn the_command_line_of_a_plain_start_on_arm64_is_as_recorded() {
        let boot = Boot::default();
        let args = command_line(&config(), boot, false, PORTS, None, START_PORTS, AARCH64);
        assert_recorded(args, "aarch64-plain-start");
    }

    fn setup(config: MachineConfig, backend: QemuBackend, accel: HostAccel) -> Setup {
        Setup {
            qemu_log: config.run_dir.join("qemu.log"),
            serial_log: config.serial_log_path(),
            pid_file: config.pid_file_path(),
            config,
            backend,
            ports: PORTS,
            atb_ports: None,
            accel,
            base_tree: device_tree::bare_root(),
            audio_driver: AudioDriver::None,
            renderer: Renderer::Software,
            wifi: nac_csr::wifi::Control::new(Default::default()),
            stop: Stop::default(),
        }
    }

    #[test]
    fn a_start_that_fails_before_qemu_runs_keeps_the_record_of_the_installed_firmware() {
        let dir = std::env::temp_dir().join(format!("nac-emu-start-fails-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| {
            let path = dir.join(name);
            fs::write(&path, name).unwrap();
            path
        };
        let mut config = config();
        config.init = file("nac-init");
        config.qemu_arm = file("qemu-arm");
        config.rootfs = file("rootfs.fsn");
        config.update.test_software = file("tsw.fsn");
        config.update.system = file("update.tar");
        config.update.medium = file("medium.img");
        config.nand = file("nand.img");
        config.run_dir = dir.clone();
        config.boot_mode = Some(BootMode::Update);
        let files = || -> std::collections::BTreeSet<PathBuf> {
            fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path()).collect()
        };
        let before = files();
        bootloader::record_installed(&config, &Installed::of(&config).unwrap()).unwrap();
        let record: Vec<_> = files().difference(&before).cloned().collect();
        assert_eq!(record.len(), 1, "{record:?}");

        config.cpus = 0;
        let setup = setup(config, QemuBackend::new("no-qemu"), HostAccel::Hvf);
        let err = Start::spawn(&setup, false, &setup.stop).err().unwrap();
        assert!(matches!(err, Error::Config(_)), "{err}");
        assert!(record[0].is_file());
        fs::remove_dir_all(&dir).unwrap();
    }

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

    #[test]
    fn start_ports_differ() {
        let ports = StartPorts::free(true).unwrap();
        let all = [
            ports.factory.unwrap(),
            ports.hub.hub.port(),
            ports.hub.hfc.port(),
            ports.csr.link,
            ports.csr.wifi_net,
        ];
        let unique: std::collections::BTreeSet<u16> = all.into_iter().collect();
        assert_eq!(unique.len(), all.len());

        let without_factory = StartPorts::free(false).unwrap();
        assert!(without_factory.factory.is_none());
        let all = [
            without_factory.hub.hub.port(),
            without_factory.hub.hfc.port(),
            without_factory.csr.link,
            without_factory.csr.wifi_net,
        ];
        let unique: std::collections::BTreeSet<u16> = all.into_iter().collect();
        assert_eq!(unique.len(), all.len());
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
