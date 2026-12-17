//! The host operating system's process control, for keeping QEMU processes in check: the thin
//! platform layer, and the only place in the crate with `unsafe` (Windows API calls).
//!
//! - [`kill_qemu`]: ends a QEMU left running by an earlier session, by process id;
//! - [`KillOnExit`]: ties a child's life to this process, where the platform allows it.

use std::io;
use std::process::Child;

/// Whether an executable's file name is QEMU's.
fn is_qemu(file_name: &str) -> bool {
    file_name.to_ascii_lowercase().starts_with("qemu-system")
}

/// Kills process `pid` if it runs a QEMU and returns whether it did; a process of another
/// program that has since been given the number is left alone.
#[cfg(windows)]
pub fn kill_qemu(pid: u32) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
        WaitForSingleObject,
    };

    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
    // SAFETY: plain integer arguments; a null handle means there is no such process (or no
    // access to it, which then isn't one of ours).
    let process = unsafe { OpenProcess(access, 0, pid) };
    if process.is_null() {
        return Ok(false);
    }
    let killed = (|| {
        let mut exit_code = 0;
        // SAFETY: `process` is a valid handle and `exit_code` a valid out-pointer.
        if unsafe { GetExitCodeProcess(process, &mut exit_code) } == 0
            || exit_code != STILL_ACTIVE as u32
        {
            return Ok(false);
        }
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        // SAFETY: `path` holds `len` UTF-16 units; the call writes at most that many and
        // updates `len`.
        if unsafe {
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let path = String::from_utf16_lossy(&path[..len as usize]);
        let file_name = path.rsplit(['\\', '/']).next().unwrap_or_default();
        if !is_qemu(file_name) {
            return Ok(false);
        }
        // SAFETY: `process` is a valid handle with terminate and synchronize access.
        if unsafe { TerminateProcess(process, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above; waits until the process is gone (its ports are free).
        unsafe { WaitForSingleObject(process, 5000) };
        Ok(true)
    })();
    // SAFETY: `process` is a valid handle, closed exactly once.
    unsafe { CloseHandle(process) };
    killed
}

/// Kills process `pid` if it runs a QEMU and returns whether it did; a process of another
/// program that has since been given the number is left alone.
#[cfg(unix)]
pub fn kill_qemu(pid: u32) -> io::Result<bool> {
    use std::process::{Command, Stdio};

    let pid = pid.to_string();
    let ps = Command::new("ps").args(["-p", &pid, "-o", "comm="]).stderr(Stdio::null()).output()?;
    let command = String::from_utf8_lossy(&ps.stdout);
    let file_name = command.trim().rsplit('/').next().unwrap_or_default();
    if !ps.status.success() || !is_qemu(file_name) {
        return Ok(false);
    }
    Ok(Command::new("kill").args(["-KILL", &pid]).status()?.success())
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
    fn leaves_other_programs_alone() {
        // This test process is not a QEMU.
        assert!(!kill_qemu(std::process::id()).unwrap());
    }
}
