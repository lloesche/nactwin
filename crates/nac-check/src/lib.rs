//! Automated end-to-end lifecycle check for the emulated Continental NAC head unit.
//!
//! Boots a brand-new unit from a fresh machine directory through its full lifecycle — factory
//! initial loading, firmware update, and normal production start — recording per-start outcomes,
//! VUC watchdog events, failed and crash-looping units, guest and host load, dual-screen
//! screenshots and per-start raw logs into a self-contained Markdown report.
//!
//! Pure parsing, HMI hold tracking, verdict logic and Markdown rendering live in [`parse`],
//! [`hold`], [`verdict`], [`report`], [`duration`] and [`screenshot`]; live QEMU orchestration
//! sits in [`runner`].

pub mod duration;
pub mod hold;
mod host_load;
pub mod parse;
pub mod report;
pub mod runner;
pub mod verdict;
mod vuc_watch;

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use nac_emu::{MachineConfig, QemuBackend};

use crate::verdict::LifecycleReport;

/// Default total time budget for a full factory + update + production hold run.
pub const DEFAULT_BUDGET: Duration = Duration::from_secs(45 * 60);
/// Default continuous HMI hold time required for a production start to pass.
pub const DEFAULT_HOLD: Duration = Duration::from_secs(15 * 60);
/// Default production-start offsets at which dual-screen screenshots are captured.
pub const DEFAULT_CHECKPOINTS: &[Duration] =
    &[Duration::from_secs(60), Duration::from_secs(180), Duration::from_secs(600)];

/// Errors that prevent running the lifecycle check or writing its report.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid lifecycle check configuration: {0}")]
    Config(String),
    #[error("{what}")]
    Io { what: String, source: io::Error },
    #[error(transparent)]
    Emu(#[from] nac_emu::Error),
}

/// Complete configuration for one automated lifecycle check run.
///
/// Wraps [`MachineConfig`] directly so all emulator options and defaults come from `nac-emu`.
/// When the check runs, `machine`'s NAND, eMMC, device key and run directory are placed inside a
/// fresh temporary machine directory that is deleted on exit.
#[derive(Debug, Clone)]
pub struct CheckConfig {
    /// Emulated machine configuration (kernel, init, rootfs, update files, payloads, watchdog).
    pub machine: MachineConfig,
    /// The host QEMU executable.
    pub backend: QemuBackend,
    /// Directory where `report.md`, `logs/` and `screenshots/` are written.
    pub output_dir: PathBuf,
    /// Optional parent folder for the temporary fresh machine directory (deleted on exit).
    pub work_dir: Option<PathBuf>,
    /// When set, runs the fresh machine directly inside this folder (with `run/` beneath it) and
    /// keeps it on exit instead of deleting it (used by `make test-machine` for `nac-testbed`).
    pub keep_machine: Option<PathBuf>,
    /// Total wall-clock time budget for the whole run.
    pub budget: Duration,
    /// Continuous duration the HMI must stay up in a production start to pass.
    pub hold: Duration,
    /// Offsets into each production start at which screenshots are captured.
    pub checkpoints: Vec<Duration>,
}

impl CheckConfig {
    /// Constructs a configuration wrapping `machine` and `backend` with the default budget
    /// (`45m`), HMI hold (`15m`) and production checkpoints (`1m, 3m, 10m`).
    pub fn new(
        machine: MachineConfig,
        backend: QemuBackend,
        output_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            machine,
            backend,
            output_dir: output_dir.into(),
            work_dir: None,
            keep_machine: None,
            budget: DEFAULT_BUDGET,
            hold: DEFAULT_HOLD,
            checkpoints: DEFAULT_CHECKPOINTS.to_vec(),
        }
    }
}

/// Output of a completed lifecycle check run.
#[derive(Debug, Clone)]
pub struct CheckOutcome {
    pub report: LifecycleReport,
    pub report_path: PathBuf,
}
