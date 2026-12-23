//! What the app needs from the emulator: start a machine for a boot image, know where to reach
//! it, watch it, stop it.
//!
//! [`Launcher`] and [`Machine`] are the seam to the `nac-emu` crate: [`QemuLauncher`] runs
//! QEMU natively (`qemu-system-x86_64`), [`ExternalLauncher`] attaches to an emulator started
//! separately (e.g. with `make run`), and [`UnavailableLauncher`] stands in when neither is
//! possible, failing every launch with the reason.

mod embedded;
mod external;
pub mod folder;
mod qemu;

use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use nac_image::factory::CodingReport;
use nac_image::update::System;
use nac_link::{Stop, Traffic};
use thiserror::Error;

use crate::firmware::BootImage;
use crate::settings::EffectiveSettings;

pub use external::ExternalLauncher;
pub use qemu::{QemuLauncher, RUN_DIR, RUNTIME_ENV, Runtime};

/// Startup steps reported by the local emulator before production takes over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Starting,
    FactoryLoading,
    Updating,
}

impl Stage {
    pub(crate) fn local(system: Option<System>) -> Option<Self> {
        match system {
            None => Some(Self::Starting),
            Some(System::FactoryLoading) => Some(Self::FactoryLoading),
            Some(System::Update) => Some(Self::Updating),
            Some(System::Production) => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting the head unit",
            Self::FactoryLoading => "loading the new unit in the factory",
            Self::Updating => "installing the firmware update",
        }
    }
}

/// Where a running machine can be reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// The display: both head-unit outputs side by side.
    pub vnc: SocketAddr,
    /// QEMU's machine protocol (screenshots, input injection, power).
    pub qmp: Option<SocketAddr>,
    /// A root shell in the guest.
    pub shell: Option<SocketAddr>,
    /// The system console (the unit's debug UART), a raw byte stream.
    pub serial: Option<SocketAddr>,
    /// The guest's system console log.
    pub serial_log: Option<PathBuf>,
    /// The VUC link: the vehicle's state for the emulated vehicle controller (`nac-vuc`).
    pub vuc: Option<SocketAddr>,
    /// The touch link: the fingers on the touchscreen for the emulated LVDS back-channel
    /// (`nac-lvds`).
    pub touch: Option<SocketAddr>,
    /// The position link: where the car is, for the emulated GNSS receiver (`nac-gnss`).
    pub position: Option<SocketAddr>,
    /// The gadget link: the unit's USB gadget while the unit is a USB device (`nac-iphone`).
    pub usb_gadget: Option<SocketAddr>,
}

/// The life of a machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineState {
    /// The emulator process runs; the guest may still be booting.
    Running,
    /// The emulator process ended.
    Exited { reason: String },
}

#[derive(Debug, Error)]
pub enum MachineError {
    #[error("emulator not found: {0}")]
    NotFound(String),
    #[error("could not start the emulator: {0}")]
    Launch(String),
    #[error("already running in another window or process (see the log)")]
    AlreadyRunning { run_dir: PathBuf },
}

impl MachineError {
    /// Includes the local machine folder in the log without putting it on the dashboard.
    pub(crate) fn log_detail(&self) -> String {
        match self {
            Self::AlreadyRunning { run_dir } => format!("machine in use: {}", run_dir.display()),
            _ => crate::error_chain(self),
        }
    }
}

/// Starts machines.
pub trait Launcher: Send + Sync {
    /// Starts the emulator for `image`, using `settings` for its vehicle controller and car.
    /// Returns once the process runs; the guest boots on. The machine counts its own connections
    /// to the VUC link (to switch the unit off) into `vuc_traffic`, which the app's controls on
    /// the link count into too. Setting `cancel` cuts a launch in progress short.
    fn launch(
        &self,
        image: &BootImage,
        settings: &EffectiveSettings,
        vuc_traffic: Arc<Traffic>,
        cancel: &Stop,
    ) -> Result<Box<dyn Machine>, MachineError>;
}

/// Stands in when there is no emulator to start: every launch fails with the reason.
#[derive(Clone, Debug)]
pub struct UnavailableLauncher {
    reason: String,
}

impl UnavailableLauncher {
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

impl Launcher for UnavailableLauncher {
    fn launch(
        &self,
        _image: &BootImage,
        _settings: &EffectiveSettings,
        _vuc_traffic: Arc<Traffic>,
        _cancel: &Stop,
    ) -> Result<Box<dyn Machine>, MachineError> {
        Err(MachineError::Launch(self.reason.clone()))
    }
}

/// How a running machine's firmware is shut down before power is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownMode {
    /// App window closing once fully operational: ignition off → standby (`VisualOff` → `01 02 01`,
    /// flushing persistence to flash), then cut power.
    Normal,
    /// App window closing during early boot before fully operational: fast shutdown without SPY
    /// (`01 11`, 12 s), then cut power.
    Fast,
    /// The VUC already reported `power off` on the live link: flush and stop without `supply low`.
    PoweredOff,
}

/// A started machine. Dropping it stops the emulator, and waits until it has stopped.
pub trait Machine: Send {
    fn endpoints(&self) -> &Endpoints;

    /// The running car's GNSS location, unknown on an external machine.
    fn place(&self) -> Option<crate::settings::Place> {
        None
    }

    /// Moves the running car's GNSS receiver and radio surroundings to `fix`.
    /// Updates the car's live GNSS fix and sky visibility (`sky_open == false` inside tunnels).
    fn move_car(&mut self, _fix: nac_gnss::fix::Fix, _sky_open: bool) {}

    /// A locally prepared calibration supplies the editor's coding catalogue.
    fn take_coding(&mut self) -> Option<CodingReport> {
        None
    }

    /// The connection to the system console made before the guest started, holding all of its
    /// output, if the machine has one; it is handed out once.
    fn take_console(&mut self) -> Option<TcpStream> {
        None
    }

    /// What starting the machine did that the user should know about (e.g. a state image made
    /// afresh), handed out once.
    fn take_notices(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// The car's telematics box, emulated with the head unit: its buttons and state. `None`
    /// where the car has none, or the machine runs elsewhere.
    fn telematics_box(&self) -> Option<nac_atb::Control> {
        None
    }

    /// Live control handle for the emulated CSR9300 chip's single virtual Wi-Fi network, or
    /// `None` for external machines.
    fn wifi(&self) -> Option<nac_csr::wifi::Control> {
        None
    }

    /// Puts simulated traffic on the roads around the running car, or clears them. External
    /// machines have their own surroundings.
    fn set_road_traffic(&self, _on: bool) {}

    /// Whether the unit has installed what it was started with; only then is it recorded as
    /// installed. Polled while the machine runs; must not block. By default true at once; a
    /// machine that runs the firmware's update first says so once the update system has
    /// finished and the production system starts.
    fn install_complete(&mut self) -> bool {
        true
    }

    /// Local boot progress, polled without blocking. External machines have no local startup.
    fn startup(&self) -> Option<Stage> {
        None
    }

    /// Polled by the app a few times a second; must not block. A machine that is stopping is
    /// still [`MachineState::Running`] until it has stopped.
    fn state(&mut self) -> MachineState;

    /// Starts stopping the emulator; must not block. The power goes without a shutdown, as when
    /// the car's supply fails: a machine that can tells its firmware first. Stopping may take
    /// seconds (the guest flushes its filesystems first): [`state`](Self::state) tells when it
    /// is done.
    fn stop(&mut self);

    /// Shuts down a running machine according to `mode`, and only then cuts the power. Must not
    /// block, and is bounded in time; [`stop`](Self::stop) cuts it short. A machine that has no
    /// way to tell the firmware just stops.
    fn shutdown(&mut self, _mode: ShutdownMode) {
        self.stop();
    }

    /// Forces the emulator to stop right away, without waiting for the firmware or a filesystem
    /// flush (e.g. a second close request while switching off). Must not block.
    fn force_stop(&mut self) {
        self.stop();
    }

    /// Waits up to `deadline` for a stopping machine to finish as a last-resort teardown bound
    /// shared across all machines in a dropped session.
    fn wait_stopped_until(&mut self, _deadline: Instant) {}
}
