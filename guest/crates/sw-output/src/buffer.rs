//! Compositor-side images (`wlxs_buffer`): copies of client `wl_shm` buffers, cursor images.
//!
//! winston allocates them through the output's `create_buffer`, fills them per damaged rect at
//! commit with `buffer_load`, reference-counts them and finally hands them to `buffer_free`.

use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};

use blit::{Image, PixelFormat, Pixels, PixelsMut, Rect, span};

use crate::ffi::wayland::WlResource;
use crate::ffi::winston::{self, WL_SHM_FORMAT_ARGB8888};

/// A buffer as winston sees it: its header, then our pixels.
#[repr(C)]
pub struct Buffer {
    /// winston's part, filled in by `wlxs_buffer_init` and changed behind our back.
    header: UnsafeCell<winston::Buffer>,
    image: Image,
}

impl Buffer {
    /// The buffer behind a pointer winston hands back, `None` for NULL.
    ///
    /// # Safety
    /// `buffer` must be NULL or come from [`create_buffer`] and not be freed yet, and nothing
    /// may change the image while the reference lives.
    pub unsafe fn from_raw<'a>(buffer: *mut winston::Buffer) -> Option<&'a Buffer> {
        // SAFETY: per the caller; `header` is the first field of the repr(C) `Buffer`.
        unsafe { buffer.cast::<Buffer>().as_ref() }
    }

    pub fn image(&self) -> &Image {
        &self.image
    }
}

/// Converts a C size or coordinate that must not be negative.
fn unsigned(v: c_int) -> Option<usize> {
    usize::try_from(v).ok()
}

/// `create_buffer`: an empty `width × height` image. `format` is a `wl_shm` format code; only
/// ARGB8888 has alpha. `premultiplied` is set for client buffers.
pub unsafe extern "C" fn create_buffer(
    _output: *mut winston::Output,
    width: c_int,
    height: c_int,
    format: u32,
    premultiplied: c_int,
) -> *mut winston::Buffer {
    let (Some(width), Some(height)) = (unsigned(width), unsigned(height)) else {
        return core::ptr::null_mut();
    };
    let format = PixelFormat {
        has_alpha: format == WL_SHM_FORMAT_ARGB8888,
        premultiplied: premultiplied != 0,
    };
    let buffer = Box::new(Buffer {
        header: UnsafeCell::new(winston::Buffer::new()),
        image: Image::new(width, height, format),
    });
    Box::into_raw(buffer).cast()
}

/// `wrap_buffer`: non-shm buffers are Vivante GPU surfaces (`wl_viv`), which software can't
/// read. winston answers the client with `no_memory`.
pub unsafe extern "C" fn wrap_buffer(
    _output: *mut winston::Output,
    _resource: *mut WlResource,
) -> *mut winston::Buffer {
    core::ptr::null_mut()
}

/// `buffer_update`: a wrapped buffer was attached again. There are none (see [`wrap_buffer`]).
pub unsafe extern "C" fn buffer_update(_buffer: *mut winston::Buffer) {}

/// `buffer_load`: copies `width × height` pixels from `(src_x, src_y)` of client memory `src`
/// (rows `stride` bytes apart) to `(x, y)`.
pub unsafe extern "C" fn buffer_load(
    buffer: *mut winston::Buffer,
    x: c_int,
    y: c_int,
    src_x: c_int,
    src_y: c_int,
    width: c_int,
    height: c_int,
    stride: c_int,
    src: *const c_void,
) {
    let (Some(src_x), Some(src_y), Some(w), Some(h), Some(stride)) =
        (unsigned(src_x), unsigned(src_y), unsigned(width), unsigned(height), unsigned(stride))
    else {
        return;
    };
    let Some(len) = span(w, h, stride) else { return };
    // SAFETY: winston passes a buffer of ours, not otherwise borrowed during this call.
    let buffer = unsafe { &mut *buffer.cast::<Buffer>() };
    // SAFETY: winston clips the copy to the client buffer, so the block starting at
    // (src_x, src_y) lies within the shm memory.
    let bytes = unsafe {
        core::slice::from_raw_parts(src.cast::<u8>().add(src_y * stride + src_x * 4), len)
    };
    let pixels = Pixels::new(bytes, w, h, stride).expect("span checked");
    buffer.image.load((x, y), &pixels, Rect::new(0, 0, width, height));
}

/// `buffer_free`: winston is done with the buffer.
pub unsafe extern "C" fn buffer_free(buffer: *mut winston::Buffer) {
    // SAFETY: a buffer of ours that winston never touches again.
    drop(unsafe { Box::from_raw(buffer.cast::<Buffer>()) });
}

pub unsafe extern "C" fn buffer_width(buffer: *mut winston::Buffer) -> c_int {
    // SAFETY: winston passes a live buffer of ours.
    unsafe { Buffer::from_raw(buffer) }.map_or(0, |b| b.image.width() as c_int)
}

pub unsafe extern "C" fn buffer_height(buffer: *mut winston::Buffer) -> c_int {
    // SAFETY: winston passes a live buffer of ours.
    unsafe { Buffer::from_raw(buffer) }.map_or(0, |b| b.image.height() as c_int)
}

/// `buffer_get_pixel`: the ARGB value at `(x, y)`, for input picking by alpha.
pub unsafe extern "C" fn buffer_get_pixel(buffer: *mut winston::Buffer, x: c_int, y: c_int) -> u32 {
    // SAFETY: winston passes a live buffer of ours.
    let image = unsafe { Buffer::from_raw(buffer) }.map(Buffer::image);
    image
        .zip(unsigned(x).zip(unsigned(y)))
        .and_then(|(image, (x, y))| image.pixel(x, y))
        .unwrap_or(0)
}

pub unsafe extern "C" fn buffer_has_alpha(buffer: *mut winston::Buffer) -> c_int {
    // SAFETY: winston passes a live buffer of ours.
    unsafe { Buffer::from_raw(buffer) }.is_some_and(|b| b.image.format().has_alpha).into()
}

/// `buffer_read_pixels`: copies `width × height` pixels from `(x, y)` to `dst`, rows `stride`
/// bytes apart.
pub unsafe extern "C" fn buffer_read_pixels(
    buffer: *mut winston::Buffer,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    stride: c_int,
    dst: *mut c_void,
) {
    // SAFETY: winston passes a live buffer of ours.
    let Some(buffer) = (unsafe { Buffer::from_raw(buffer) }) else { return };
    // SAFETY: the caller provides `height` rows of `width` pixels at `dst`.
    let Some(mut dst) = (unsafe { pixels_mut(dst, width, height, stride) }) else { return };
    buffer.image.store(Rect::new(x, y, width, height), &mut dst, (0, 0));
}

/// Views caller memory as `height` rows of `width` pixels, `stride` bytes apart; `None` for
/// nonsensical sizes.
///
/// # Safety
/// `dst` must point to writable memory of that layout, not otherwise in use during `'a`.
pub unsafe fn pixels_mut<'a>(
    dst: *mut c_void,
    width: c_int,
    height: c_int,
    stride: c_int,
) -> Option<PixelsMut<'a>> {
    let (width, height, stride) = (unsigned(width)?, unsigned(height)?, unsigned(stride)?);
    let len = span(width, height, stride)?;
    // SAFETY: per the caller.
    let bytes = unsafe { core::slice::from_raw_parts_mut(dst.cast::<u8>(), len) };
    PixelsMut::new(bytes, width, height, stride)
}
