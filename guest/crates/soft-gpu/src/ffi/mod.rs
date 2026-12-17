//! Declarations shared with C: the C library, EGL and GL, and Wayland's client library (the
//! firmware's own builds of each, or Mesa's).

pub mod egl;
pub mod libc;
pub mod wayland;

/// Logs a line to the system log (see [`libc::log_line`]).
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::ffi::libc::log_line(&alloc::format!($($arg)*))
    };
}
pub(crate) use log;
