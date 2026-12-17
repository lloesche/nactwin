//! Declarations of everything the plugin calls or shares memory with: winston, the Wayland
//! server library and the C library. All `unsafe` interfacing lives here or right next to the
//! `extern "C"` entry points that winston calls.

pub mod libc;
pub mod wayland;
pub mod winston;

/// Logs through winston (`wlxs_log`) with a `sw-output: ` prefix:
/// `log!(Error, "unable to open %s: %m", path.as_ptr())`.
///
/// The format is a printf format literal; the arguments must be C values that match its
/// conversions (`c_int` for `%d`, `*const c_char` for `%s`, ...).
macro_rules! log {
    ($level:ident, $format:literal $(, $arg:expr)* $(,)?) => {
        // SAFETY: a NUL-terminated format literal; the caller matches the arguments to it.
        unsafe {
            $crate::ffi::winston::wlxs_log(
                $crate::ffi::winston::LogLevel::$level as core::ffi::c_int,
                concat!("sw-output: ", $format, "\0").as_ptr().cast(),
                $($arg),*
            )
        }
    };
}

pub(crate) use log;
