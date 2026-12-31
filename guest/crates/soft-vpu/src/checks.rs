//! Runtime ABI/safety checks, fault injection (`busy` and `hang`), and CarPlay `/proc/self/maps`
//! isolation guard.

use alloc::string::String;
use core::ffi::{CStr, c_char};
#[cfg(target_os = "linux")]
use core::ffi::{c_int, c_void};
use core::fmt::{self, Write};

use crate::abi::RetCode;

/// Every enforced ABI / safety rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// `vpu_Init` must be called before any other `vpu_*` call.
    NotInitialized,
    /// `DecOpenParam` field invalid (`bitstreamFormat`, `bitstreamBuffer` alignment/size,
    /// `filePlayEnable`, `chromaInterleave`, `mapType`, `bitstreamMode`, `psSaveBuffer`).
    InvalidOpenParam,
    /// `vpu_DecGetInitialInfo` called without `vpu_DecSetEscSeqInit(1)`.
    MissingEscSeqInit,
    /// `vpu_DecGetInitialInfo` called more than once.
    InitialInfoCalledBefore,
    /// Picture width or height `< 64`.
    InvalidPicSize,
    /// `stride < width`, `stride % 8 != 0`, or `FrameBuffer.strideY`/`strideC` mismatch.
    InvalidStride,
    /// Fewer framebuffers than `minFrameBufferCount`.
    InsufficientFrameBuffers,
    /// Invalid or overlapping `sliceSaveBuffer` or `bufY`/`bufCb`/`bufMvCol`.
    InvalidFrameBuffer,
    /// `vpu_DecClrDispFlag` called while a decode is in flight.
    ClrDispWhileBusy,
    /// `vpu_DecClrDispFlag` index out of range.
    ClrDispInvalidIndex,
    /// Out-of-sequence call (`GetOutputInfo` before wait / without start / after reset,
    /// `RegisterFrameBuffer` / `StartOneFrame` / `BitBufferFlush` / `SWReset` out of order).
    WrongCallSequence,
    /// `vpu_DecClose` called while a decode is still in flight.
    CloseWhileBusy,
    /// `IOFreeVirtMem` / `IOFreePhyMem` called while a handle is open.
    FreeWhileOpen,
    /// `vpu_UnInit` called with an open handle or leaked `IOGetPhyMem` buffers.
    LeakedAtUninit,
    /// Null pointer or invalid handle/size argument.
    InvalidParam,
}

impl Rule {
    pub const fn code(self) -> &'static str {
        match self {
            Self::NotInitialized => "R01",
            Self::InvalidOpenParam => "R02",
            Self::MissingEscSeqInit => "R03",
            Self::InitialInfoCalledBefore => "R04",
            Self::InvalidPicSize => "R05",
            Self::InvalidStride => "R06",
            Self::InsufficientFrameBuffers => "R07",
            Self::InvalidFrameBuffer => "R08",
            Self::ClrDispWhileBusy => "R09",
            Self::ClrDispInvalidIndex => "R10",
            Self::WrongCallSequence => "R11",
            Self::CloseWhileBusy => "R12",
            Self::FreeWhileOpen => "R13",
            Self::LeakedAtUninit => "R14",
            Self::InvalidParam => "R15",
        }
    }
}

/// A contract violation returned by engine methods and reported in one place.
#[derive(Debug)]
pub struct Violation {
    pub rule: Rule,
    pub ret: RetCode,
    pub msg: String,
}

impl Violation {
    pub fn new(rule: Rule, ret: RetCode, msg: impl Into<String>) -> Self {
        Self { rule, ret, msg: msg.into() }
    }
}

/// Fault-injection modes configured via `NAC_VPU_FAULT` (only `busy` and `hang`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FaultMode {
    #[default]
    None,
    /// Simulate another process holding the shared VPU lock: each `StartOneFrame` holds the lock
    /// briefly so a picture waits.
    Busy,
    /// Simulate a hung decoder: `vpu_IsBusy()` stays `1` until `vpu_SWReset()` is called.
    Hang,
}

/// Delay applied under `NAC_VPU_FAULT=busy` to simulate contention on the shared VPU lock.
pub const BUSY_FAULT_DELAY_MS: u32 = 120;

/// Runtime policy read from environment variables (or set explicitly in host unit tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    pub strict: bool,
    pub fault: FaultMode,
}

impl Policy {
    pub fn from_env() -> Self {
        let strict = !env_eq(c"NAC_VPU_STRICT", b"0");
        let fault = if env_eq(c"NAC_VPU_FAULT", b"busy") {
            FaultMode::Busy
        } else if env_eq(c"NAC_VPU_FAULT", b"hang") {
            FaultMode::Hang
        } else {
            FaultMode::None
        };
        Self { strict, fault }
    }
}

/// Logs an informational notice or non-fatal warning without triggering strict abort.
pub fn log_notice(msg: fmt::Arguments<'_>) {
    log_stderr(format_args!("soft-vpu: {msg}\n"));
}

/// Logs a violation to `stderr` and, when `strict` is set, aborts the process immediately.
pub fn report(policy: Policy, rule: Rule, msg: fmt::Arguments<'_>, ret: RetCode) -> RetCode {
    log_stderr(format_args!("soft-vpu: [{}] {msg} (ret={ret})\n", rule.code()));
    if policy.strict {
        abort_now();
    }
    ret
}

const CINEMO_NEEDLE: &[u8] = b"libNmeVideoVPU";

/// Pure check on `/proc/self/maps` bytes: returns `true` when Cinemo's VPU plug-in is mapped.
pub fn maps_contains_cinemo_vpu(maps: &str) -> bool {
    maps.as_bytes().windows(CINEMO_NEEDLE.len()).any(|w| w == CINEMO_NEEDLE)
}

/// Returns `true` if the current process has `libNmeVideoVPU` mapped (CarPlay / Android Auto /
/// Cinemo media player) OR if `/proc/self/maps` cannot be read (fail closed so Cinemo can never
/// accidentally slip past the guard).
pub fn is_cinemo_or_unreadable_maps() -> bool {
    #[cfg(target_os = "linux")]
    {
        read_proc_self_maps_contains_cinemo().unwrap_or(true)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn read_proc_self_maps_contains_cinemo() -> Result<bool, ()> {
    const O_RDONLY: c_int = 0;
    const EINTR: c_int = 4;
    unsafe extern "C" {
        fn open(path: *const c_char, oflag: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
        fn __errno_location() -> *mut c_int;
    }
    // SAFETY: NUL-terminated path; fd is closed before returning.
    let fd = unsafe { open(c"/proc/self/maps".as_ptr(), O_RDONLY) };
    if fd < 0 {
        return Err(());
    }
    let mut buf = [0u8; 4096];
    let mut tail_len = 0usize;
    let mut result = Ok(false);
    loop {
        // SAFETY: `&mut buf[tail_len..]` is valid writable memory.
        let n = unsafe { read(fd, buf.as_mut_ptr().add(tail_len).cast(), buf.len() - tail_len) };
        if n < 0 {
            // SAFETY: `__errno_location` returns thread-local errno pointer.
            if unsafe { *__errno_location() } == EINTR {
                continue;
            }
            result = Err(());
            break;
        }
        if n == 0 {
            break;
        }
        let total = tail_len + n as usize;
        if buf[..total].windows(CINEMO_NEEDLE.len()).any(|w| w == CINEMO_NEEDLE) {
            result = Ok(true);
            break;
        }
        let keep = total.min(CINEMO_NEEDLE.len() - 1);
        buf.copy_within(total - keep..total, 0);
        tail_len = keep;
    }
    // SAFETY: `fd >= 0`.
    unsafe { close(fd) };
    result
}

fn env_eq(name: &CStr, expected: &[u8]) -> bool {
    unsafe extern "C" {
        fn getenv(name: *const c_char) -> *const c_char;
    }
    // SAFETY: `name` is NUL-terminated.
    let val = unsafe { getenv(name.as_ptr()) };
    if val.is_null() {
        return false;
    }
    // SAFETY: `getenv` returns a NUL-terminated C string.
    unsafe { CStr::from_ptr(val) }.to_bytes() == expected
}

fn abort_now() -> ! {
    unsafe extern "C" {
        fn abort() -> !;
    }
    // SAFETY: terminates the process immediately in strict test mode.
    unsafe { abort() }
}

pub fn sleep_ms(ms: u32) {
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn usleep(usec: u32) -> c_int;
        }
        // SAFETY: plain POSIX sleep.
        unsafe {
            let _ = usleep(ms.saturating_mul(1000));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = ms;
    }
}

struct StackBuf {
    buf: [u8; 256],
    len: usize,
}

impl Write for StackBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let avail = self.buf.len() - self.len;
        let bytes = s.as_bytes();
        let n = bytes.len().min(avail);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
        Ok(())
    }
}

fn log_stderr(args: fmt::Arguments<'_>) {
    let mut out = StackBuf { buf: [0u8; 256], len: 0 };
    let _ = out.write_fmt(args);
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        }
        // SAFETY: writes formatted bytes to stderr (fd 2).
        unsafe {
            let _ = write(2, out.buf.as_ptr().cast(), out.len);
        }
    }
    #[cfg(all(not(target_os = "linux"), test))]
    {
        if let Ok(s) = core::str::from_utf8(&out.buf[..out.len]) {
            std::eprint!("{s}");
        }
    }
}
