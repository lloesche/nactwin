//! Self-contained ARMv7 benchmark for comparing the emulated NAC against a real i.MX6 head unit
//! and user-mode translation (`qemu-arm`).
//!
//! Pure CLI parsing, calculation, permutation generation, CoreMark output parsing and structured
//! formatting live in platform-neutral modules so `make check` unit-tests them on the host. The
//! Linux FFI layer (`sys`) and benchmark runners (`bench`, `coremark`) compile for
//! `target_os = "linux"`.

pub mod cli;
pub mod format;
pub mod stats;

#[cfg(target_os = "linux")]
pub mod bench;
#[cfg(target_os = "linux")]
mod coremark;
#[cfg(target_os = "linux")]
mod sys;

/// Attribution line printed by `--version` and included in CoreMark provenance notes.
pub const COREMARK_ATTRIBUTION: &str = "CoreMark v1.02 (Apache-2.0 plus the CoreMark Acceptable \
     Use Agreement; CoreMark\u{00ae} is a registered trademark of EEMBC)";

/// One completed, skipped or failed benchmark row.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchRow {
    /// Stable machine-readable test identifier (e.g. `coremark_1t`, `sys_getpid`).
    pub name: &'static str,
    /// Outcome of running the test.
    pub outcome: BenchOutcome,
}

/// Measurement or non-measurement outcome for a single benchmark row.
#[derive(Debug, Clone, PartialEq)]
pub enum BenchOutcome {
    /// Completed measurement with a finite score.
    Measured {
        /// Primary numeric result in `unit`.
        score: f64,
        /// Display unit (e.g. `iter/s`, `MB/s`, `ns/op`, `us/op`, `ms/op`).
        unit: &'static str,
        /// Wall-clock duration of the timed section in seconds.
        time_s: f64,
        /// Operation or byte count key (`iters`, `bytes`, `hops`).
        count_key: &'static str,
        /// Operation or byte count over `time_s`.
        count: u64,
        /// Short provenance note (buffer size, thread count, compiler, pinning).
        note: String,
    },
    /// Deliberately skipped (for example when `libcoremark.a` was not built).
    Skipped { reason: String },
    /// Test failed at run time without aborting the remaining suite.
    Failed { reason: String },
}
