//! `libEGL.so.1` for the emulated head unit: the firmware's Wayland clients (Qt Quick, WebKit,
//! the navigation renderer) draw with OpenGL ES through EGL, which on the unit is Vivante's and
//! drives its GPU. The emulator has no Vivante GPU, so this library stands in for it.
//!
//! Rendering is Mesa's, through `virgl` on the host GPU when the machine boots with
//! `nac.gpu=virgl` or `softpipe` in software otherwise, from [`mesa::DIR`] (a dependency of this
//! library, so it is loaded with the process), with its "surfaceless" platform: Mesa knows nothing
//! of Wayland, so the firmware's old Wayland library is no obstacle. Mesa's GLES libraries
//! (`libGLESv2.so.2`, `libGLESv1_CM.so.1`) replace Vivante's next to this library, so GL calls go
//! straight to Mesa. This library implements the EGL calls the firmware makes and the
//! `wl_egl_window` API, and translates windows: a window surface renders into a Mesa pbuffer of
//! the window's size, and each `eglSwapBuffers` reads the frame back into a `wl_shm` buffer that
//! it attaches to the window's `wl_surface`, which the compositor shows like any other.
//!
//! It also exports Vivante's direct textures ([`direct`]), the GL extension the firmware's video
//! clients call, which Mesa lacks.
//!
//! Layout: [`api`] holds the exported EGL entry points, [`state`] the displays and surfaces
//! behind the handles they return, [`mesa`] the loaded renderer, [`present`] the frames' way to
//! the compositor, [`window`] the `wl_egl_window` object, [`fbdev`] and [`fb_blit`] the Vivante
//! fbdev-EGL entry points and cluster-pane blitter, and [`direct`] the direct textures. [`ffi`]
//! declares what is shared with C.
//!
//! Pure parts are tested on the host (`cargo test --target host-tuple`), where the parts that
//! need the head unit's libraries are left out.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod attribs;
mod cmdline;
mod fb_blit;

#[cfg(not(test))]
mod api;
#[cfg(not(test))]
mod direct;
#[cfg(not(test))]
mod fbdev;
#[cfg(not(test))]
mod ffi;
#[cfg(not(test))]
mod mesa;
#[cfg(not(test))]
mod present;
#[cfg(not(test))]
mod state;
#[cfg(not(test))]
mod sync;
#[cfg(not(test))]
mod window;

// The C heap as the global allocator, and an aborting panic.
#[cfg(not(test))]
use guest_runtime as _;
