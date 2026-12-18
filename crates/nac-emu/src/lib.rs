//! Running the emulated Continental NAC head unit in QEMU.
//!
//! The host provides only a kernel, `nac-init`, the firmware's root filesystem image, a NAND
//! image and, with the firmware's datastore, an eMMC image; everything else happens in the
//! guest (see `guest/crates/nac-init` and `docs/emulator.md`).
//!
//! ```no_run
//! use std::time::Duration;
//! use nac_emu::{Machine, MachineConfig, QemuBackend};
//!
//! let config = MachineConfig::new("zImage", "nac-init", "rootfs.fsn", "nand.img", "run");
//! let backend = QemuBackend::Native { qemu_path: "qemu-system-arm".into() };
//! let mut machine = Machine::start(&config, &backend)?;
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
//! - [`Emmc`]: the emulated eMMC and the datastore seed it is filled from;
//! - the USB host controller, and the telematics box on it ([`nac_atb`]), run by the machine
//!   where the car has one ([`MachineConfig::atb`], [`Machine::atb`]);
//! - [`nand`]: the emulated NAND's image (created when missing; [`nand::unusable`] tells why
//!   an existing one can't be used);
//! - [`Sound`]: where the unit's sound goes;
//! - [`QemuBackend`]: QEMU on this host or in WSL;
//! - [`qmp::Qmp`]: QEMU's control protocol (screenshots, resuming, shutdown, block statistics);
//! - [`initramfs`], [`cpio`]: the boot image, including the payload of guest files.

mod atb;
pub mod backend;
pub mod cpio;
mod device_tree;
mod emmc;
mod fdt;
mod image;
pub mod initramfs;
pub mod machine;
pub mod nand;
mod os;
pub mod qmp;
mod shell;
pub mod sound;
mod usb;

use std::fs::{self, File, TryLockError};
use std::io;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use atb::AtbPorts;
pub use backend::QemuBackend;
pub use emmc::Emmc;
pub use initramfs::GuestFile;
use machine::QemuPaths;
pub use machine::{Endpoints, MAX_CPUS, MachineConfig, Ports, UNIT_CPUS};
use qmp::{Qmp, QmpError};
pub use sound::{AudioDriver, Sound};

/// How long QEMU may take to start serving QMP.
const QEMU_START_TIMEOUT: Duration = Duration::from_secs(30);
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
    #[error("this machine is running in another program (it holds {})", run_dir.display())]
    MachineInUse { run_dir: PathBuf },
    #[error("port {port} ({what}) is in use: another emulator may be running")]
    PortInUse { port: u16, what: &'static str },
    #[error(transparent)]
    Qmp(#[from] QmpError),
    #[error("QEMU exited ({status}); see {log}")]
    Exited { status: ExitStatus, log: PathBuf },
    #[error(
        "the eMMC image {} can't be used ({reason}): delete it to give the unit a new eMMC",
        image.display()
    )]
    UnusableEmmc { image: PathBuf, reason: nac_image::emmc::EmmcError },
}

/// Attaches context to I/O errors.
trait Context<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T, Error>;
}

impl<T> Context<T> for io::Result<T> {
    fn context(self, what: impl FnOnce() -> String) -> Result<T, Error> {
        self.map_err(|source| Error::Io { what: what(), source })
    }
}

/// A running machine. Dropping it stops QEMU.
pub struct Machine {
    child: Child,
    backend: QemuBackend,
    endpoints: Endpoints,
    qemu_log: PathBuf,
    /// Where QEMU records its process id (as its backend numbers processes), and the path as
    /// QEMU was given it.
    pid_file: PathBuf,
    qemu_pid_file: String,
    exited: Option<ExitStatus>,
    /// The telematics box, where the car has one; stopped after QEMU (fields drop after
    /// [`Drop::drop`]).
    atb: Option<nac_atb::TelematicsBox>,
    /// Why the machine is silent though its sound was to go to the host.
    silenced: Option<String>,
    _kill_on_exit: os::KillOnExit,
    /// The run directory's lock, held for the machine's whole life (and released after QEMU
    /// has stopped: fields drop after [`Drop::drop`]).
    _lock: File,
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
    /// play it (QEMU then ends at once): [`Machine::silenced`] says why.
    pub fn start(config: &MachineConfig, backend: &QemuBackend) -> Result<Self, Error> {
        let driver = config.sound.audio_driver(backend);
        match Self::launch(config, backend, driver) {
            Err(Error::Exited { log, .. })
                if fs::read_to_string(&log).is_ok_and(|text| driver.failed_in(&text)) =>
            {
                let mut machine = Self::launch(config, backend, AudioDriver::None)?;
                machine.silenced = Some(format!("the host's sound system ({driver}) didn't start"));
                Ok(machine)
            }
            result => result,
        }
    }

    /// Starts QEMU with the sound played through `driver`.
    fn launch(
        config: &MachineConfig,
        backend: &QemuBackend,
        driver: AudioDriver,
    ) -> Result<Self, Error> {
        let run_dir = &config.run_dir;
        fs::create_dir_all(run_dir).context(|| format!("creating {}", run_dir.display()))?;
        let lock = lock_run_dir(run_dir)?;
        let pid_file = config.pid_file_path();
        let qemu_path = |path: &Path| {
            backend.qemu_path(path).context(|| format!("translating {}", path.display()))
        };
        let qemu_pid_file = qemu_path(&pid_file)?;
        let ended_stale = end_stale_qemu(&pid_file, &qemu_pid_file, backend)?;
        let ports = match config.ports {
            Some(ports) => {
                // An ended QEMU's ports take a moment to be released.
                let settle = if ended_stale { Duration::from_secs(5) } else { Duration::ZERO };
                ensure_ports_free(ports, settle)?;
                ports
            }
            None => Ports::free().context(|| "finding free ports".into())?,
        };

        let init =
            fs::read(&config.init).context(|| format!("reading {}", config.init.display()))?;
        let initramfs = initramfs::build(&init, &config.payload)
            .map_err(|err| Error::Config(err.to_string()))?;
        let initramfs_path = config.initramfs_path();
        fs::write(&initramfs_path, initramfs)
            .context(|| format!("writing {}", initramfs_path.display()))?;

        nand::prepare(&config.nand)
            .context(|| format!("preparing the NAND image {}", config.nand.display()))?;
        if let Some(emmc) = &config.emmc {
            emmc::create_image(&emmc.image, emmc.size)
                .context(|| format!("creating the eMMC image {}", emmc.image.display()))?;
            let unusable =
                emmc.unusable().context(|| format!("reading {}", emmc.image.display()))?;
            if let Some(reason) = unusable {
                return Err(Error::UnusableEmmc { image: emmc.image.clone(), reason });
            }
        }

        let atb_ports =
            config.atb.then(AtbPorts::free).transpose().context(|| "finding free ports".into())?;
        let endpoints = config.endpoints(ports);
        let board_tree = run_dir.join("board.dtb");
        let device_tree = run_dir.join("device-tree.dtb");
        let paths = QemuPaths {
            kernel: qemu_path(&config.kernel)?,
            initramfs: qemu_path(&initramfs_path)?,
            device_tree: qemu_path(&device_tree)?,
            rootfs: qemu_path(&config.rootfs)?,
            nand: qemu_path(&config.nand)?,
            emmc: config.emmc.as_ref().map(|emmc| emmc.qemu_paths(qemu_path)).transpose()?,
            serial_log: qemu_path(&endpoints.serial_log)?,
            pid_file: qemu_pid_file.clone(),
            share: config.share.as_deref().map(qemu_path).transpose()?,
        };
        let args =
            machine::qemu_args(config, ports, atb_ports, &paths, driver).map_err(Error::Config)?;

        // The bootloader's part of the device tree.
        let dump_args = machine::device_tree_dump_args(config, &paths, &qemu_path(&board_tree)?)
            .map_err(Error::Config)?;
        let board = device_tree::dump(backend.command(&dump_args), &board_tree)
            .context(|| format!("making the board's device tree ({backend:?})"))?;
        let tree = device_tree::add_chosen(&board, config.boot).map_err(Error::Config)?;
        fs::write(&device_tree, tree).context(|| format!("writing {}", device_tree.display()))?;

        // The box's log before QEMU, so what can fail about it fails before QEMU runs.
        let atb_log = config.atb_log_path();
        let atb = atb_ports
            .map(|ports| File::create(&atb_log).map(|log| (ports, log)))
            .transpose()
            .context(|| format!("creating {}", atb_log.display()))?;
        let qemu_log = run_dir.join("qemu.log");
        let log = File::create(&qemu_log).context(|| format!("creating {}", qemu_log.display()))?;
        let mut child = backend
            .command(&args)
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
        let mut machine = Self {
            child,
            backend: backend.clone(),
            endpoints,
            qemu_log,
            pid_file,
            qemu_pid_file,
            exited: None,
            atb: None,
            silenced: None,
            _kill_on_exit: kill_on_exit,
            _lock: lock,
        };
        if driver != AudioDriver::None {
            // An audio driver that fails ends QEMU before it serves QMP.
            drop(machine.connect_qmp(QEMU_START_TIMEOUT)?);
        }
        if let Some((ports, log)) = atb {
            machine.start_atb(ports, log)?;
        }
        Ok(machine)
    }

    /// Starts the telematics box once QEMU has finished starting: its links are served from the
    /// start, but a client on its USB redirection before QEMU is up makes QEMU crash. QMP
    /// answers once it is. (Failing, the machine is dropped: QEMU stops.)
    fn start_atb(&mut self, ports: AtbPorts, log: File) -> Result<(), Error> {
        drop(self.connect_qmp(QEMU_START_TIMEOUT)?);
        let atb = atb::start(ports, log).context(|| "starting the telematics box".into())?;
        self.atb = Some(atb);
        Ok(())
    }

    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// Why the machine is silent though its sound was to go to the host, if it is.
    pub fn silenced(&self) -> Option<&str> {
        self.silenced.as_deref()
    }

    /// The telematics box's buttons and state, where the car has one.
    pub fn atb(&self) -> Option<nac_atb::Control> {
        self.atb.as_ref().map(nac_atb::TelematicsBox::control)
    }

    /// QEMU's own output (errors and warnings).
    pub fn qemu_log(&self) -> &Path {
        &self.qemu_log
    }

    /// The process id of QEMU, or of `wsl.exe` running it.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// A QMP session, waiting up to `timeout` for QEMU to listen. Only this machine's QEMU
    /// counts: a session is returned only while it runs.
    pub fn connect_qmp(&mut self, timeout: Duration) -> Result<Qmp, Error> {
        let addr = self.endpoints.qmp;
        self.retry_until(timeout, Duration::from_millis(200), || {
            Ok(Qmp::connect(addr, Duration::from_secs(5))?)
        })
    }

    /// A connection to the system console (see [`Endpoints::serial`]), waiting up to `timeout`
    /// for QEMU to listen. QEMU serves one client at a time; a machine started
    /// [paused](MachineConfig::paused) prints nothing before it is [resumed](Self::resume), so
    /// a console connected in between receives the guest's output from its first byte.
    pub fn connect_console(&mut self, timeout: Duration) -> Result<TcpStream, Error> {
        let addr = self.endpoints.serial;
        self.retry_until(timeout, Duration::from_millis(100), || {
            TcpStream::connect_timeout(&addr, Duration::from_secs(2))
                .context(|| format!("connecting to the console at {addr}"))
        })
    }

    /// Repeats `connect`, `pause` apart, until it succeeds or `timeout` has passed (then its
    /// last error counts). Fails as soon as QEMU has exited: a server answering then is not
    /// this machine's.
    fn retry_until<T>(
        &mut self,
        timeout: Duration,
        pause: Duration,
        mut connect: impl FnMut() -> Result<T, Error>,
    ) -> Result<T, Error> {
        let deadline = Instant::now() + timeout;
        loop {
            let attempt = connect();
            if let Some(status) = self.try_wait().context(|| "checking on QEMU".into())? {
                return Err(Error::Exited { status, log: self.qemu_log.clone() });
            }
            match attempt {
                Ok(connection) => return Ok(connection),
                Err(err) if Instant::now() > deadline => return Err(err),
                Err(_) => std::thread::sleep(pause),
            }
        }
    }

    /// Starts the CPUs of a machine started [paused](MachineConfig::paused); a running machine
    /// is left as it is.
    pub fn resume(&mut self) -> Result<(), Error> {
        self.connect_qmp(Duration::from_secs(10))?.resume()?;
        Ok(())
    }

    /// Saves the display as a PNG at `path` on the host.
    pub fn screenshot(&mut self, path: &Path) -> Result<(), Error> {
        let target =
            self.backend.qemu_path(path).context(|| format!("translating {}", path.display()))?;
        self.connect_qmp(Duration::from_secs(5))?.screendump(&target)?;
        Ok(())
    }

    /// QEMU's exit status, if it has exited.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.exited.is_none() {
            self.exited = self.child.try_wait()?;
        }
        Ok(self.exited)
    }

    /// Waits for QEMU to exit.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.exited {
            return Ok(status);
        }
        let status = self.child.wait()?;
        self.exited = Some(status);
        Ok(status)
    }

    /// Stops the machine the way one would switch off a computer with care: has the guest
    /// flush its filesystems through its root shell (best effort; a guest that is still
    /// booting doesn't answer), then asks QEMU to quit over QMP (which also reaches a QEMU
    /// inside WSL), and kills it if that doesn't work. Takes up to about ten seconds. The
    /// telematics box stops with it.
    ///
    /// The flush only saves the latest changes: the emulated flash is written through to the
    /// disk image, so even a hard stop leaves UBI and UBIFS consistent (see `docs/emulator.md`).
    ///
    /// The pid file goes once QEMU has exited, however it got there.
    pub fn stop(&mut self) -> io::Result<ExitStatus> {
        let status = self.shut_down();
        // The box's links went with QEMU; it ends whether or not QEMU stopped cleanly.
        if let Some(atb) = &mut self.atb {
            atb.stop();
        }
        let status = status?;
        // No other start can have written it since: this machine holds the run directory.
        let _ = fs::remove_file(&self.pid_file);
        Ok(status)
    }

    /// [`stop`](Self::stop) but for the pid file.
    fn shut_down(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        let _ = shell::sync_filesystems(self.endpoints.shell, SYNC_TIMEOUT);
        if let Ok(mut qmp) = Qmp::connect(self.endpoints.qmp, Duration::from_secs(2)) {
            let _ = qmp.quit();
        }
        let deadline = Instant::now() + QUIT_TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Killing wsl.exe would leave the QEMU it runs behind: that is ended through its pid
        // file. The child is killed either way; the first error counts.
        let ended = match self.backend {
            QemuBackend::Wsl { .. } => {
                end_stale_qemu(&self.pid_file, &self.qemu_pid_file, &self.backend)
                    .map(drop)
                    .map_err(io::Error::other)
            }
            QemuBackend::Native { .. } => Ok(()),
        };
        let killed = self.child.kill();
        ended.and(killed)?;
        self.wait()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Takes the run directory `run_dir` for a machine: an exclusive lock on its lock file, held
/// as long as the returned file is open. Fails with [`Error::MachineInUse`] while another
/// program, or another machine of this one, holds it.
fn lock_run_dir(run_dir: &Path) -> Result<File, Error> {
    let path = run_dir.join(LOCK_FILE);
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .context(|| format!("opening {}", path.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(Error::MachineInUse { run_dir: run_dir.to_owned() }),
        Err(TryLockError::Error(err)) => Err(err).context(|| format!("locking {}", path.display())),
    }
}

/// Ends the QEMU that wrote `pid_file` (given to it as `qemu_pid_file`), if it still runs, and
/// removes the file. Returns whether there was one. The pid file is in the machine's run
/// directory, which the caller holds (see [`lock_run_dir`]), so such a QEMU was started for
/// this machine and outlived its host program, or is the caller's own. Only that very process
/// is ended (see [`os::PidFile`]), never one that has since been given its number.
fn end_stale_qemu(
    pid_file: &Path,
    qemu_pid_file: &str,
    backend: &QemuBackend,
) -> Result<bool, Error> {
    let Some(recorded) = read_pid_file(pid_file, qemu_pid_file)? else {
        // Missing, or naming no process.
        return match fs::remove_file(pid_file) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                Err(err).context(|| format!("removing {}", pid_file.display()))
            }
            _ => Ok(false),
        };
    };
    let ended = backend.kill_qemu(&recorded).context(|| {
        format!("ending the QEMU (pid {}) left running from {}", recorded.pid, pid_file.display())
    })?;
    fs::remove_file(pid_file).context(|| format!("removing {}", pid_file.display()))?;
    Ok(ended)
}

/// The pid file at `pid_file` (given to QEMU as `qemu_pid_file`), unless it is missing or names
/// no process.
fn read_pid_file(pid_file: &Path, qemu_pid_file: &str) -> Result<Option<os::PidFile>, Error> {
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
    Ok(Some(os::PidFile { pid, path: qemu_pid_file.to_owned(), written }))
}

/// Checks that the machine's ports can be listened on, waiting up to `settle` for them to be
/// released. QEMU would otherwise fail to start, or the machine's clients reach another
/// emulator.
fn ensure_ports_free(ports: Ports, settle: Duration) -> Result<(), Error> {
    let named = ports.named();
    for (i, (port, what)) in named.iter().enumerate() {
        if let Some((_, other)) = named[i + 1..].iter().find(|(p, _)| p == port) {
            return Err(Error::Config(format!("port {port} is given for both {what} and {other}")));
        }
    }
    let deadline = Instant::now() + settle;
    for (port, what) in named {
        while TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
            if Instant::now() >= deadline {
                return Err(Error::PortInUse { port, what });
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_in_use_is_reported() {
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let busy = taken.local_addr().unwrap().port();
        let ports = Ports { qmp: busy, ..Ports::free().unwrap() };
        let err = ensure_ports_free(ports, Duration::ZERO).unwrap_err();
        assert!(matches!(err, Error::PortInUse { port, what: "QMP" } if port == busy), "{err}");
        drop(taken);
        ensure_ports_free(ports, Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn a_port_given_twice_is_refused() {
        let free = Ports::free().unwrap();
        let ports = Ports { serial: free.shell, ..free };
        let err = ensure_ports_free(ports, Duration::ZERO).unwrap_err();
        assert!(matches!(err, Error::Config(_)), "{err}");
        assert!(err.to_string().contains("shell and serial console"), "{err}");
    }

    #[test]
    fn a_run_directory_is_held_by_one_machine_at_a_time() {
        let dir = std::env::temp_dir().join(format!("nac-emu-lock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let first = lock_run_dir(&dir).unwrap();
        let err = lock_run_dir(&dir).unwrap_err();
        assert!(matches!(&err, Error::MachineInUse { run_dir } if *run_dir == dir), "{err}");
        drop(first);
        drop(lock_run_dir(&dir).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stale_pid_file_of_another_program_is_just_removed() {
        let dir = std::env::temp_dir().join(format!("nac-emu-pid-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("qemu.pid");
        let backend = QemuBackend::Native { qemu_path: "qemu-system-arm".into() };
        let qemu_pid_file = pid_file.to_string_lossy();
        assert!(!end_stale_qemu(&pid_file, &qemu_pid_file, &backend).unwrap(), "no file");

        // This test process is no QEMU; the trailing line is what Windows QEMU leaves behind.
        fs::write(&pid_file, format!("{}\n99\n", std::process::id())).unwrap();
        let recorded = read_pid_file(&pid_file, &qemu_pid_file).unwrap().unwrap();
        assert_eq!(recorded.pid, std::process::id());
        assert!(!end_stale_qemu(&pid_file, &qemu_pid_file, &backend).unwrap());
        assert!(!pid_file.exists());

        fs::write(&pid_file, "garbage").unwrap();
        assert!(read_pid_file(&pid_file, &qemu_pid_file).unwrap().is_none());
        assert!(!end_stale_qemu(&pid_file, &qemu_pid_file, &backend).unwrap());
        assert!(!pid_file.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
