//! Subprocess execution helpers for the Windows USB passthrough backend.
//!
//! Spawns non-elevated console helpers (`usbipd state`, read-only PowerShell firewall queries,
//! `winget install`) with `CREATE_NO_WINDOW`, bounded stdout/stderr pipes, a kill-on-close Win32
//! Job Object ([`JobGuard`]) so grandchildren that inherit pipe handles terminate cleanly on exit,
//! timeout, or shutdown, and an RAII [`ChildGuard`] that always reaps the child and joins its
//! pipe reader threads.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// Poll interval while waiting on child processes so shutdown cancels them promptly.
const WAIT_POLL: Duration = Duration::from_millis(25);

/// Owns a Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
///
/// Assigning a helper [`Child`] to this job ensures dropping the guard kills the child *and* any
/// grandchildren it spawned, preventing leaked pipe write handles from deadlocking stdout/stderr
/// reader threads on exit, timeout, or shutdown.
struct JobGuard {
    _job: OwnedHandle,
}

impl JobGuard {
    /// Creates a kill-on-close job object and assigns `child` to it.
    fn attach_child(child: &Child) -> io::Result<Self> {
        // SAFETY: Null attributes and name create a private anonymous, non-inheritable job.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a valid newly created job handle owned exclusively here.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` matches `JobObjectExtendedLimitInformation` with its exact byte length.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        // SAFETY: Both `job` and `child` own valid live Win32 handles.
        if set == 0
            || unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { _job: job })
    }
}

/// How [`run_command_status`] bounds and decodes a subprocess's stdout stream.
#[derive(Clone, Copy)]
pub(super) enum StdoutMode {
    /// Fail if stdout exceeds `limit` bytes or contains invalid UTF-8 (for structured JSON tools).
    ExactCap(usize),
    /// Retain up to `keep` bytes for diagnostics and drain any excess to EOF without breaking the
    /// pipe, decoding lossily (for noisy/localized progress tools like `winget`).
    TruncateAndDrain(usize),
}

pub(super) struct CommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Owns a spawned helper child, its kill-on-close Job Object, and its pipe reader threads,
/// guaranteeing that every early return, timeout, shutdown, or error terminates the entire child
/// process tree and joins its threads without deadlocking on inherited pipe handles.
struct ChildGuard {
    child: Child,
    job: Option<JobGuard>,
    out_reader: Option<JoinHandle<io::Result<Vec<u8>>>>,
    err_reader: Option<JoinHandle<io::Result<Vec<u8>>>>,
    reaped: bool,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Drop the kill-on-close job first so any grandchildren holding inherited stdout or
        // stderr pipe write handles terminate before we reap the child or join the readers.
        self.job.take();
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
        if let Some(handle) = self.out_reader.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.err_reader.take() {
            let _ = handle.join();
        }
    }
}

/// Runs a non-elevated console helper with `CREATE_NO_WINDOW`, bounded stdout/stderr pipes, a
/// timeout, and prompt cancellation when `shutdown` is set. Returns strict UTF-8 `stdout` if exit
/// code is `0`.
pub(super) fn run_command_capture(
    program: &OsStr,
    args: &[&str],
    timeout: Duration,
    max_stdout: usize,
    shutdown: &AtomicBool,
) -> io::Result<String> {
    let output =
        run_command_status(program, args, timeout, StdoutMode::ExactCap(max_stdout), shutdown)?;
    if output.exit_code == Some(0) {
        return Ok(output.stdout);
    }
    let detail = output.stderr.trim();
    let code = output.exit_code.map_or_else(|| "unknown".into(), |c| c.to_string());
    let message = if detail.is_empty() {
        format!("{} exited with code {code}", program.to_string_lossy())
    } else {
        format!("{} failed (exit code {code}): {detail}", program.to_string_lossy())
    };
    Err(io::Error::other(message))
}

fn read_capped_and_drain(mut reader: impl Read, keep: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.by_ref().take(keep as u64).read_to_end(&mut buf)?;
    io::copy(&mut reader, &mut io::sink())?;
    Ok(buf)
}

pub(super) fn run_command_status(
    program: &OsStr,
    args: &[&str],
    timeout: Duration,
    stdout_mode: StdoutMode,
    shutdown: &AtomicBool,
) -> io::Result<CommandOutput> {
    if shutdown.load(Ordering::SeqCst) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "shutting down"));
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    let child = cmd.spawn()?;
    let job = match JobGuard::attach_child(&child) {
        Ok(job) => Some(job),
        Err(err) => {
            log::debug!("usb: could not attach {} to job object: {err}", program.to_string_lossy());
            None
        }
    };
    let mut guard = ChildGuard { child, job, out_reader: None, err_reader: None, reaped: false };
    let stdout =
        guard.child.stdout.take().ok_or_else(|| io::Error::other("missing stdout pipe"))?;
    let stderr =
        guard.child.stderr.take().ok_or_else(|| io::Error::other("missing stderr pipe"))?;

    // Drain stdout and stderr concurrently so the child cannot deadlock on full OS pipe buffers.
    guard.out_reader = Some(thread::Builder::new().name("usb-cmd-stdout".into()).spawn(
        move || match stdout_mode {
            StdoutMode::ExactCap(limit) => {
                let mut buf = Vec::new();
                stdout.take(limit as u64 + 1).read_to_end(&mut buf)?;
                Ok(buf)
            }
            StdoutMode::TruncateAndDrain(keep) => read_capped_and_drain(stdout, keep),
        },
    )?);
    guard.err_reader = Some(
        thread::Builder::new()
            .name("usb-cmd-stderr".into())
            .spawn(move || read_capped_and_drain(stderr, 64 * 1024))?,
    );

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = guard.child.try_wait()? {
            guard.reaped = true;
            break status;
        }
        if shutdown.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "shutting down"));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{} timed out", program.to_string_lossy()),
            ));
        }
        thread::sleep(WAIT_POLL);
    };

    // Close the kill-on-close job before joining pipe readers so any leftover non-elevated
    // grandchild that inherited stdout/stderr handles exits and closes the write end promptly.
    guard.job.take();

    let out = guard
        .out_reader
        .take()
        .ok_or_else(|| io::Error::other("missing stdout reader"))?
        .join()
        .map_err(|_| io::Error::other("stdout reader panicked"))??;
    let err = guard
        .err_reader
        .take()
        .ok_or_else(|| io::Error::other("missing stderr reader"))?
        .join()
        .map_err(|_| io::Error::other("stderr reader panicked"))??;
    let stdout = match stdout_mode {
        StdoutMode::ExactCap(limit) => {
            if out.len() > limit {
                return Err(io::Error::other("command output exceeded size limit"));
            }
            String::from_utf8(out).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        }
        StdoutMode::TruncateAndDrain(_) => String::from_utf8_lossy(&out).into_owned(),
    };
    let stderr = String::from_utf8_lossy(&err).into_owned();
    Ok(CommandOutput { exit_code: status.code(), stdout, stderr })
}
