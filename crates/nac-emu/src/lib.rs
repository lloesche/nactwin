//! Running the emulated Continental NAC head unit in QEMU.
//!
//! The host provides only a kernel, `nac-init`, the firmware's root filesystem image and a
//! NAND image; everything else happens in the guest (see `guest/crates/nac-init` and
//! `docs/emulator.md`).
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
//! - [`Machine`]: a running machine and its lifecycle (QEMU is stopped when it is dropped);
//! - [`QemuBackend`]: QEMU on this host or in WSL;
//! - [`qmp::Qmp`]: QEMU's control protocol (screenshots, shutdown);
//! - [`initramfs`], [`cpio`]: the boot image, including the payload of guest files.

pub mod backend;
pub mod cpio;
pub mod initramfs;
pub mod machine;
pub mod qmp;

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub use backend::QemuBackend;
pub use initramfs::GuestFile;
use machine::QemuPaths;
pub use machine::{Endpoints, MachineConfig, Ports};
use qmp::{Qmp, QmpError};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{what}")]
    Io { what: String, source: io::Error },
    #[error("invalid machine configuration: {0}")]
    Config(String),
    #[error(transparent)]
    Qmp(#[from] QmpError),
    #[error("QEMU exited ({status}); see {log}")]
    Exited { status: ExitStatus, log: PathBuf },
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
    exited: Option<ExitStatus>,
}

impl Machine {
    /// Prepares the run directory (initramfs, NAND image if missing) and starts QEMU.
    pub fn start(config: &MachineConfig, backend: &QemuBackend) -> Result<Self, Error> {
        let run_dir = &config.run_dir;
        fs::create_dir_all(run_dir).context(|| format!("creating {}", run_dir.display()))?;

        let init =
            fs::read(&config.init).context(|| format!("reading {}", config.init.display()))?;
        let initramfs = initramfs::build(&init, &config.payload)
            .map_err(|err| Error::Config(err.to_string()))?;
        let initramfs_path = config.initramfs_path();
        fs::write(&initramfs_path, initramfs)
            .context(|| format!("writing {}", initramfs_path.display()))?;

        create_nand(&config.nand, config.nand_size)?;

        let endpoints = config.endpoints();
        let qemu_path = |path: &Path| {
            backend.qemu_path(path).context(|| format!("translating {}", path.display()))
        };
        let paths = QemuPaths {
            kernel: qemu_path(&config.kernel)?,
            initramfs: qemu_path(&initramfs_path)?,
            rootfs: qemu_path(&config.rootfs)?,
            nand: qemu_path(&config.nand)?,
            serial_log: qemu_path(&endpoints.serial_log)?,
            share: config.share.as_deref().map(qemu_path).transpose()?,
        };
        let args = machine::qemu_args(config, &paths).map_err(Error::Config)?;

        let qemu_log = run_dir.join("qemu.log");
        let log = File::create(&qemu_log).context(|| format!("creating {}", qemu_log.display()))?;
        let child = backend
            .command(&args)
            .stdin(Stdio::null())
            .stdout(log.try_clone().context(|| "duplicating the log handle".into())?)
            .stderr(log)
            .spawn()
            .context(|| format!("starting QEMU ({backend:?})"))?;
        Ok(Self { child, backend: backend.clone(), endpoints, qemu_log, exited: None })
    }

    pub fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// QEMU's own output (errors and warnings).
    pub fn qemu_log(&self) -> &Path {
        &self.qemu_log
    }

    /// The process id of QEMU, or of `wsl.exe` running it.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// A QMP session, waiting up to `timeout` for QEMU to listen.
    pub fn connect_qmp(&mut self, timeout: Duration) -> Result<Qmp, Error> {
        let deadline = Instant::now() + timeout;
        loop {
            match Qmp::connect(self.endpoints.qmp, Duration::from_secs(5)) {
                Ok(qmp) => return Ok(qmp),
                Err(err) if Instant::now() > deadline => return Err(err.into()),
                Err(_) => {}
            }
            if let Some(status) = self.try_wait().context(|| "checking on QEMU".into())? {
                return Err(Error::Exited { status, log: self.qemu_log.clone() });
            }
            std::thread::sleep(Duration::from_millis(200));
        }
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

    /// Stops QEMU: asks it to quit over QMP (which also reaches a QEMU inside WSL), and kills
    /// the process if that doesn't work.
    pub fn stop(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        if let Ok(mut qmp) = Qmp::connect(self.endpoints.qmp, Duration::from_secs(2)) {
            let _ = qmp.quit();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.child.kill()?;
        self.wait()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Creates a sparse NAND image of `size` bytes, unless one exists.
fn create_nand(path: &Path, size: u64) -> Result<(), Error> {
    if path.exists() {
        return Ok(());
    }
    let what = || format!("creating the NAND image {}", path.display());
    if let Some(parent) = path.parent().filter(|parent| !parent.exists()) {
        fs::create_dir_all(parent).context(what)?;
    }
    // Not `File::create_new`: Windows' share into WSL (`\\wsl.localhost\…`) rejects it.
    File::create(path).and_then(|file| file.set_len(size)).context(what)
}
