//! The C library (EGLIBC 2.11, ARM EABI): dynamic loading, files, memory maps, threads.

use core::ffi::{CStr, c_char, c_int, c_long, c_uint, c_void};

const O_RDONLY: c_int = 0;
const O_CLOEXEC: c_int = 0o2000000;

pub const RTLD_NOW: c_int = 0x2;
pub const RTLD_LOCAL: c_int = 0;
/// Only find a library already loaded; don't load it.
pub const RTLD_NOLOAD: c_int = 0x4;

pub const PROT_READ: c_int = 1;
pub const PROT_WRITE: c_int = 2;
pub const MAP_SHARED: c_int = 1;
pub const MAP_FAILED: *mut c_void = !0 as *mut c_void;

pub const POLLIN: i16 = 0x1;
pub const EINTR: c_int = 4;

const STDERR: c_int = 2;

/// `struct pollfd`.
#[repr(C)]
pub struct PollFd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}

/// `pthread_mutex_t` on 32-bit ARM glibc: 24 bytes, all zero when statically initialised.
#[repr(C, align(4))]
pub struct PthreadMutex([u8; 24]);

impl PthreadMutex {
    pub const INIT: PthreadMutex = PthreadMutex([0; 24]);
}

pub type PthreadKey = c_uint;

#[link(name = "c")]
unsafe extern "C" {
    pub fn getenv(name: *const c_char) -> *mut c_char;
    pub fn setenv(name: *const c_char, value: *const c_char, overwrite: c_int) -> c_int;

    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    pub fn mkstemp(template: *mut c_char) -> c_int;
    pub fn unlink(path: *const c_char) -> c_int;
    pub fn ftruncate(fd: c_int, length: c_long) -> c_int;
    pub fn close(fd: c_int) -> c_int;
    pub fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    pub fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: c_long,
    ) -> *mut c_void;
    pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
    pub fn poll(fds: *mut PollFd, count: c_uint, timeout_ms: c_int) -> c_int;
    fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
    fn __errno_location() -> *mut c_int;
    fn isatty(fd: c_int) -> c_int;
    fn syslog(priority: c_int, format: *const c_char, ...);
}

/// This thread's `errno`.
pub fn errno() -> c_int {
    // SAFETY: glibc's errno location is valid for the calling thread.
    unsafe { *__errno_location() }
}

/// `struct timespec` on 32-bit ARM.
#[repr(C)]
struct Timespec {
    seconds: c_long,
    nanoseconds: c_long,
}

const CLOCK_MONOTONIC: c_int = 1;

// EGLIBC 2.11 has the clocks in librt.
#[link(name = "rt")]
unsafe extern "C" {
    fn clock_gettime(clock: c_int, time: *mut Timespec) -> c_int;
}

/// Milliseconds on the monotonic clock, from an arbitrary start.
pub fn monotonic_ms() -> i64 {
    let mut time = Timespec { seconds: 0, nanoseconds: 0 };
    // SAFETY: writes the time to `time`; CLOCK_MONOTONIC always exists on Linux.
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut time) };
    i64::from(time.seconds) * 1000 + i64::from(time.nanoseconds) / 1_000_000
}

/// Sleeps for `ms` milliseconds (`0` returns immediately), standing in for fbdev vsync so
/// `GenKit`'s cluster render thread doesn't spin unboundedly between `eglSwapBuffers` calls.
pub fn sleep_ms(ms: u32) {
    if ms == 0 {
        return;
    }
    let req = Timespec {
        seconds: (ms / 1000) as c_long,
        nanoseconds: ((ms % 1000) * 1_000_000) as c_long,
    };
    // SAFETY: valid timespec, NULL remainder.
    unsafe { nanosleep(&req, core::ptr::null_mut()) };
}

#[link(name = "dl")]
unsafe extern "C" {
    pub fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    pub fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    pub fn dlerror() -> *mut c_char;
}

#[link(name = "pthread")]
unsafe extern "C" {
    pub fn pthread_mutex_lock(mutex: *mut PthreadMutex) -> c_int;
    pub fn pthread_mutex_unlock(mutex: *mut PthreadMutex) -> c_int;
    pub fn pthread_key_create(
        key: *mut PthreadKey,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int;
    pub fn pthread_getspecific(key: PthreadKey) -> *mut c_void;
    pub fn pthread_setspecific(key: PthreadKey, value: *const c_void) -> c_int;
}

/// Reads up to `buf.len()` bytes from `path` into `buf`, returning the prefix read, or `None` if
/// the file can't be opened or read.
pub fn read_small<'a>(path: &CStr, buf: &'a mut [u8]) -> Option<&'a [u8]> {
    // SAFETY: `path` is NUL-terminated.
    let fd = unsafe { open(path.as_ptr(), O_RDONLY | O_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let mut filled = 0;
    while filled < buf.len() {
        // SAFETY: writes into the unfilled tail of `buf`.
        let n = unsafe { read(fd, buf[filled..].as_mut_ptr().cast(), buf.len() - filled) };
        if n < 0 {
            if errno() == EINTR {
                continue;
            }
            // SAFETY: `fd` is ours.
            unsafe { close(fd) };
            return None;
        }
        if n == 0 {
            break;
        }
        filled += n as usize;
    }
    // SAFETY: `fd` is ours.
    unsafe { close(fd) };
    Some(&buf[..filled])
}

/// The last `dlopen`/`dlsym` failure, for messages.
pub fn dl_error() -> &'static str {
    // SAFETY: dlerror returns NULL or a NUL-terminated message valid until the next dl call.
    let message = unsafe { dlerror() };
    if message.is_null() {
        return "unknown error";
    }
    // SAFETY: see above.
    unsafe { CStr::from_ptr(message) }.to_str().unwrap_or("(not UTF-8)")
}

/// syslog's facility and level for this library's messages.
const LOG_USER_NOTICE: c_int = (1 << 3) | 5;

/// Logs `soft-gpu: <text>` to the system log, under the program's name: the firmware's journal
/// takes it and passes it on to DLT, whatever the service did with its standard error (the
/// navigation's units discard it). Written to standard error as well where that is a terminal,
/// for a program started by hand.
pub fn log_line(text: &str) {
    // The text goes with its length, so it needs no terminating NUL.
    let length = c_int::try_from(text.len()).unwrap_or(c_int::MAX);
    // SAFETY: the format takes one length and one pointer to at least that many bytes.
    unsafe { syslog(LOG_USER_NOTICE, c"soft-gpu: %.*s".as_ptr(), length, text.as_ptr()) };
    // SAFETY: plain call on a file descriptor.
    if unsafe { isatty(STDERR) } == 1 {
        for part in ["soft-gpu: ", text, "\n"] {
            // SAFETY: writes `part.len()` bytes from a valid string; failures aren't actionable.
            unsafe { write(STDERR, part.as_ptr().cast(), part.len()) };
        }
    }
}
