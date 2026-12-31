//! The C library (EGLIBC 2.11, ARM EABI).

use core::ffi::{CStr, c_char, c_int, c_long, c_void};
use core::fmt;

use super::text::Lossy;

const CLOCK_MONOTONIC: c_int = 1;

#[repr(C)]
struct Timespec {
    seconds: c_long,
    nanoseconds: c_long,
}

#[link(name = "c")]
unsafe extern "C" {
    pub fn free(ptr: *mut c_void);
    fn strerror(errnum: c_int) -> *const c_char;
}

#[link(name = "rt")]
unsafe extern "C" {
    fn clock_gettime(clock_id: c_int, tp: *mut Timespec) -> c_int;
}

/// Milliseconds on the monotonic clock, from an arbitrary start.
pub fn monotonic_ms() -> i64 {
    let mut time = Timespec { seconds: 0, nanoseconds: 0 };
    // SAFETY: writes into `time`; `CLOCK_MONOTONIC` is always available on Linux.
    unsafe { clock_gettime(CLOCK_MONOTONIC, &mut time) };
    i64::from(time.seconds) * 1000 + i64::from(time.nanoseconds) / 1_000_000
}

/// A C library error code; shows as its description, like `%m`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub c_int);

impl fmt::Display for Errno {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // SAFETY: strerror returns a NUL-terminated string that stays valid until the next
        // strerror call; it is copied out before anything else runs (the plugin is
        // single-threaded, on winston's event loop).
        let description = unsafe { strerror(self.0) };
        if description.is_null() {
            return write!(f, "error {}", self.0);
        }
        // SAFETY: as above.
        Lossy(unsafe { CStr::from_ptr(description) }).fmt(f)
    }
}
