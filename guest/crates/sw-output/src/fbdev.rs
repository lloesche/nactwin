//! Linux framebuffer devices, backed by the shared [`fbdev`] crate with `winston` logging.

use core::ffi::CStr;

use crate::ffi::libc::Errno;
use crate::ffi::log;
use crate::ffi::text::Lossy;

pub use fbdev::Framebuffer;

/// Opens and maps `path`, and unblanks the display. Failures are logged.
pub fn open(path: &CStr) -> Option<Framebuffer> {
    let name = Lossy(path);
    let framebuffer = match Framebuffer::open(path) {
        Ok(fb) => fb,
        Err(fbdev::OpenError::Open(err)) => {
            log!(Error, "unable to open {name}: {}", Errno(err));
            return None;
        }
        Err(fbdev::OpenError::Query(err)) => {
            log!(Error, "{name}: cannot query the screen info: {}", Errno(err));
            return None;
        }
        Err(fbdev::OpenError::Mmap(err)) => {
            log!(Error, "{name}: cannot map the framebuffer: {}", Errno(err));
            return None;
        }
        Err(err) => {
            log!(Error, "{name}: {err}");
            return None;
        }
    };
    if let Err(err) = framebuffer.unblank() {
        log!(Warning, "{name}: cannot unblank: {}", Errno(err));
    }
    Some(framebuffer)
}
