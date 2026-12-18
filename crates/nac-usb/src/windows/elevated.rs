//! Thin Win32 FFI layer for running a single command elevated via `ShellExecuteExW` (`"runas"`).
//!
//! Only one-shot privileged host actions (`usbipd bind`, `usbipd unbind`, and the opt-in
//! `Set-NetFirewallRule` restriction) pass through [`run_elevated`] so `nactwin` itself never
//! runs as administrator. Each call displays a standard Windows UAC prompt for that single
//! command, waits for the elevated process to exit after approval while polling `shutdown` and a
//! deadline, and maps a declined prompt (`ERROR_CANCELLED`) to [`ElevatedOutcome::Cancelled`]
//! rather than an error.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_CANCELLED as WIN32_ERROR_CANCELLED, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::device::is_valid_bus_id;

/// Maximum time to wait for an elevated command to finish *after* the user approves the UAC
/// dialog (`ShellExecuteExW` itself blocks while the UAC dialog is open).
pub(super) const ELEVATED_TIMEOUT: Duration = Duration::from_secs(120);
/// Wait slice for `WaitForSingleObject` so app shutdown cancels waiting promptly.
const WAIT_SLICE_MS: u32 = 100;

/// Win32 user-cancellation error code (`ERROR_CANCELLED`), shared with `winget` exit handling.
pub(super) const ERROR_CANCELLED: i32 = WIN32_ERROR_CANCELLED as i32;

/// PowerShell arguments restricting the `usbipd` inbound Windows Firewall rule to loopback only.
pub(super) const RESTRICT_FIREWALL_PARAMETERS: &str = "-NoProfile -NonInteractive -Command \
     Set-NetFirewallRule -DisplayName usbipd -RemoteAddress 127.0.0.1,::1 -ErrorAction Stop";

/// Elevated `usbipd` subcommand supported by the Windows backend (never `--force`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Usbipd {
    Bind,
    Unbind,
}

impl Usbipd {
    fn verb(self) -> &'static str {
        match self {
            Self::Bind => "bind",
            Self::Unbind => "unbind",
        }
    }
}

/// Formats parameters for `usbipd <bind|unbind> --busid <id>` (never `--force`), rejecting
/// invalid bus ids.
pub(super) fn usbipd_parameters(verb: Usbipd, bus_id: &str) -> Result<String, String> {
    if !is_valid_bus_id(bus_id) {
        return Err(format!("invalid USB bus id: {bus_id:?}"));
    }
    Ok(format!("{} --busid {bus_id}", verb.verb()))
}

/// Result of launching and waiting for an elevated child process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ElevatedOutcome {
    /// The elevated process ran and exited with the given Win32 exit code (`0` = success).
    Exited(u32),
    /// The user declined the UAC prompt or the app began shutting down.
    Cancelled,
    /// Launching or waiting on the process failed.
    Failed(String),
}

/// Initializes COM in STA mode as recommended for `ShellExecuteExW` on background threads and
/// uninitializes on drop if this call performed initialization (`S_OK` or `S_FALSE`).
struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Self {
        // SAFETY: `pvReserved` must be null; valid `COINIT_*` flags are passed.
        let hr = unsafe {
            CoInitializeEx(ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32)
        };
        // Non-negative HRESULT (`S_OK` or `S_FALSE`) must be paired with `CoUninitialize`.
        // `RPC_E_CHANGED_MODE` (negative) means COM is already initialized in MTA mode.
        Self { should_uninit: hr >= 0 }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired with a successful `CoInitializeEx` on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Encodes an OS string as a NUL-terminated UTF-16 vector, rejecting interior NUL code units.
fn to_wide_null(value: &OsStr) -> Result<Vec<u16>, String> {
    let mut wide = Vec::with_capacity(value.len() + 1);
    for unit in value.encode_wide() {
        if unit == 0 {
            return Err("command argument contains interior NUL character".into());
        }
        wide.push(unit);
    }
    wide.push(0);
    Ok(wide)
}

/// Runs `program` with `parameters` elevated via `ShellExecuteExW` (`"runas"`), waits for it to
/// finish (checking `shutdown` and `timeout`), and returns its exit code or cancellation state.
pub(super) fn run_elevated(
    program: &OsStr,
    parameters: &str,
    timeout: Duration,
    shutdown: &AtomicBool,
) -> ElevatedOutcome {
    if shutdown.load(Ordering::SeqCst) {
        return ElevatedOutcome::Cancelled;
    }

    let verb = match to_wide_null(OsStr::new("runas")) {
        Ok(v) => v,
        Err(err) => return ElevatedOutcome::Failed(err),
    };
    let file = match to_wide_null(program) {
        Ok(v) => v,
        Err(err) => return ElevatedOutcome::Failed(err),
    };
    let params = match to_wide_null(OsStr::new(parameters)) {
        Ok(v) => v,
        Err(err) => return ElevatedOutcome::Failed(err),
    };

    let _com = ComGuard::init();
    // SAFETY: `SHELLEXECUTEINFOW` is a plain Win32 C struct where all-zeros is a valid initial
    // state before populating required fields.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = SW_HIDE;

    // SAFETY: `info` has `cbSize` set to its exact byte size and all non-null wide string pointers
    // (`verb`, `file`, `params`) are NUL-terminated and remain alive for the entire call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_CANCELLED) {
            return ElevatedOutcome::Cancelled;
        }
        return ElevatedOutcome::Failed(err.to_string());
    }

    if info.hProcess.is_null() || info.hProcess == INVALID_HANDLE_VALUE {
        return ElevatedOutcome::Failed("elevated command did not return a process handle".into());
    }
    // SAFETY: `info.hProcess` is a newly created, non-null process handle exclusively owned here.
    let handle = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
    let deadline = Instant::now() + timeout;

    loop {
        // SAFETY: `handle` is a live owned process handle.
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), WAIT_SLICE_MS) } {
            WAIT_OBJECT_0 => {
                let mut exit_code: u32 = 0;
                // SAFETY: `handle` is a signalled process handle and `exit_code` is writable.
                if unsafe { GetExitCodeProcess(handle.as_raw_handle(), &mut exit_code) } == 0 {
                    return ElevatedOutcome::Failed(io::Error::last_os_error().to_string());
                }
                return ElevatedOutcome::Exited(exit_code);
            }
            WAIT_TIMEOUT => {
                if shutdown.load(Ordering::SeqCst) {
                    return ElevatedOutcome::Cancelled;
                }
                if Instant::now() >= deadline {
                    return ElevatedOutcome::Failed("elevated command timed out".into());
                }
            }
            _ => return ElevatedOutcome::Failed(io::Error::last_os_error().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usbipd_parameters_never_pass_force_and_reject_bad_ids() {
        assert_eq!(usbipd_parameters(Usbipd::Bind, "1-4").unwrap(), "bind --busid 1-4");
        assert_eq!(usbipd_parameters(Usbipd::Unbind, "2-3.1").unwrap(), "unbind --busid 2-3.1");
        assert!(!usbipd_parameters(Usbipd::Bind, "1-4").unwrap().contains("--force"));

        for bad in
            ["", "   ", "-1", "--0", "1-", ".1", "1-4 --force", "1-4; calc", "1-4 & whoami", "---"]
        {
            assert!(usbipd_parameters(Usbipd::Bind, bad).is_err(), "bind should reject {bad:?}");
            assert!(
                usbipd_parameters(Usbipd::Unbind, bad).is_err(),
                "unbind should reject {bad:?}"
            );
        }
    }

    #[test]
    fn to_wide_null_rejects_interior_nul() {
        assert_eq!(to_wide_null(OsStr::new("ab")).unwrap(), vec![b'a' as u16, b'b' as u16, 0]);
        assert!(to_wide_null(OsStr::new("a\0b")).is_err());
    }

    #[test]
    fn run_elevated_returns_cancelled_immediately_when_shutting_down() {
        let shutdown = AtomicBool::new(true);
        assert_eq!(
            run_elevated(OsStr::new("usbipd.exe"), "bind --busid 1-1", ELEVATED_TIMEOUT, &shutdown),
            ElevatedOutcome::Cancelled
        );
    }
}
