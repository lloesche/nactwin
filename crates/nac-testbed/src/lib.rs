//! Automated fault and power-loss test harness for software running on the emulated Continental
//! NAC head unit.
//!
//! `nac-testbed` boots a headless emulated unit (no window, no sound) on a thin, throwaway QCOW2
//! copy-on-write overlay of a dedicated prepared base machine, leaving the base machine untouched
//! and cleaning up its temporary overlays on [`Drop`] even when a test panics.
//!
//! # Preparing a base machine
//!
//! **Never** point `nac-testbed` at `nactwin-data/machines/default`: the desktop app writes to it
//! while running, and a QCOW2 overlay backed by a changing image silently corrupts the guest's
//! view of storage. Instead, prepare a dedicated read-only base folder and point
//! `NACTWIN_TEST_MACHINE` at it:
//!
//! 1. In a `nactwin` checkout, run `make test-machine` (which uses `nac-check --keep-machine`
//!    to run factory loading, firmware update, and a clean stop).
//! 2. The folder holds the prepared machine state (`nand.img`, `emmc.img`, `device-key.bin`,
//!    `factory-loaded`, `installed-firmware.stamp`, `run/.lock`), the matching extracted firmware
//!    files under fixed names in `firmware/` (`rootfs.fsn`, `tsw.fsn`, `update-system.tar`,
//!    `medium.img`, `ResourceInstallation.tar.gz`), the emulator runtime in `runtime/` (`kernel`,
//!    `nac-init`, `qemu-arm`, `nac-*d`, `payload/`, optional `qemu/`), and — if the machine was
//!    updated with maps — the matching map image at `maps/maps.img`.
//! 3. Do not run `nactwin` or `nac-boot` directly against the base folder. `nac-testbed` holds a
//!    shared lock on `run/.lock` (required) and checks write-sharing on Windows so concurrent test
//!    units can share the base safely while refusing a base open for writing elsewhere.
//!
//! # File upload speed
//!
//! [`TestUnit::put_bytes`] and [`TestUnit::put_file`] stream base64-encoded data over the virtio
//! root-shell console (`hvc0`) without needing SSH or 9p. Small files (< 1 MiB) transfer in under
//! a second; a 5 MiB binary takes ~4 seconds on the emulated unit.
//!
//! # Concurrency
//!
//! At most [`DEFAULT_MAX_UNITS`] (3) units run at once across threads and repositories sharing the
//! same base machine, enforced via exclusive slot locks (`slot-N.lock`) placed beside the base
//! machine; override with `NACTWIN_TEST_MAX_UNITS`.

mod base;
mod car;
mod picture;
mod slots;
mod unit;

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

pub use base::TEST_MACHINE_ENV;
pub use car::{AidResponse, Car};
pub use nac_emu::shell::{ShellError, ShellOutput};
pub use nac_emu::{Gpu, Watchdog};
pub use nac_vuc::can::{
    AidFaults, ClusterDisplayMode, DriveButton, DrivingAids, DrivingState, DrivingTelemetry,
    ForwardGear, Gear, Ignition, LifePhase,
};
pub use picture::Picture;
pub use slots::{DEFAULT_MAX_UNITS, MAX_UNITS_ENV};
pub use unit::{DEFAULT_BOOT_TIMEOUT, DEFAULT_SLOT_TIMEOUT, Options, Screen, TestUnit};

/// Errors returned by [`TestUnit`] operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("prepared test machine not available at {}: {detail}", path.display())]
    MissingBase { path: PathBuf, detail: String },
    #[error(
        "base machine {} is open for writing elsewhere; never share a live nactwin machine as a \
         testbed base",
        path.display()
    )]
    BaseInUse { path: PathBuf },
    #[error("invalid testbed configuration: {0}")]
    Config(String),
    #[error("{what}: {source}")]
    Io { what: String, source: io::Error },
    #[error("timed out after {waited:?} waiting for one of {max_units} unit slots")]
    SlotTimeout { max_units: usize, waited: Duration },
    #[error("{}", format_with_logs("boot failed", reason, serial_tail, qemu_tail))]
    BootFailed { reason: String, serial_tail: String, qemu_tail: String },
    #[error("{}", format_with_logs("unit ended", reason, serial_tail, qemu_tail))]
    UnitEnded { reason: String, serial_tail: String, qemu_tail: String },
    #[error("condition was not met within {0:?}")]
    ConditionTimeout(Duration),
    #[error("touch link is not ready; tap was not delivered")]
    TouchNotReady,
    #[error("unit is currently powered off; call reboot() first")]
    PoweredOff,
    #[error("screenshot failed: {0}")]
    Screenshot(String),
    #[error(transparent)]
    Emu(#[from] nac_emu::Error),
    #[error(transparent)]
    Qmp(#[from] nac_emu::qmp::QmpError),
    #[error(transparent)]
    Shell(#[from] ShellError),
}

fn format_with_logs(prefix: &str, reason: &str, serial_tail: &str, qemu_tail: &str) -> String {
    use fmt::Write;
    let mut out = format!("{prefix}: {reason}");
    if !qemu_tail.is_empty() {
        let _ = write!(out, "\n--- qemu.log (tail) ---\n{qemu_tail}");
    }
    if !serial_tail.is_empty() {
        let _ = write!(out, "\n--- serial.log (tail) ---\n{serial_tail}");
    }
    out
}
