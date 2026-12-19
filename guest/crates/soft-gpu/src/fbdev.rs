//! Vivante fbdev-EGL native display and window handles for the secondary cluster feed (LVDS2).
//!
//! `GenKit`'s cluster map renderer (`libWindowManagerLib.so`) does not use Wayland; it acquires a
//! Vivante framebuffer display for `/dev/fb2` via `fbGetDisplayByIndex(2)`, creates a window with
//! `fbCreateWindow`, and swaps OpenGL ES frames through EGL. The emulator has no `/dev/fb2`
//! hardware plane; instead, `/dev/fb0` is 1600×480, with Wayland on the left half `(0, 0, 800, 480)`
//! and the cluster feed on the right half `(800, 0, 800, 480)`. This module provides those Vivante
//! entry points and blits fbdev-EGL swaps straight into the cluster half of `/dev/fb0`.

use alloc::sync::Arc;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};

use blit::{Pixels, Rect};
use fbdev::Framebuffer;

use crate::fb_blit::{
    CLUSTER_FB_INDEX, CLUSTER_PANE, blit_to_cluster_pane, clear_cluster_pane, resolve_window_rect,
};
use crate::ffi::libc;
use crate::ffi::log;
use crate::sync::{HandleTable, Lock};

/// A Vivante fbdev native display handle returned by `fbGetDisplayByIndex`.
pub struct FbDisplay {
    size: (i32, i32),
}

/// Minimum interval between consecutive fbdev-EGL swaps (~30 Hz), standing in for the Vivante
/// fbdev vsync wait that `GenKit`'s cluster render loop relies on to pace itself.
const FRAME_INTERVAL_MS: i64 = 33;

/// A Vivante fbdev native window handle returned by `fbCreateWindow`.
pub struct FbWindow {
    rect: Rect,
    alive: AtomicBool,
    last_present_ms: Lock<Option<i64>>,
    logged_visible: AtomicBool,
}

impl FbWindow {
    pub fn size(&self) -> (i32, i32) {
        (self.rect.width(), self.rect.height())
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Blits an ARGB8888/XRGB8888 frame of `self.size()` into the cluster half of `/dev/fb0`.
    pub fn present(&self, pixels: &[u8]) {
        if !self.is_alive() {
            return;
        }
        let (width, height) = (self.rect.width() as usize, self.rect.height() as usize);
        let Some(stride) = width.checked_mul(4) else { return };
        let Some(src) = Pixels::new(pixels, width, height, stride) else { return };
        let mut presented = false;
        with_fb0(|fb0| {
            // Re-check under `FB0` so a concurrent `fbDestroyWindow` clear cannot be overwritten.
            if self.is_alive() {
                let mut dst = fb0.pixels_mut();
                blit_to_cluster_pane(&mut dst, self.rect, &src);
                presented = true;
            }
        });
        if presented
            && !self.logged_visible.load(Ordering::Relaxed)
            && pixels.as_chunks::<4>().0.iter().any(|px| (px[0] | px[1] | px[2]) != 0)
            && !self.logged_visible.swap(true, Ordering::AcqRel)
        {
            log!("fbdev-EGL: first visible cluster frame presented");
        }
    }

    /// Paces consecutive swaps to [`FRAME_INTERVAL_MS`], called outside surface locks so
    /// `GenKit`'s render thread does not spin unboundedly without hardware fbdev vsync.
    pub fn pace(&self) {
        if !self.is_alive() {
            return;
        }
        let now = libc::monotonic_ms();
        let wait = {
            let mut last = self.last_present_ms.lock();
            let wait = last
                .map(|prev| FRAME_INTERVAL_MS.saturating_sub(now.saturating_sub(prev)))
                .unwrap_or(0)
                .max(0);
            *last = Some(now.saturating_add(wait));
            u32::try_from(wait).unwrap_or(u32::MAX)
        };
        libc::sleep_ms(wait);
    }

    /// Clears this window's cluster area only while the window is still alive and `/dev/fb0` is
    /// already open, so tearing down an old EGL surface after its window was already destroyed
    /// cannot wipe a live successor window.
    pub fn clear_if_alive(&self) {
        with_open_fb0(|fb0| {
            if self.is_alive() {
                let mut dst = fb0.pixels_mut();
                clear_cluster_pane(&mut dst, self.rect);
            }
        });
    }
}

static FB_DISPLAYS: HandleTable<FbDisplay> = HandleTable::new();
static FB_WINDOWS: HandleTable<FbWindow> = HandleTable::new();

/// `true` if `native` is a live handle created by `fbGetDisplayByIndex`.
pub fn is_display(native: *mut c_void) -> bool {
    FB_DISPLAYS.contains(native)
}

/// Returns the live [`FbWindow`] behind `native`, if `native` came from `fbCreateWindow`.
pub fn window(native: *mut c_void) -> Option<Arc<FbWindow>> {
    FB_WINDOWS.get(native)
}

/// Opens a Vivante fbdev display for framebuffer `index`. Only index 2 (the cluster LVDS2 output)
/// is emulated; other indices are rejected and logged.
#[unsafe(no_mangle)]
pub extern "C" fn fbGetDisplayByIndex(index: c_int) -> *mut c_void {
    if index != CLUSTER_FB_INDEX {
        log!(
            "fbGetDisplayByIndex({index}) unsupported (only index {CLUSTER_FB_INDEX} is emulated)"
        );
        return core::ptr::null_mut();
    }
    FB_DISPLAYS.insert(Arc::new(FbDisplay { size: (CLUSTER_PANE.width(), CLUSTER_PANE.height()) }))
}

/// Reports the cluster display geometry (`800 × 480`).
///
/// # Safety
/// `width` and `height` must be NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fbGetDisplayGeometry(
    display: *mut c_void,
    width: *mut c_int,
    height: *mut c_int,
) {
    let Some(display) = FB_DISPLAYS.get(display) else { return };
    // SAFETY: outputs are NULL or writable per the caller.
    unsafe {
        if let Some(width) = width.as_mut() {
            *width = display.size.0;
        }
        if let Some(height) = height.as_mut() {
            *height = display.size.1;
        }
    }
}

/// Releases a display handle created by `fbGetDisplayByIndex`, clearing the cluster pane once no
/// fbdev displays or windows remain live (if `/dev/fb0` was ever opened).
#[unsafe(no_mangle)]
pub extern "C" fn fbDestroyDisplay(display: *mut c_void) {
    if FB_DISPLAYS.remove(display).is_some() && FB_WINDOWS.is_empty() && FB_DISPLAYS.is_empty() {
        let full = Rect::new(0, 0, CLUSTER_PANE.width(), CLUSTER_PANE.height());
        with_open_fb0(|fb0| {
            let mut dst = fb0.pixels_mut();
            clear_cluster_pane(&mut dst, full);
        });
    }
}

/// Creates a native fbdev window on `display`. Zero `width` or `height` uses the display extent.
#[unsafe(no_mangle)]
pub extern "C" fn fbCreateWindow(
    display: *mut c_void,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
) -> *mut c_void {
    if !FB_DISPLAYS.contains(display) {
        return core::ptr::null_mut();
    }
    let Some(rect) = resolve_window_rect(x, y, width, height) else {
        return core::ptr::null_mut();
    };
    FB_WINDOWS.insert(Arc::new(FbWindow {
        rect,
        alive: AtomicBool::new(true),
        last_present_ms: Lock::new(None),
        logged_visible: AtomicBool::new(false),
    }))
}

/// Reports a native fbdev window's position and size.
///
/// # Safety
/// `x`, `y`, `width` and `height` must be NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fbGetWindowGeometry(
    window: *mut c_void,
    x: *mut c_int,
    y: *mut c_int,
    width: *mut c_int,
    height: *mut c_int,
) {
    let Some(window) = FB_WINDOWS.get(window) else { return };
    // SAFETY: outputs are NULL or writable per the caller.
    unsafe {
        if let Some(x) = x.as_mut() {
            *x = window.rect.x1;
        }
        if let Some(y) = y.as_mut() {
            *y = window.rect.y1;
        }
        if let Some(width) = width.as_mut() {
            *width = window.rect.width();
        }
        if let Some(height) = height.as_mut() {
            *height = window.rect.height();
        }
    }
}

/// Releases a window handle created by `fbCreateWindow` and clears its cluster area to black.
#[unsafe(no_mangle)]
pub extern "C" fn fbDestroyWindow(window: *mut c_void) {
    if let Some(removed) = FB_WINDOWS.remove(window)
        && removed.alive.swap(false, Ordering::AcqRel)
    {
        with_open_fb0(|fb0| {
            let mut dst = fb0.pixels_mut();
            clear_cluster_pane(&mut dst, removed.rect);
        });
    }
}

enum Fb0State {
    Unopened,
    Open(Framebuffer),
    Failed,
}

static FB0: Lock<Fb0State> = Lock::new(Fb0State::Unopened);

fn open_cluster_fb0() -> Option<Framebuffer> {
    let fb0 = match Framebuffer::open(c"/dev/fb0") {
        Ok(fb0) => fb0,
        Err(err) => {
            log!("fbdev-EGL: cannot open /dev/fb0: {err}");
            return None;
        }
    };
    if !fb0.bounds().contains(&CLUSTER_PANE) {
        let bounds = fb0.bounds();
        log!(
            "fbdev-EGL: /dev/fb0 ({}x{}) too small for cluster pane",
            bounds.width(),
            bounds.height()
        );
        return None;
    }
    log!(
        "fbdev-EGL: presenting cluster output onto /dev/fb0 ({}x{} at {},{})",
        CLUSTER_PANE.width(),
        CLUSTER_PANE.height(),
        CLUSTER_PANE.x1,
        CLUSTER_PANE.y1
    );
    Some(fb0)
}

fn with_fb0(call: impl FnOnce(&mut Framebuffer)) {
    let mut state = FB0.lock();
    if matches!(*state, Fb0State::Unopened) {
        *state = match open_cluster_fb0() {
            Some(fb0) => Fb0State::Open(fb0),
            None => Fb0State::Failed,
        };
    }
    if let Fb0State::Open(fb0) = &mut *state {
        call(fb0);
    }
}

fn with_open_fb0(call: impl FnOnce(&mut Framebuffer)) {
    let mut state = FB0.lock();
    if let Fb0State::Open(fb0) = &mut *state {
        call(fb0);
    }
}
