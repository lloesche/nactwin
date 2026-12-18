//! Platform Ctrl-C / termination signal hook so `nac-check` always stops its QEMU process and
//! cleans up the temporary machine directory on interruption.
//!
//! Private to the `nac-check` CLI binary so the library crate never mutates process-global
//! signal handlers.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

/// Process-wide flag flipped by the OS signal / console control handler.
static GLOBAL_INTERRUPTED: AtomicBool = AtomicBool::new(false);
static HANDLER_INSTALLED: Once = Once::new();

/// Resets the stop flag and installs the OS Ctrl-C / `SIGINT` handler once, returning the shared
/// stop flag.
pub fn install_handler() -> &'static AtomicBool {
    GLOBAL_INTERRUPTED.store(false, Ordering::SeqCst);
    HANDLER_INSTALLED.call_once(install_os_handler);
    &GLOBAL_INTERRUPTED
}

#[cfg(windows)]
fn install_os_handler() {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
    };

    unsafe extern "system" fn handler(ctrl_type: u32) -> i32 {
        if matches!(ctrl_type, CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT) {
            GLOBAL_INTERRUPTED.store(true, Ordering::SeqCst);
            1
        } else {
            0
        }
    }

    // SAFETY: `handler` is a valid `extern "system"` callback that only writes to an `AtomicBool`.
    let _ = unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
}

#[cfg(unix)]
fn install_os_handler() {
    extern "C" fn handler(_sig: libc::c_int) {
        GLOBAL_INTERRUPTED.store(true, Ordering::SeqCst);
    }

    // SAFETY: `handler` is async-signal-safe (only performs an atomic store).
    unsafe {
        let ptr = handler as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, ptr);
        libc::signal(libc::SIGTERM, ptr);
    }
}

#[cfg(not(any(windows, unix)))]
fn install_os_handler() {}
