//! Host operating system calls for the desktop app: the thin platform layer, and the only place in
//! the crate with `unsafe` (Windows console attachment).
//!
//! - [`attach_parent_console`]: connects a Windows GUI-subsystem release build back to a parent
//!   terminal so `--help`, errors and logs are visible when started from a shell;
//! - [`open_folder`]: opens a directory in the host's file manager.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Attaches the process to its parent's console on Windows; a no-op elsewhere.
///
/// A Windows GUI-subsystem program has no console of its own; started from a terminal, this prints
/// `--help`, errors and logs into the terminal's console. Started from Explorer, there is no
/// parent console and nothing changes.
#[cfg(windows)]
pub fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

    // SAFETY: a Win32 call with a plain integer argument; it fails harmlessly without a parent
    // console.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Attaches the process to its parent's console on Windows; a no-op elsewhere.
#[cfg(not(windows))]
pub fn attach_parent_console() {}

/// Opens `path` in the platform's file manager without blocking the caller.
pub fn open_folder(path: &Path) -> io::Result<()> {
    let Some(program) = file_manager() else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "opening folders is not supported on this OS",
        ));
    };
    let target = std::path::absolute(path)?;
    // Detached from our stdio so a file manager (e.g. `xdg-open`) neither spams the terminal nor
    // holds redirected pipes open; dropped without waiting so the UI thread never blocks.
    Command::new(program)
        .arg(&target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

/// The platform's launcher executable for opening a folder in the file manager.
const fn file_manager() -> Option<&'static str> {
    #[cfg(windows)]
    {
        Some("explorer.exe")
    }
    #[cfg(target_os = "macos")]
    {
        Some("open")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Some("xdg-open")
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}
