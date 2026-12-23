//! Thin Win32 FFI layer for running a single command elevated via `ShellExecuteExW` (`"runas"`).
//!
//! Only one-shot privileged host actions pass through [`run_elevated`]: `usbipd bind`,
//! `usbipd unbind`, the opt-in `Set-NetFirewallRule` restriction, and `nactwin` itself, started
//! once more for the setup of an iPhone or its undoing alone. The app the user works with stays
//! without administrator rights. Each call displays a standard Windows UAC prompt for that single
//! command, waits for the elevated process to exit after approval while polling `shutdown` and a
//! deadline, and maps a declined prompt (`ERROR_CANCELLED`) to [`ElevatedOutcome::Cancelled`]
//! rather than an error.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_CANCELLED as WIN32_ERROR_CANCELLED, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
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
/// How often `shutdown` is looked at while the UAC dialog is open.
const PROMPT_POLL: Duration = Duration::from_millis(50);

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
    /// The user declined the UAC prompt, or the app began shutting down before there was an answer.
    Cancelled,
    /// The process wasn't started.
    Failed(String),
    /// The process was started, and may still be running: the app began shutting down, its time
    /// was up, or it couldn't be waited for, as this says.
    Unknown(String),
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

/// Has this process load the DLLs it still loads by name from Windows' System32 folder only, not
/// from its own folder or the current one. For a process that runs elevated, as its first step.
pub(super) fn load_only_system_dlls() -> io::Result<()> {
    // SAFETY: no pointers; the flag is one the function is documented to take.
    let set = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if set == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Runs `program` with `parameters` elevated via `ShellExecuteExW` (`"runas"`), waits for it to
/// finish (checking `shutdown` and `timeout`, which starts when the user has approved), and returns
/// its exit code or cancellation state. Returns soon after `shutdown` is set, also while the UAC
/// dialog is open.
pub(super) fn run_elevated(
    program: &OsStr,
    parameters: &str,
    timeout: Duration,
    shutdown: &AtomicBool,
) -> ElevatedOutcome {
    if shutdown.load(Ordering::SeqCst) {
        return ElevatedOutcome::Cancelled;
    }

    let file = match to_wide_null(program) {
        Ok(v) => v,
        Err(err) => return ElevatedOutcome::Failed(err),
    };
    let params = match to_wide_null(OsStr::new(parameters)) {
        Ok(v) => v,
        Err(err) => return ElevatedOutcome::Failed(err),
    };
    // On a thread of its own, which the app needn't wait for: it blocks while the dialog is open.
    let launching = thread::spawn(move || launch(&file, &params));
    while !launching.is_finished() {
        if shutdown.load(Ordering::SeqCst) {
            return ElevatedOutcome::Cancelled;
        }
        thread::sleep(PROMPT_POLL);
    }
    match launching.join() {
        Ok(Ok(process)) => wait(&process, timeout, shutdown),
        Ok(Err(outcome)) => outcome,
        Err(_) => ElevatedOutcome::Unknown("an internal error".into()),
    }
}

/// Shows the UAC dialog for `file`, a NUL-terminated path, and starts it if the user approves.
fn launch(file: &[u16], params: &[u16]) -> Result<OwnedHandle, ElevatedOutcome> {
    let verb = to_wide_null(OsStr::new("runas")).map_err(ElevatedOutcome::Failed)?;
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
            return Err(ElevatedOutcome::Cancelled);
        }
        return Err(ElevatedOutcome::Failed(err.to_string()));
    }

    if info.hProcess.is_null() || info.hProcess == INVALID_HANDLE_VALUE {
        let reason = "elevated command did not return a process handle";
        return Err(ElevatedOutcome::Unknown(reason.into()));
    }
    // SAFETY: `info.hProcess` is a newly created, non-null process handle exclusively owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(info.hProcess) })
}

/// Waits for the end of a process that was started.
fn wait(handle: &OwnedHandle, timeout: Duration, shutdown: &AtomicBool) -> ElevatedOutcome {
    let deadline = Instant::now() + timeout;

    loop {
        // SAFETY: `handle` is a live owned process handle.
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), WAIT_SLICE_MS) } {
            WAIT_OBJECT_0 => {
                let mut exit_code: u32 = 0;
                // SAFETY: `handle` is a signalled process handle and `exit_code` is writable.
                if unsafe { GetExitCodeProcess(handle.as_raw_handle(), &mut exit_code) } == 0 {
                    return ElevatedOutcome::Unknown(io::Error::last_os_error().to_string());
                }
                return ElevatedOutcome::Exited(exit_code);
            }
            WAIT_TIMEOUT => {
                if shutdown.load(Ordering::SeqCst) {
                    return ElevatedOutcome::Unknown("the app is closing".into());
                }
                if Instant::now() >= deadline {
                    return ElevatedOutcome::Unknown("elevated command timed out".into());
                }
            }
            _ => return ElevatedOutcome::Unknown(io::Error::last_os_error().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::AsHandle;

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

    /// With an ordinary process, as one that was started elevated is waited for the same way.
    #[test]
    fn the_end_of_a_process_is_unknown_when_the_time_is_up_or_the_app_closes() {
        use std::process::{Command, Stdio};
        let spawn = |arguments: &[&str]| {
            let mut command = Command::new("ping");
            command.args(arguments).stdin(Stdio::null()).stdout(Stdio::null());
            command.spawn().unwrap()
        };
        let mut child = spawn(&["-n", "30", "127.0.0.1"]);
        let process = child.as_handle().try_clone_to_owned().unwrap();
        let is_closing = AtomicBool::new(false);
        let timed_out = wait(&process, Duration::ZERO, &is_closing);
        is_closing.store(true, Ordering::SeqCst);
        let closed = wait(&process, ELEVATED_TIMEOUT, &is_closing);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(matches!(timed_out, ElevatedOutcome::Unknown(_)), "{timed_out:?}");
        assert!(matches!(closed, ElevatedOutcome::Unknown(_)), "{closed:?}");
        let ended = wait(&process, ELEVATED_TIMEOUT, &AtomicBool::new(false));
        assert!(matches!(ended, ElevatedOutcome::Exited(_)), "{ended:?}");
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
