//! The host operating system's process control, for keeping QEMU processes in check: the thin
//! platform layer, and the only place in the crate with `unsafe` (Windows API calls).
//!
//! - [`runs_qemu`], [`kill_qemu`]: finds and ends a QEMU left running by an earlier session: the
//!   one that wrote a given pid file, never a process that has since been given its number;
//! - [`KillOnExit`]: ties a child's life to this process, where the platform allows it.

use std::io;
use std::process::Child;
use std::time::SystemTime;

/// A pid file as QEMU wrote it, with what tells the process that wrote it from others that
/// have since been given its number (after a reboot, or a restart of WSL).
#[derive(Clone, Debug)]
pub struct PidFile {
    pub pid: u32,
    /// The path QEMU was given with `-pidfile`, as it sees it.
    pub path: String,
    /// When QEMU wrote the file (Windows tells processes apart by their start).
    #[cfg_attr(not(windows), expect(dead_code, reason = "processes are told by command line"))]
    pub written: SystemTime,
}

/// Whether an executable's file name is QEMU's.
fn is_qemu(file_name: &str) -> bool {
    file_name.to_ascii_lowercase().starts_with("qemu-system")
}

/// Whether `cmdline` (as in `/proc/<pid>/cmdline`: the arguments, each ended by a NUL) is a
/// QEMU's that was started with `-pidfile <pid_file>`.
pub fn writes_pid_file(cmdline: &[u8], pid_file: &str) -> bool {
    let args: Vec<&[u8]> = cmdline.split(|&byte| byte == 0).collect();
    let Some((program, args)) = args.split_first() else { return false };
    let program = String::from_utf8_lossy(program);
    is_qemu(program.rsplit('/').next().unwrap_or_default())
        && args.windows(2).any(|pair| pair[0] == b"-pidfile" && pair[1] == pid_file.as_bytes())
}

/// Whether a process started at `started` can have written a pid file at `written`: QEMU is
/// started before it writes the file, a process that got the number later is started after.
/// The slack covers file systems with coarse timestamps.
#[cfg(any(windows, test))]
fn started_before(started: SystemTime, written: SystemTime) -> bool {
    started <= written + std::time::Duration::from_secs(2)
}

/// A Windows `FILETIME` (100 ns ticks since 1601) as a system time.
#[cfg(any(windows, test))]
fn from_filetime(ticks: u64) -> SystemTime {
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let since_epoch = std::time::Duration::from_nanos(ticks.abs_diff(UNIX_EPOCH_TICKS) * 100);
    if ticks >= UNIX_EPOCH_TICKS {
        SystemTime::UNIX_EPOCH + since_epoch
    } else {
        SystemTime::UNIX_EPOCH - since_epoch
    }
}

/// Whether the open `process` is the QEMU that wrote `pid_file`: it runs a QEMU executable and
/// was started before the file was written. (Windows keeps no other process's command line
/// within reach of its documented API.)
#[cfg(windows)]
fn owns_pid_file(
    process: windows_sys::Win32::Foundation::HANDLE,
    pid_file: &PidFile,
) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, PROCESS_NAME_WIN32, QueryFullProcessImageNameW,
    };

    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: `path` holds `len` UTF-16 units; the call writes at most that many and updates
    // `len`.
    if unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let path = String::from_utf16_lossy(&path[..len as usize]);
    if !is_qemu(path.rsplit(['\\', '/']).next().unwrap_or_default()) {
        return Ok(false);
    }
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: `process` is a valid handle with query access, the out-pointers valid.
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let created = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    Ok(started_before(from_filetime(created), pid_file.written))
}

/// Whether `args` (as `ps -o args` shows a command line: the arguments joined by spaces) is a
/// QEMU's that was started with `-pidfile <pid_file>`.
#[cfg(any(all(unix, not(target_os = "linux")), test))]
fn args_write_pid_file(args: &str, pid_file: &str) -> bool {
    let program = args.split(' ').next().unwrap_or_default();
    let option = format!(" -pidfile {pid_file}");
    is_qemu(program.rsplit('/').next().unwrap_or_default())
        && args.match_indices(&option).any(|(at, _)| {
            args[at + option.len()..].is_empty() || args[at + option.len()..].starts_with(' ')
        })
}

/// Whether process `pid_file.pid` is the QEMU that wrote `pid_file`: its command line names
/// the file.
#[cfg(target_os = "linux")]
fn owns_pid_file(pid_file: &PidFile) -> io::Result<bool> {
    match std::fs::read(format!("/proc/{}/cmdline", pid_file.pid)) {
        Ok(cmdline) => Ok(writes_pid_file(&cmdline, &pid_file.path)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Whether process `pid_file.pid` is the QEMU that wrote `pid_file`: its command line, as `ps`
/// shows it (there is no `/proc`), names the file.
#[cfg(all(unix, not(target_os = "linux")))]
fn owns_pid_file(pid_file: &PidFile) -> io::Result<bool> {
    let pid = pid_file.pid.to_string();
    let ps = std::process::Command::new("ps")
        .args(["-ww", "-p", &pid, "-o", "args="])
        .stderr(std::process::Stdio::null())
        .output()?;
    let args = String::from_utf8_lossy(&ps.stdout);
    Ok(ps.status.success() && args_write_pid_file(args.trim_end(), &pid_file.path))
}

/// Opens the QEMU that wrote `pid_file` with `access` (beyond querying) and runs `act` on it, if
/// that QEMU still runs; returns what `act` did, or `false` without such a QEMU.
#[cfg(windows)]
fn with_qemu(
    pid_file: &PidFile,
    access: u32,
    act: impl FnOnce(windows_sys::Win32::Foundation::HANDLE) -> io::Result<bool>,
) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: plain integer arguments; a null handle means there is no such process (or no
    // access to it, which then isn't one of ours).
    let process =
        unsafe { OpenProcess(access | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid_file.pid) };
    if process.is_null() {
        return Ok(false);
    }
    let acted = (|| {
        let mut exit_code = 0;
        // SAFETY: `process` is a valid handle and `exit_code` a valid out-pointer.
        if unsafe { GetExitCodeProcess(process, &mut exit_code) } == 0
            || exit_code != STILL_ACTIVE as u32
            || !owns_pid_file(process, pid_file)?
        {
            return Ok(false);
        }
        act(process)
    })();
    // SAFETY: `process` is a valid handle, closed exactly once.
    unsafe { CloseHandle(process) };
    acted
}

/// Whether the QEMU that wrote `pid_file` still runs.
#[cfg(windows)]
pub fn runs_qemu(pid_file: &PidFile) -> io::Result<bool> {
    with_qemu(pid_file, 0, |_| Ok(true))
}

/// Kills the QEMU that wrote `pid_file` if it still runs, and returns whether it did; a process
/// of another program that has since been given the number is left alone.
#[cfg(windows)]
pub fn kill_qemu(pid_file: &PidFile) -> io::Result<bool> {
    use windows_sys::Win32::System::Threading::{
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    with_qemu(pid_file, PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, |process| {
        // SAFETY: `process` is a valid handle with terminate and synchronize access.
        if unsafe { TerminateProcess(process, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above; waits until the process is gone (its ports are free).
        unsafe { WaitForSingleObject(process, 5000) };
        Ok(true)
    })
}

/// Whether the QEMU that wrote `pid_file` still runs.
#[cfg(unix)]
pub fn runs_qemu(pid_file: &PidFile) -> io::Result<bool> {
    owns_pid_file(pid_file)
}

/// Kills the QEMU that wrote `pid_file` if it still runs, and returns whether it did; a process
/// of another program that has since been given the number is left alone.
#[cfg(unix)]
pub fn kill_qemu(pid_file: &PidFile) -> io::Result<bool> {
    if !owns_pid_file(pid_file)? {
        return Ok(false);
    }
    let pid = pid_file.pid.to_string();
    Ok(std::process::Command::new("kill").args(["-KILL", &pid]).status()?.success())
}

/// Ends a child process when this process ends, however it ends.
///
/// On Windows the child joins a job object that kills its processes when its last handle is
/// closed, which the system does when this process exits. Elsewhere this does nothing: Linux's
/// `PR_SET_PDEATHSIG` fires when the spawning *thread* ends, and machines are started from
/// short-lived worker threads. There, as for QEMU inside WSL, a QEMU outliving a crashed host
/// is found through its pid file at the next start instead.
pub struct KillOnExit {
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
}

// SAFETY: a job handle is a kernel object reference, usable from any thread.
#[cfg(windows)]
unsafe impl Send for KillOnExit {}

impl KillOnExit {
    #[cfg(windows)]
    pub fn new(child: &Child) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: null attributes and name create an anonymous, non-inheritable job.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let guard = Self { job };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is the structure the information class names, passed with its size.
        let set = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        // SAFETY: both handles are valid: the job above, the child's process handle.
        if set == 0 || unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(guard)
    }

    #[cfg(not(windows))]
    pub fn new(_child: &Child) -> io::Result<Self> {
        Ok(Self {})
    }
}

#[cfg(windows)]
impl Drop for KillOnExit {
    fn drop(&mut self) {
        // SAFETY: the job handle is valid and closed exactly once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.job) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_qemu_executables() {
        assert!(is_qemu("qemu-system-arm.exe"));
        assert!(is_qemu("QEMU-System-ARM.EXE"));
        assert!(is_qemu("qemu-system-arm"));
        assert!(!is_qemu("nactwin.exe"));
        assert!(!is_qemu("qemu-img"));
    }

    #[test]
    fn a_qemu_is_known_by_the_pid_file_on_its_command_line() {
        let cmdline = b"/usr/bin/qemu-system-arm\0-M\0virt\0-pidfile\0/run/a/qemu.pid\0";
        assert!(writes_pid_file(cmdline, "/run/a/qemu.pid"));
        assert!(!writes_pid_file(cmdline, "/run/b/qemu.pid"), "another machine's");
        assert!(!writes_pid_file(cmdline, "/run/a/qemu"), "a prefix");
        assert!(!writes_pid_file(b"/usr/bin/vim\0-pidfile\0/run/a/qemu.pid\0", "/run/a/qemu.pid"));
        assert!(!writes_pid_file(b"qemu-system-arm\0/run/a/qemu.pid\0", "/run/a/qemu.pid"));
        assert!(!writes_pid_file(b"", "/run/a/qemu.pid"));
    }

    #[test]
    fn a_qemu_is_known_by_the_pid_file_in_its_arguments() {
        let args = "/opt/bin/qemu-system-arm -M virt -pidfile /run/a b/qemu.pid -S";
        assert!(args_write_pid_file(args, "/run/a b/qemu.pid"));
        assert!(args_write_pid_file("qemu-system-arm -pidfile /run/qemu.pid", "/run/qemu.pid"));
        assert!(!args_write_pid_file(args, "/run/a b/qemu"), "a prefix");
        assert!(!args_write_pid_file(args, "/run/b/qemu.pid"), "another machine's");
        assert!(!args_write_pid_file("vim -pidfile /run/qemu.pid", "/run/qemu.pid"));
    }

    #[test]
    fn a_process_started_after_the_pid_file_was_written_did_not_write_it() {
        let secs = std::time::Duration::from_secs;
        let written = SystemTime::UNIX_EPOCH + secs(1_000_000);
        assert!(started_before(written - secs(60), written));
        assert!(started_before(written + secs(1), written), "within the timestamps' slack");
        assert!(!started_before(written + secs(60), written));
    }

    #[test]
    fn filetimes_count_from_1601() {
        assert_eq!(from_filetime(116_444_736_000_000_000), SystemTime::UNIX_EPOCH);
        let second_later = from_filetime(116_444_736_010_000_000);
        assert_eq!(second_later, SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1));
    }

    #[test]
    fn leaves_other_programs_alone() {
        // This test process is not a QEMU, and was started before the file was "written".
        let pid_file = PidFile {
            pid: std::process::id(),
            path: "qemu.pid".into(),
            written: SystemTime::now(),
        };
        assert!(!kill_qemu(&pid_file).unwrap());
    }
}
