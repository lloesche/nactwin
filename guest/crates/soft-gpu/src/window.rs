//! `struct wl_egl_window`: a `wl_surface` with the size the client wants it drawn at, made and
//! resized by the client's GUI thread while its render thread draws into it.
//!
//! The client and the EGL surfaces made for the window share it: `wl_egl_window_destroy` gives
//! up the client's share and marks the window dead, so a surface that outlives its window (a
//! client tearing down in the "wrong" order, which EGL implementations tolerate) stops
//! presenting instead of touching a destroyed `wl_surface`.

use alloc::sync::Arc;
use core::ffi::c_int;

use crate::ffi::wayland::WlProxy;
use crate::sync::{Guard, Lock};

/// The window. Clients only ever hold pointers to it, so its layout is this library's own.
pub struct WlEglWindow {
    state: Lock<WindowState>,
}

pub struct WindowState {
    /// The client's surface; NULL once the window is destroyed.
    pub surface: *mut WlProxy,
    /// The size the next frame is drawn at.
    pub size: (i32, i32),
    /// Where the next frame goes relative to the current one (`wl_surface.attach`'s x and y),
    /// for a client that grows its window to the left or top.
    pub offset: (i32, i32),
    /// The size of the frame last attached to the surface.
    pub attached: (i32, i32),
}

// SAFETY: the surface proxy is only used under the window's lock.
unsafe impl Send for WindowState {}

impl WlEglWindow {
    /// The window's state, locked: a client can't resize or destroy the window meanwhile.
    pub fn state(&self) -> Guard<'_, WindowState> {
        self.state.lock()
    }
}

impl WindowState {
    pub fn is_alive(&self) -> bool {
        !self.surface.is_null()
    }
}

/// The surface's share of a client's window.
///
/// # Safety
/// `window` must come from `wl_egl_window_create` and not have been destroyed yet.
pub unsafe fn share(window: *mut WlEglWindow) -> Arc<WlEglWindow> {
    // SAFETY: made by Arc::into_raw in wl_egl_window_create, still held by the client.
    unsafe {
        Arc::increment_strong_count(window);
        Arc::from_raw(window)
    }
}

/// Makes a window for `surface` of `width × height`; NULL if the size is empty.
#[unsafe(no_mangle)]
pub extern "C" fn wl_egl_window_create(
    surface: *mut WlProxy,
    width: c_int,
    height: c_int,
) -> *mut WlEglWindow {
    if surface.is_null() || width <= 0 || height <= 0 {
        return core::ptr::null_mut();
    }
    let state = WindowState { surface, size: (width, height), offset: (0, 0), attached: (0, 0) };
    Arc::into_raw(Arc::new(WlEglWindow { state: Lock::new(state) })).cast_mut()
}

/// # Safety
/// `window` must come from `wl_egl_window_create` and be destroyed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wl_egl_window_destroy(window: *mut WlEglWindow) {
    if window.is_null() {
        return;
    }
    // SAFETY: the client's share, made by Arc::into_raw, given up once per the caller.
    let window = unsafe { Arc::from_raw(window) };
    window.state().surface = core::ptr::null_mut();
}

/// # Safety
/// `window` must come from `wl_egl_window_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wl_egl_window_resize(
    window: *mut WlEglWindow,
    width: c_int,
    height: c_int,
    dx: c_int,
    dy: c_int,
) {
    // SAFETY: a live window per the caller.
    let Some(window) = (unsafe { window.as_ref() }) else { return };
    if width <= 0 || height <= 0 {
        return;
    }
    let mut state = window.state();
    state.size = (width, height);
    state.offset = (dx, dy);
}

/// # Safety
/// `window` must come from `wl_egl_window_create`; `width` and `height` may be NULL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wl_egl_window_get_attached_size(
    window: *mut WlEglWindow,
    width: *mut c_int,
    height: *mut c_int,
) {
    // SAFETY: a live window and writable outputs, or NULLs, per the caller.
    unsafe {
        let Some(window) = window.as_ref() else { return };
        let (attached_width, attached_height) = window.state().attached;
        if let Some(width) = width.as_mut() {
            *width = attached_width;
        }
        if let Some(height) = height.as_mut() {
            *height = attached_height;
        }
    }
}
