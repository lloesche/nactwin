//! What the app needs from the emulator: start a machine for a boot image, know where to reach
//! it, watch it, stop it.
//!
//! [`Launcher`] and [`Machine`] are the seam to the `nac-emu` crate: [`QemuLauncher`] runs
//! QEMU natively (`qemu-system-arm`) or inside WSL, [`ExternalLauncher`] attaches to an
//! emulator started separately (e.g. with `make run`).

mod embedded;
mod external;
mod qemu;

use std::net::SocketAddr;
use std::path::PathBuf;

use thiserror::Error;

use crate::firmware::BootImage;

pub use external::ExternalLauncher;
pub use qemu::{QemuLauncher, RUNTIME_ENV, Runtime};

/// Where a running machine can be reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// The display: both head-unit outputs side by side.
    pub vnc: SocketAddr,
    /// QEMU's machine protocol (screenshots, input injection, power).
    pub qmp: Option<SocketAddr>,
    /// A root shell in the guest.
    pub shell: Option<SocketAddr>,
    /// The guest's system console log.
    pub serial_log: Option<PathBuf>,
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
}

/// Starts machines.
pub trait Launcher: Send + Sync {
    /// Starts the emulator for `image`. Returns once the process runs; the guest boots on.
    fn launch(&self, image: &BootImage) -> Result<Box<dyn Machine>, MachineError>;
}

/// A started machine. Dropping it stops the emulator.
pub trait Machine: Send {
    fn endpoints(&self) -> &Endpoints;

    /// Polled by the app a few times a second; must not block.
    fn state(&mut self) -> MachineState;

    /// Stops the emulator (also done on drop).
    fn stop(&mut self);
}
