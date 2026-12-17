//! Declarations of everything the plugin calls or shares memory with: winston, the Wayland
//! server library and the C library. All `unsafe` interfacing lives here or right next to the
//! `extern "C"` entry points that winston calls.

pub mod libc;
pub mod text;
pub mod wayland;
pub mod winston;

/// Logs through winston with a `sw-output: ` prefix, in Rust format syntax:
/// `log!(Error, "unable to open {}: {}", Lossy(path), Errno::last())`.
///
/// The message is formatted on the stack and cut short if it is long; see [`winston::log`].
macro_rules! log {
    ($level:ident, $($arg:tt)+) => {
        $crate::ffi::winston::log($crate::ffi::winston::LogLevel::$level, format_args!($($arg)+))
    };
}

pub(crate) use log;
