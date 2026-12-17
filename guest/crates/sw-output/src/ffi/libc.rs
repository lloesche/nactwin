//! The C library (EGLIBC 2.11, ARM EABI) and the Linux fbdev ABI.

use core::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use core::fmt;

use super::text::Lossy;

pub const O_RDWR: c_int = 0o2;
pub const O_CLOEXEC: c_int = 0o2000000;

pub const PROT_READ: c_int = 1;
pub const PROT_WRITE: c_int = 2;
pub const MAP_SHARED: c_int = 1;
pub const MAP_FAILED: *mut c_void = !0 as *mut c_void;

#[link(name = "c")]
unsafe extern "C" {
    pub fn malloc(size: usize) -> *mut c_void;
    pub fn calloc(count: usize, size: usize) -> *mut c_void;
    pub fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
    pub fn memalign(alignment: usize, size: usize) -> *mut c_void;
    pub fn free(ptr: *mut c_void);
    pub fn abort() -> !;

    pub fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    pub fn close(fd: c_int) -> c_int;
    pub fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    pub fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i32,
    ) -> *mut c_void;
    pub fn munmap(addr: *mut c_void, len: usize) -> c_int;

    fn __errno_location() -> *mut c_int;
    fn strerror(errnum: c_int) -> *const c_char;
}

/// A C library error code; shows as its description, like `%m`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Errno(pub c_int);

impl Errno {
    /// The calling thread's `errno`, as left by the last failed C library call.
    pub fn last() -> Self {
        // SAFETY: glibc returns the thread's errno location, valid for the thread's lifetime.
        Errno(unsafe { *__errno_location() })
    }
}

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

/// `<linux/fb.h>`.
pub mod fb {
    use core::ffi::c_ulong;

    pub const FBIOGET_VSCREENINFO: c_ulong = 0x4600;
    pub const FBIOGET_FSCREENINFO: c_ulong = 0x4602;
    pub const FBIOBLANK: c_ulong = 0x4611;
    pub const FB_BLANK_UNBLANK: c_ulong = 0;

    /// `struct fb_bitfield`: where a color channel sits in a pixel.
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub struct Bitfield {
        pub offset: u32,
        pub length: u32,
        pub msb_right: u32,
    }

    /// `struct fb_var_screeninfo`.
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    pub struct VarScreeninfo {
        pub xres: u32,
        pub yres: u32,
        pub xres_virtual: u32,
        pub yres_virtual: u32,
        pub xoffset: u32,
        pub yoffset: u32,
        pub bits_per_pixel: u32,
        pub grayscale: u32,
        pub red: Bitfield,
        pub green: Bitfield,
        pub blue: Bitfield,
        pub transp: Bitfield,
        pub nonstd: u32,
        pub activate: u32,
        /// Physical height in mm, 0 if unknown.
        pub height: u32,
        /// Physical width in mm, 0 if unknown.
        pub width: u32,
        pub accel_flags: u32,
        /// Pixel clock in ps, 0 if unknown.
        pub pixclock: u32,
        pub left_margin: u32,
        pub right_margin: u32,
        pub upper_margin: u32,
        pub lower_margin: u32,
        pub hsync_len: u32,
        pub vsync_len: u32,
        pub sync: u32,
        pub vmode: u32,
        pub rotate: u32,
        pub colorspace: u32,
        pub reserved: [u32; 4],
    }

    /// `struct fb_fix_screeninfo`.
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    pub struct FixScreeninfo {
        pub id: [u8; 16],
        pub smem_start: c_ulong,
        pub smem_len: u32,
        pub type_: u32,
        pub type_aux: u32,
        pub visual: u32,
        pub xpanstep: u16,
        pub ypanstep: u16,
        pub ywrapstep: u16,
        pub line_length: u32,
        pub mmio_start: c_ulong,
        pub mmio_len: u32,
        pub accel: u32,
        pub capabilities: u16,
        pub reserved: [u16; 2],
    }

    const _: () = assert!(size_of::<VarScreeninfo>() == 0xa0);
    const _: () = assert!(size_of::<FixScreeninfo>() == 0x44);
}
