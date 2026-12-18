//! Software pixel operations for the emulated head unit's graphics: a winston output plugin
//! and the software GPU.
//!
//! Everything here is pure computation on memory the caller hands in, so it runs (and is
//! tested) on any host. The semantics follow `docs/winston-output-abi.md`:
//!
//! * [`Rect`] and [`Region`]: integer rectangles and sets of disjoint rectangles, laid out like
//!   winston's `wlxs_rect` / `wlxs_region` rects (§4.6);
//! * [`fixed`]: the 24.8 fixed-point roundings the original plugin applies to view geometry
//!   (§3.3);
//! * [`Image`]: 32-bit ARGB/XRGB pixels in native-endian `u32` (`0xAARRGGBB`), with or without
//!   alpha, premultiplied or straight (§2.2 `create_buffer`);
//! * [`blit`], [`stretch_blit`], [`tile`]: compositing with the blend semantics of the Vivante
//!   blitter (§2.3), selected by [`Op`];
//! * [`Image::load`] and [`Image::store`]: transfers from and to foreign memory (client buffers,
//!   the framebuffer), which may be unaligned;
//! * [`gl_rgba_to_argb`]: OpenGL's read-back layout turned into `wl_shm`'s;
//! * [`uyvy_to_rgba`]: video frames (packed 4:2:2 YUV) turned into texture pixels.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod compose;
pub mod fixed;
mod image;
mod readback;
mod rect;
mod region;
mod yuv;

pub use compose::{Op, blit, stretch_blit, tile};
pub use image::{Image, PixelFormat, Pixels, PixelsMut, span};
pub use readback::gl_rgba_to_argb;
pub use rect::Rect;
pub use region::Region;
pub use yuv::{uyvy_len, uyvy_to_rgba};
