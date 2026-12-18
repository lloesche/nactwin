//! Thin, documented Linux `libc` FFI wrappers used by `nac-bench`.
//!
//! Confining all raw Linux syscalls (`uname`, `SYS_getpid`, `pipe2`, `fork`, `execve`, `waitpid`,
//! `mmap`, `statfs`, `sched_setaffinity`) here keeps [`crate::bench`] safe and easy to audit.

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

const DEFAULT_PAGE_BYTES: usize = 4096;

/// Returns `(machine, kernel_release)` from `uname(2)`, falling back to `"unknown"`.
pub fn uname_machine_release() -> (String, String) {
    // SAFETY: `libc::utsname` is plain old data initialized by `uname(2)`.
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut uts) } == 0 {
        (c_buf_to_string(&uts.machine), c_buf_to_string(&uts.release))
    } else {
        ("unknown".into(), "unknown".into())
    }
}

fn c_buf_to_string(buf: &[libc::c_char]) -> String {
    // SAFETY: `uname(2)` guarantees NUL-terminated strings within `utsname` buffers.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

/// Invokes raw `SYS_getpid`, bypassing any libc PID caching.
#[inline(always)]
pub fn raw_getpid() -> isize {
    // SAFETY: `SYS_getpid` takes no arguments and has no side effects.
    unsafe { libc::syscall(libc::SYS_getpid) as isize }
}

/// Queries the OS page size via `sysconf(_SC_PAGESIZE)`, guaranteeing a power of two dividing
/// `max_chunk` (falling back to 4096).
pub fn os_page_size(max_chunk: usize) -> usize {
    // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(size)
        .ok()
        .filter(|&n| {
            n.is_power_of_two() && (512..=max_chunk).contains(&n) && max_chunk.is_multiple_of(n)
        })
        .unwrap_or(DEFAULT_PAGE_BYTES)
}

/// Checks whether `dir` resides on a `tmpfs` filesystem, returning `(is_tmpfs, raw_f_type)`.
pub fn statfs_is_tmpfs(dir: &Path) -> Result<(bool, u64), String> {
    let c_dir = path_to_cstring(dir)?;
    // SAFETY: `statfs` writes into a valid zeroed `libc::statfs` struct.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_dir.as_ptr(), &mut st) } != 0 {
        return Err(format!("statfs {} failed: {}", dir.display(), io::Error::last_os_error()));
    }
    // Cast both sides to `u64` so 32-bit (`i32`) and 64-bit (`i64`/`u64`) musl targets match.
    let f_type = st.f_type as u64;
    Ok((f_type == (libc::TMPFS_MAGIC as u64), f_type))
}

/// Converts a Unix path into a NUL-terminated `CString`.
pub fn path_to_cstring(path: &Path) -> Result<CString, String> {
    let bytes = OsStr::as_bytes(path.as_os_str());
    CString::new(bytes).map_err(|_| format!("path contains NUL byte: {}", path.display()))
}

/// Creates a `CLOEXEC` pipe returning owned `(read_end, write_end)` file descriptors.
pub fn create_pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-int array.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(format!("pipe2 failed: {}", io::Error::last_os_error()));
    }
    // SAFETY: `pipe2(2)` succeeded and returned two newly opened, owned file descriptors.
    let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    Ok((read, write))
}

/// Outcome of a single-byte pipe read.
pub enum PipeRead {
    Byte,
    Eof,
    Err(i32),
}

/// Allocation-free single-byte pipe read safe to call in a post-`fork` child.
pub fn read_byte_raw(fd: libc::c_int, out: &mut u8) -> PipeRead {
    loop {
        // SAFETY: `out` points to one writable byte.
        let n = unsafe { libc::read(fd, ptr::from_mut(out).cast(), 1) };
        if n == 1 {
            return PipeRead::Byte;
        }
        if n == 0 {
            return PipeRead::Eof;
        }
        let errno = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        if errno == libc::EINTR {
            continue;
        }
        return PipeRead::Err(errno);
    }
}

/// Allocation-free single-byte pipe write safe to call in a post-`fork` child. Returns `0` on
/// success or a positive `errno` on failure.
pub fn write_byte_raw(fd: libc::c_int, byte: u8) -> i32 {
    loop {
        // SAFETY: `&byte` points to one readable byte.
        let n = unsafe { libc::write(fd, ptr::from_ref(&byte).cast(), 1) };
        if n == 1 {
            return 0;
        }
        let errno = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        if errno == libc::EINTR {
            continue;
        }
        return errno;
    }
}

/// Pins the calling thread to CPU 0, returning whether `sched_setaffinity` succeeded.
fn pin_to_cpu0() -> bool {
    // SAFETY: `cpu_set_t` initialized with `CPU_ZERO`/`CPU_SET` and passed to `sched_setaffinity`.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(0, &mut set);
        libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set) == 0
    }
}

/// Restores the calling thread's CPU affinity mask on drop so subsequent tests are unaffected.
pub struct AffinityGuard {
    previous: Option<libc::cpu_set_t>,
    pinned: bool,
}

impl AffinityGuard {
    /// Saves the current affinity mask and attempts to pin to CPU 0.
    pub fn pin_cpu0() -> Self {
        // SAFETY: `cpu_set_t` is zero-initialized and passed to `sched_getaffinity`.
        let previous = unsafe {
            let mut prev: libc::cpu_set_t = std::mem::zeroed();
            if libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut prev) == 0 {
                Some(prev)
            } else {
                None
            }
        };
        let pinned = pin_to_cpu0();
        Self { previous, pinned }
    }

    /// Whether pinning to CPU 0 succeeded.
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }
}

impl Drop for AffinityGuard {
    fn drop(&mut self) {
        if self.pinned
            && let Some(ref prev) = self.previous
        {
            // SAFETY: restores the affinity mask obtained from `sched_getaffinity`.
            unsafe {
                libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), prev);
            }
        }
    }
}

/// Forks the pipe ping-pong echo child (single-threaded caller; child is allocation-free).
pub fn spawn_pipe_echo_child(
    p2c_r: &OwnedFd,
    p2c_w: &OwnedFd,
    c2p_r: &OwnedFd,
    c2p_w: &OwnedFd,
) -> Result<ChildGuard, String> {
    let p2c_r_raw = p2c_r.as_raw_fd();
    let p2c_w_raw = p2c_w.as_raw_fd();
    let c2p_r_raw = c2p_r.as_raw_fd();
    let c2p_w_raw = c2p_w.as_raw_fd();

    // SAFETY: single-threaded benchmark context; child uses only async-signal-safe syscalls with
    // zero heap allocation and terminates via `_exit`.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(format!("fork failed: {}", io::Error::last_os_error()));
    }
    if pid == 0 {
        unsafe {
            libc::close(p2c_w_raw);
            libc::close(c2p_r_raw);
        }
        let mut byte = 0u8;
        loop {
            match read_byte_raw(p2c_r_raw, &mut byte) {
                PipeRead::Byte => {
                    if write_byte_raw(c2p_w_raw, byte) != 0 {
                        unsafe { libc::_exit(1) };
                    }
                }
                PipeRead::Eof => unsafe { libc::_exit(0) },
                PipeRead::Err(_) => unsafe { libc::_exit(1) },
            }
        }
    }
    Ok(ChildGuard { pid })
}

/// Forks and `execve`s `program` with pre-built `argv` (NUL-terminated) and empty environment.
pub fn spawn_exec_child(program: &CString, argv: &[CString]) -> Result<ChildGuard, String> {
    let mut argv_ptrs: Vec<*const libc::c_char> = argv.iter().map(|s| s.as_ptr()).collect();
    argv_ptrs.push(ptr::null());
    let envp: [*const libc::c_char; 1] = [ptr::null()];

    // SAFETY: all `CString`s and pointer arrays are constructed before `fork()`; child only calls
    // async-signal-safe `execve` and `_exit`.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(format!("fork failed: {}", io::Error::last_os_error()));
    }
    if pid == 0 {
        unsafe {
            libc::execve(program.as_ptr(), argv_ptrs.as_ptr(), envp.as_ptr());
            let code = match io::Error::last_os_error().raw_os_error() {
                Some(libc::ENOEXEC) => 126,
                _ => 127,
            };
            libc::_exit(code);
        }
    }
    Ok(ChildGuard { pid })
}

/// RAII guard that reaps a forked child process if an error returns before [`ChildGuard::wait`].
pub struct ChildGuard {
    pid: libc::pid_t,
}

impl ChildGuard {
    /// Waits for the child to terminate (`EINTR`-safe) and returns its exit status code.
    /// Termination by signal or unexpected status is returned as an error.
    pub fn wait(mut self, label: &str) -> Result<i32, String> {
        let pid = self.pid;
        self.pid = -1;
        let mut status: libc::c_int = 0;
        loop {
            // SAFETY: valid pointer to `status`.
            let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(format!("waitpid({label}) failed: {err}"));
            }
            break;
        }
        if libc::WIFEXITED(status) {
            Ok(libc::WEXITSTATUS(status))
        } else if libc::WIFSIGNALED(status) {
            Err(format!("{label} killed by signal {}", libc::WTERMSIG(status)))
        } else {
            Err(format!("{label} ended abnormally (status {status})"))
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.pid > 0 {
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
                let mut status: libc::c_int = 0;
                while libc::waitpid(self.pid, &mut status, 0) < 0
                    && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                {
                }
            }
        }
    }
}

/// Anonymous private RW memory mapping unmapped automatically on drop (or explicitly via `unmap`).
pub struct AnonMapping {
    ptr: *mut libc::c_void,
    len: usize,
}

impl AnonMapping {
    /// Maps `len` bytes of anonymous private read-write memory.
    pub fn new(len: usize) -> Result<Self, String> {
        // SAFETY: anonymous private RW mapping of non-zero length, checked for `MAP_FAILED`.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(format!("mmap failed: {}", io::Error::last_os_error()));
        }
        Ok(Self { ptr, len })
    }

    /// Touches one byte in every `page_bytes`-sized page to force demand-zero minor page faults.
    pub fn touch_pages(&mut self, page_bytes: usize) {
        let base = self.ptr.cast::<u8>();
        for offset in (0..self.len).step_by(page_bytes) {
            // SAFETY: `offset < self.len` inside the valid RW mapping.
            unsafe { ptr::write_volatile(base.add(offset), (offset >> 12) as u8) };
        }
    }

    /// Unmaps the region explicitly, returning any `munmap(2)` error.
    pub fn unmap(mut self) -> Result<(), String> {
        let ptr = self.ptr;
        let len = self.len;
        self.ptr = ptr::null_mut();
        // SAFETY: unmapping the exact region returned by `mmap`.
        if unsafe { libc::munmap(ptr, len) } != 0 {
            return Err(format!("munmap failed: {}", io::Error::last_os_error()));
        }
        Ok(())
    }
}

impl Drop for AnonMapping {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: unmapping the exact region returned by `mmap`.
            unsafe {
                libc::munmap(self.ptr, self.len);
            }
        }
    }
}
