//! Memory-mapped Linux XRGB8888 framebuffer access (`<linux/fb.h>`) shared by the guest's
//! software compositor output (`sw-output`) and Vivante fbdev-EGL cluster path (`soft-gpu`).

#![no_std]

use core::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use core::fmt;
use core::ptr::NonNull;

use blit::{Pixels, PixelsMut, Rect, Region, span};

/// Refresh rate assumed when the fbdev reports no timings (virtual framebuffers), in mHz.
const DEFAULT_REFRESH_MHZ: i32 = 60_000;

const O_RDWR: c_int = 0o2;
const O_CLOEXEC: c_int = 0o2000000;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_SHARED: c_int = 1;
const MAP_FAILED: *mut c_void = !0 as *mut c_void;

const FBIOGET_VSCREENINFO: c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: c_ulong = 0x4602;
const FBIOBLANK: c_ulong = 0x4611;
const FB_BLANK_UNBLANK: c_ulong = 0;

#[link(name = "c")]
unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i32,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn __errno_location() -> *mut c_int;
}

fn last_errno() -> c_int {
    // SAFETY: glibc returns the calling thread's errno pointer.
    unsafe { *__errno_location() }
}

/// `struct fb_bitfield`: where a color channel sits in a pixel.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

/// `struct fb_var_screeninfo`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct VarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    nonstd: u32,
    activate: u32,
    /// Physical height in mm, 0 if unknown.
    height: u32,
    /// Physical width in mm, 0 if unknown.
    width: u32,
    accel_flags: u32,
    /// Pixel clock in ps, 0 if unknown.
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

/// `struct fb_fix_screeninfo`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct FixScreeninfo {
    id: [u8; 16],
    smem_start: c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

const _: () = assert!(size_of::<VarScreeninfo>() == 0xa0);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<FixScreeninfo>() == 0x44);

/// Why opening and mapping a Linux framebuffer failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    Open(c_int),
    Query(c_int),
    UnsupportedFormat(u32),
    InconsistentLayout { width: usize, height: usize, stride: usize, len: usize },
    Mmap(c_int),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Open(err) => write!(f, "open failed (errno {err})"),
            Self::Query(err) => write!(f, "screen info ioctl failed (errno {err})"),
            Self::UnsupportedFormat(bpp) => {
                write!(f, "unsupported pixel format ({bpp} bpp), need XRGB8888")
            }
            Self::InconsistentLayout { width, height, stride, len } => {
                write!(f, "inconsistent screen info ({width}x{height}, stride {stride}, len {len})")
            }
            Self::Mmap(err) => write!(f, "mmap failed (errno {err})"),
        }
    }
}

/// Owned POSIX file descriptor closed automatically on drop.
struct OwnedFd(c_int);

impl Drop for OwnedFd {
    fn drop(&mut self) {
        // SAFETY: descriptor belongs exclusively to `self`.
        unsafe { close(self.0) };
    }
}

/// An open, memory-mapped Linux framebuffer with validated XRGB8888 layout.
pub struct Framebuffer {
    fd: OwnedFd,
    mem: NonNull<u8>,
    len: usize,
    var: VarScreeninfo,
    stride: usize,
}

// SAFETY: `Framebuffer` exclusively owns its mapping and descriptor; callers synchronise access.
unsafe impl Send for Framebuffer {}

impl Framebuffer {
    /// Opens, validates and memory-maps the framebuffer device at `path`.
    pub fn open(path: &CStr) -> Result<Self, OpenError> {
        // SAFETY: NUL-terminated device path.
        let raw_fd = unsafe { open(path.as_ptr(), O_RDWR | O_CLOEXEC) };
        if raw_fd < 0 {
            return Err(OpenError::Open(last_errno()));
        }
        let fd = OwnedFd(raw_fd);
        let mut var = VarScreeninfo::default();
        let mut fix = FixScreeninfo::default();
        // SAFETY: both ioctls populate the structs passed by pointer.
        let queried = unsafe {
            ioctl(fd.0, FBIOGET_VSCREENINFO, &mut var) == 0
                && ioctl(fd.0, FBIOGET_FSCREENINFO, &mut fix) == 0
        };
        if !queried {
            return Err(OpenError::Query(last_errno()));
        }
        let channel = |offset| Bitfield { offset, length: 8, msb_right: 0 };
        let xrgb8888 = var.bits_per_pixel == 32
            && (var.red, var.green, var.blue) == (channel(16), channel(8), channel(0));
        if !xrgb8888 {
            return Err(OpenError::UnsupportedFormat(var.bits_per_pixel));
        }
        let (width, height) = (var.xres_virtual as usize, var.yres_virtual as usize);
        let stride = fix.line_length as usize;
        let len = fix.smem_len as usize;
        let valid_dims = i32::try_from(width).is_ok()
            && i32::try_from(height).is_ok()
            && i32::try_from(var.xres).is_ok()
            && i32::try_from(var.yres).is_ok();
        if !valid_dims || span(width, height, stride).is_none_or(|n| n > len) {
            return Err(OpenError::InconsistentLayout { width, height, stride, len });
        }
        // SAFETY: maps the device's memory read/write; checked against MAP_FAILED below.
        let mem = unsafe {
            mmap(core::ptr::null_mut(), len, PROT_READ | PROT_WRITE, MAP_SHARED, fd.0, 0)
        };
        let Some(mem) = NonNull::new(mem.cast::<u8>()).filter(|m| m.as_ptr().cast() != MAP_FAILED)
        else {
            return Err(OpenError::Mmap(last_errno()));
        };
        Ok(Self { fd, mem, len, var, stride })
    }

    /// Asks the fbdev driver to unblank the display (`FBIOBLANK`).
    pub fn unblank(&self) -> Result<(), c_int> {
        // SAFETY: plain ioctl without memory arguments.
        if unsafe { ioctl(self.fd.0, FBIOBLANK, FB_BLANK_UNBLANK) } == 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// The visible area at the origin (`xres × yres`).
    pub fn visible(&self) -> Rect {
        Rect::new(0, 0, self.var.xres as i32, self.var.yres as i32)
    }

    /// The whole mapped area (`xres_virtual × yres_virtual`).
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.var.xres_virtual as i32, self.var.yres_virtual as i32)
    }

    /// The refresh rate computed from the display timings, in mHz.
    pub fn refresh_mhz(&self) -> i32 {
        let v = &self.var;
        let htotal = u64::from(v.xres + v.left_margin + v.right_margin + v.hsync_len);
        let vtotal = u64::from(v.yres + v.upper_margin + v.lower_margin + v.vsync_len);
        let picoseconds_per_frame = u64::from(v.pixclock) * htotal * vtotal;
        if picoseconds_per_frame == 0 {
            return DEFAULT_REFRESH_MHZ;
        }
        i32::try_from(1_000_000_000_000_000 / picoseconds_per_frame).unwrap_or(DEFAULT_REFRESH_MHZ)
    }

    /// The physical size in mm of the part `area` of the screen, if the fbdev knows it.
    pub fn physical_size(&self, area: &Rect) -> Option<(i32, i32)> {
        let v = &self.var;
        let scale = |mm: u32, part: i32, whole: u32| {
            (i64::from(mm) * i64::from(part) / i64::from(whole)) as i32
        };
        (v.width > 0 && v.height > 0 && v.xres > 0 && v.yres > 0)
            .then(|| (scale(v.width, area.width(), v.xres), scale(v.height, area.height(), v.yres)))
    }

    pub fn pixels(&self) -> Pixels<'_> {
        // SAFETY: the mapping is `len` bytes, alive as long as `self`.
        let bytes = unsafe { core::slice::from_raw_parts(self.mem.as_ptr(), self.len) };
        let (width, height) = (self.var.xres_virtual as usize, self.var.yres_virtual as usize);
        Pixels::new(bytes, width, height, self.stride).expect("layout checked in open")
    }

    pub fn pixels_mut(&mut self) -> PixelsMut<'_> {
        // SAFETY: the mapping is `len` bytes, alive as long as `self`, and only reached through
        // `self`.
        let bytes = unsafe { core::slice::from_raw_parts_mut(self.mem.as_ptr(), self.len) };
        let (width, height) = (self.var.xres_virtual as usize, self.var.yres_virtual as usize);
        PixelsMut::new(bytes, width, height, self.stride).expect("layout checked in open")
    }

    /// Zeroes every pixel in `region` inside the framebuffer.
    pub fn clear_region(&mut self, region: &Region) {
        let mut pixels = self.pixels_mut();
        for rect in region.rects() {
            pixels.clear(*rect);
        }
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        // SAFETY: mapping belongs to `self`; `fd` closes automatically afterwards.
        unsafe { munmap(self.mem.as_ptr().cast(), self.len) };
    }
}
