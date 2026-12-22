//! Host operating system calls for the desktop app: the thin platform layer, and the only place in
//! the crate with `unsafe` (host OS API calls).
//!
//! - [`attach_parent_console`]: connects a Windows GUI-subsystem release build back to a parent
//!   terminal so `--help`, errors and logs are visible when started from a shell;
//! - [`set_window_icon`]: gives the window the program's icon on Windows;
//! - [`open_folder`]: opens a directory in the host's file manager;
//! - [`local_utc_offset_secs`]: the host's current signed offset from UTC to local wall-clock time.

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

/// Gives the window the icon in the executable (`build.rs`), for its title bar and the taskbar.
/// Windows picks the drawing made for each size, where eframe would scale a single picture.
#[cfg(windows)]
pub fn set_window_icon(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_SHARED, LoadImageW, SM_CXICON,
        SM_CXSMICON, SendMessageW, WM_SETICON,
    };

    let Ok(RawWindowHandle::Win32(window)) = window.window_handle().map(|handle| handle.as_raw())
    else {
        return;
    };
    for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
        // SAFETY: the window handle is valid while `window` is borrowed. The name is resource
        // number 1, which Win32 takes in place of a pointer. The system owns a shared icon, and
        // a null one, when the program has none, only leaves the window without.
        unsafe {
            let size = GetSystemMetrics(metric);
            let program = GetModuleHandleW(std::ptr::null());
            let icon = LoadImageW(
                program,
                std::ptr::without_provenance(1),
                IMAGE_ICON,
                size,
                size,
                LR_SHARED,
            );
            SendMessageW(window.hwnd.get() as _, WM_SETICON, kind as usize, icon as isize);
        }
    }
}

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

/// Win32 `GetTimeZoneInformation` success return codes (`windows-sys` omits `UNKNOWN`/`STANDARD`/
/// `DAYLIGHT`).
#[cfg(any(windows, test))]
const WIN_TZ_UNKNOWN: u32 = 0;
#[cfg(any(windows, test))]
const WIN_TZ_STANDARD: u32 = 1;
#[cfg(any(windows, test))]
const WIN_TZ_DAYLIGHT: u32 = 2;

/// Converts the result of Win32 `GetTimeZoneInformation` (bias values in minutes where
/// `UTC = local + bias`) into a signed offset in seconds (`local - UTC`).
#[cfg(any(windows, test))]
fn windows_tz_offset_secs(
    state: u32,
    bias: i32,
    standard_bias: i32,
    daylight_bias: i32,
) -> Option<i32> {
    let active_bias = match state {
        WIN_TZ_UNKNOWN => 0,
        WIN_TZ_STANDARD => standard_bias,
        WIN_TZ_DAYLIGHT => daylight_bias,
        _ => return None,
    };
    bias.checked_add(active_bias)?.checked_neg()?.checked_mul(60)
}

/// Maximum plausible host time zone displacement, one day in seconds.
const MAX_UTC_OFFSET_SECS: i32 = 86_400;

/// Current signed offset in seconds from UTC to this host's local wall-clock time, including any
/// active daylight saving time. Falls back to `0` (UTC) if the OS query fails or reports an
/// out-of-range offset.
pub fn local_utc_offset_secs() -> i32 {
    let bound = MAX_UTC_OFFSET_SECS;
    raw_local_utc_offset_secs().filter(|offset| (-bound..=bound).contains(offset)).unwrap_or(0)
}

#[cfg(windows)]
fn raw_local_utc_offset_secs() -> Option<i32> {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

    let mut info = TIME_ZONE_INFORMATION::default();
    // SAFETY: `info` is a valid mutable `TIME_ZONE_INFORMATION` struct.
    let state = unsafe { GetTimeZoneInformation(&mut info) };
    windows_tz_offset_secs(state, info.Bias, info.StandardBias, info.DaylightBias)
}

#[cfg(unix)]
fn raw_local_utc_offset_secs() -> Option<i32> {
    use std::time::{SystemTime, UNIX_EPOCH};

    let secs = libc::time_t::try_from(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
        .ok()?;
    // SAFETY: `libc::tm` is a plain C struct; zeroing it and passing valid pointers to
    // `localtime_r` is sound.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut local) }.is_null() {
        return None;
    }
    i32::try_from(local.tm_gmtoff).ok()
}

#[cfg(not(any(windows, unix)))]
fn raw_local_utc_offset_secs() -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_tz_bias_converts_to_signed_utc_offset_seconds() {
        // Germany CET (UTC+1) and CEST (UTC+2)
        assert_eq!(windows_tz_offset_secs(WIN_TZ_STANDARD, -60, 0, -60), Some(3600));
        assert_eq!(windows_tz_offset_secs(WIN_TZ_DAYLIGHT, -60, 0, -60), Some(7200));
        // US Eastern EST (UTC-5) and EDT (UTC-4)
        assert_eq!(windows_tz_offset_secs(WIN_TZ_STANDARD, 300, 0, -60), Some(-18_000));
        assert_eq!(windows_tz_offset_secs(WIN_TZ_DAYLIGHT, 300, 0, -60), Some(-14_400));
        // India IST (UTC+5:30, no DST -> UNKNOWN = 0)
        assert_eq!(windows_tz_offset_secs(WIN_TZ_UNKNOWN, -330, 0, 0), Some(19_800));
        // Invalid/undocumented state codes and arithmetic overflow return None.
        assert_eq!(windows_tz_offset_secs(u32::MAX, -60, 0, 0), None);
        assert_eq!(windows_tz_offset_secs(3, -60, 0, 0), None);
        assert_eq!(windows_tz_offset_secs(WIN_TZ_STANDARD, i32::MIN, 0, 0), None);
        assert_eq!(windows_tz_offset_secs(WIN_TZ_STANDARD, i32::MAX / 30, 0, 0), None);
    }

    #[test]
    fn host_local_utc_offset_is_within_valid_bounds() {
        let bound = MAX_UTC_OFFSET_SECS;
        let offset = local_utc_offset_secs();
        assert!((-bound..=bound).contains(&offset), "unexpected host UTC offset {offset}");
    }
}
