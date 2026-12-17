//! Linux framebuffer devices.

use core::ffi::{CStr, c_int};
use core::ptr::NonNull;

use blit::{Pixels, PixelsMut, Rect, span};

use crate::ffi::libc::{self, Errno, fb};
use crate::ffi::log;
use crate::ffi::text::Lossy;

/// Refresh rate assumed when the fbdev reports no timings (virtual framebuffers), in mHz.
const DEFAULT_REFRESH_MHZ: i32 = 60_000;

/// An open, memory-mapped framebuffer with XRGB8888 pixels.
pub struct Framebuffer {
    fd: c_int,
    mem: NonNull<u8>,
    len: usize,
    var: fb::VarScreeninfo,
    stride: usize,
}

impl Framebuffer {
    /// Opens and maps `path`, and unblanks the display. Failures are logged.
    pub fn open(path: &CStr) -> Option<Self> {
        let name = Lossy(path);
        // SAFETY: a NUL-terminated path.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            log!(Error, "unable to open {name}: {}", Errno::last());
            return None;
        }
        let mut var = fb::VarScreeninfo::default();
        let mut fix = fb::FixScreeninfo::default();
        // SAFETY: both ioctls fill in the struct passed by pointer.
        let queried = unsafe {
            libc::ioctl(fd, fb::FBIOGET_VSCREENINFO, &mut var) == 0
                && libc::ioctl(fd, fb::FBIOGET_FSCREENINFO, &mut fix) == 0
        };
        if !queried {
            log!(Error, "{name}: cannot query the screen info: {}", Errno::last());
            // SAFETY: `fd` is ours.
            unsafe { libc::close(fd) };
            return None;
        }
        // SAFETY: a plain ioctl without memory arguments.
        if unsafe { libc::ioctl(fd, fb::FBIOBLANK, fb::FB_BLANK_UNBLANK) } != 0 {
            log!(Warning, "{name}: cannot unblank: {}", Errno::last());
        }
        let len = fix.smem_len as usize;
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: maps the device's memory; checked against MAP_FAILED below.
        let mem = unsafe { libc::mmap(core::ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0) };
        let Some(mem) =
            NonNull::new(mem.cast::<u8>()).filter(|m| m.as_ptr().cast() != libc::MAP_FAILED)
        else {
            log!(Error, "{name}: cannot map the framebuffer: {}", Errno::last());
            // SAFETY: `fd` is ours.
            unsafe { libc::close(fd) };
            return None;
        };
        let framebuffer = Self { fd, mem, len, var, stride: fix.line_length as usize };
        if !framebuffer.is_xrgb8888() {
            let bits = var.bits_per_pixel;
            log!(Error, "{name}: unsupported pixel format ({bits} bpp), need XRGB8888");
            return None;
        }
        if span(var.xres_virtual as usize, var.yres_virtual as usize, framebuffer.stride)
            .is_none_or(|n| n > len)
        {
            log!(Error, "{name}: inconsistent screen info");
            return None;
        }
        Some(framebuffer)
    }

    fn is_xrgb8888(&self) -> bool {
        let var = &self.var;
        let channel = |offset| fb::Bitfield { offset, length: 8, msb_right: 0 };
        var.bits_per_pixel == 32
            && (var.red, var.green, var.blue) == (channel(16), channel(8), channel(0))
    }

    /// The visible area at the origin.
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
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        // SAFETY: the mapping and the descriptor are ours.
        unsafe {
            libc::munmap(self.mem.as_ptr().cast(), self.len);
            libc::close(self.fd);
        }
    }
}
