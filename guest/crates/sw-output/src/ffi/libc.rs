//! The C library (EGLIBC 2.11, ARM EABI).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::fmt;

use super::text::Lossy;

#[link(name = "c")]
unsafe extern "C" {
    pub fn free(ptr: *mut c_void);
    fn strerror(errnum: c_int) -> *const c_char;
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
