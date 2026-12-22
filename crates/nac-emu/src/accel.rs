//! Host hardware-virtualization detection for the machine.
//!
//! Running the firmware's ARMv7 userland under static `qemu-arm` inside a Linux VM of the host's
//! architecture relies on host hardware virtualization: WHPX on Windows, KVM on Linux and HVF on
//! macOS. This module probes both host availability (via [`crate::os::probe_host_accel`]) and
//! whether the selected QEMU binary was built with that accelerator, returning actionable setup
//! hints when acceleration is unavailable.

use std::fmt;
use std::time::Duration;

use crate::{Context, Error, QemuBackend, os};

/// How long `qemu -accel help` may run before being terminated.
const ACCEL_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// Maximum bytes read from `qemu -accel help` stdout (actual output is ~100 bytes).
const MAX_ACCEL_HELP_BYTES: u64 = 64 * 1024;

/// Hardware accelerator backing the machine on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAccel {
    /// Windows Hypervisor Platform (`-accel whpx`).
    Whpx,
    /// Linux Kernel-based Virtual Machine (`-accel kvm`).
    Kvm,
    /// macOS' Hypervisor framework (`-accel hvf`).
    Hvf,
}

impl HostAccel {
    /// The accelerator name passed to QEMU's `-accel` option and listed by `-accel help`.
    pub(crate) const fn qemu_name(self) -> &'static str {
        match self {
            Self::Whpx => "whpx",
            Self::Kvm => "kvm",
            Self::Hvf => "hvf",
        }
    }
}

impl fmt::Display for HostAccel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Whpx => f.write_str("WHPX"),
            Self::Kvm => f.write_str("KVM"),
            Self::Hvf => f.write_str("HVF"),
        }
    }
}

/// Why host hardware virtualization is unavailable, with optional setup steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AccelUnavailable {
    pub reason: String,
    pub hint: Option<String>,
}

impl fmt::Display for AccelUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.hint {
            Some(hint) => write!(f, "{}. {hint}", self.reason),
            None => f.write_str(&self.reason),
        }
    }
}

/// Checks whether `backend`'s QEMU executable supports `accel` (by parsing `-accel help`).
fn probe_qemu_accel(backend: &QemuBackend, accel: HostAccel) -> Result<bool, Error> {
    let listing = backend
        .probe_stdout(
            &["-accel", "help"],
            MAX_ACCEL_HELP_BYTES,
            ACCEL_PROBE_TIMEOUT,
            "QEMU didn't list its accelerators",
        )
        .context(|| format!("checking QEMU for {accel} acceleration"))?;
    Ok(parse_accel_help(&listing, accel.qemu_name()))
}

/// Probes whether this host has a usable hardware virtualization accelerator (WHPX on Windows,
/// KVM on Linux, HVF on macOS), returning [`Error::Accel`] with platform setup instructions when
/// unavailable.
pub fn check_host_accel() -> Result<HostAccel, Error> {
    os::probe_host_accel().map_err(|err| Error::Accel(err.to_string()))
}

/// Resolves the hardware accelerator for a user-mode VM launch on `backend`, returning an
/// actionable error (including setup hints) if either the host or QEMU lacks it.
pub(crate) fn resolve_usermode_accel(backend: &QemuBackend) -> Result<HostAccel, Error> {
    let accel = check_host_accel()?;
    if !probe_qemu_accel(backend, accel)? {
        return Err(Error::Accel(format!(
            "the selected QEMU binary does not support {} (`-accel {}`)",
            accel,
            accel.qemu_name()
        )));
    }
    Ok(accel)
}

/// Returns whether QEMU's `-accel help` output lists `name` as a supported accelerator.
fn parse_accel_help(output: &str, name: &str) -> bool {
    output.lines().any(|line| line.trim().eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_qemu_accel_help_listing() {
        let output = "Accelerators supported in QEMU binary:\ntcg\nwhpx\n";
        assert!(parse_accel_help(output, "whpx"));
        assert!(parse_accel_help(output, "tcg"));
        assert!(!parse_accel_help(output, "kvm"));
        assert!(!parse_accel_help("", "whpx"));
    }

    #[test]
    fn formats_unavailable_reason_with_and_without_hint() {
        let with_hint = AccelUnavailable {
            reason: "WHPX is not active".into(),
            hint: Some("Enable HypervisorPlatform.".into()),
        };
        assert_eq!(with_hint.to_string(), "WHPX is not active. Enable HypervisorPlatform.");

        let without_hint = AccelUnavailable { reason: "unsupported OS".into(), hint: None };
        assert_eq!(without_hint.to_string(), "unsupported OS");
    }

    #[test]
    fn accelerator_names_match_qemu_flags() {
        assert_eq!(HostAccel::Whpx.qemu_name(), "whpx");
        assert_eq!(HostAccel::Kvm.qemu_name(), "kvm");
        assert_eq!(HostAccel::Whpx.to_string(), "WHPX");
        assert_eq!(HostAccel::Kvm.to_string(), "KVM");
        assert_eq!(HostAccel::Hvf.qemu_name(), "hvf");
        assert_eq!(HostAccel::Hvf.to_string(), "HVF");
    }
}
