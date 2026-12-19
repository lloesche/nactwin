//! The objects behind the handles clients get.
//!
//! **The display** is Mesa's: a client's `EGLDisplay` is Mesa's surfaceless display, so Mesa
//! extension functions a client fetches with `eglGetProcAddress` work on it unchanged. What
//! this library adds is the client's Wayland connection, for window surfaces: the first
//! `wl_display` a client names is adopted (a process has one in practice; another one is
//! refused, logged). Its connection is opened on the first frame and kept, or its failure is.
//!
//! **Surfaces** are this library's own: a window surface's Mesa pbuffer is replaced when the
//! window is resized, so the handle can't be Mesa's. Every surface, pbuffers included, is a
//! [`Surface`], shared by the handle table and every call using it, so a surface destroyed by
//! one thread stays valid for another still using it.
//!
//! Locks are taken in one order: a surface's state, then the display's Wayland lock (or `FB0` /
//! `FbWindow::last_present_ms` for fbdev surfaces), then the window's. Handle tables are never
//! held while another lock is taken or while dropping objects. Everything Wayland (the connection,
//! every surface's buffers) is used and destroyed under the display's Wayland lock: the
//! connection's event queue is shared by its windows.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::fbdev::{self, FbWindow};
use crate::ffi::egl::*;
use crate::ffi::log;
use crate::ffi::wayland::WlDisplay;
use crate::mesa::{self, Mesa};
use crate::present::{Connection, Frame, Swapchain, Unavailable};
use crate::sync::{HandleTable, Lock, Once};
use crate::window::{self, WlEglWindow};

/// Mesa's display with the client's Wayland connection and ref-counted initialisation.
pub struct Display {
    pub mesa: EGLDisplay,
    init_count: Lock<usize>,
    wayland: Lock<Wayland>,
}

struct Wayland {
    /// The client's `wl_display`; NULL until a client names one.
    native: *mut WlDisplay,
    /// Opened on the first frame: `Some(None)` if that failed, which isn't retried.
    connection: Option<Option<Connection>>,
}

// SAFETY: the raw pointers are handles, used under the display's lock or by thread-safe libraries.
unsafe impl Sync for Display {}
// SAFETY: as above.
unsafe impl Send for Display {}
// SAFETY: as above.
unsafe impl Send for Wayland {}

static DISPLAY: Once<Display> = Once::new();

/// The display, for a client's native display (a `wl_display`, a Vivante fbdev display, or
/// `EGL_DEFAULT_DISPLAY` for none); made on first use.
pub fn display_for(mesa: &Mesa, native: EGLNativeDisplayType) -> Option<&'static Display> {
    let display = DISPLAY.get_or_init(|| {
        // SAFETY: Mesa's own platform with its default display and no attributes.
        let handle = unsafe {
            (mesa.get_platform_display)(
                EGL_PLATFORM_SURFACELESS_MESA,
                null_mut(),
                core::ptr::null(),
            )
        };
        if handle.is_null() {
            log!("Mesa has no surfaceless display");
            return None;
        }
        let wayland = Wayland { native: null_mut(), connection: None };
        Some(Display { mesa: handle, init_count: Lock::new(0), wayland: Lock::new(wayland) })
    })?;
    if fbdev::is_display(native) {
        return Some(display);
    }
    display.adopt(native.cast::<WlDisplay>()).then_some(display)
}

/// The display behind a client's handle.
pub fn display(handle: EGLDisplay) -> Option<&'static Display> {
    DISPLAY.get().filter(|display| display.mesa == handle)
}

impl Display {
    /// Takes `native` as the client's Wayland connection, unless it has one; false for a second,
    /// different one, whose windows this display couldn't show (logged).
    fn adopt(&self, native: *mut WlDisplay) -> bool {
        let mut wayland = self.wayland.lock();
        if wayland.native.is_null() {
            wayland.native = native;
        } else if !native.is_null() && native != wayland.native {
            log!("a second Wayland connection can't have window surfaces");
            return false;
        }
        true
    }

    /// Ref-counted `eglInitialize` on Mesa's shared surfaceless display, so a process using both
    /// Wayland (LVDS1) and fbdev-EGL (LVDS2) can initialise and tear down either side without
    /// terminating the other.
    pub fn initialize(&self, mesa: &Mesa) -> EGLBoolean {
        let mut count = self.init_count.lock();
        if *count == 0 {
            let (mut mesa_major, mut mesa_minor) = (0, 0);
            // SAFETY: Mesa's display; valid outputs.
            let ok = unsafe { (mesa.initialize)(self.mesa, &mut mesa_major, &mut mesa_minor) };
            if ok != EGL_TRUE {
                return ok;
            }
        }
        *count = count.saturating_add(1);
        EGL_TRUE
    }

    /// Ref-counted `eglTerminate` on Mesa's shared surfaceless display.
    pub fn terminate(&self, mesa: &Mesa) -> EGLBoolean {
        let mut count = self.init_count.lock();
        if *count == 0 {
            return EGL_TRUE;
        }
        *count -= 1;
        if *count == 0 {
            // SAFETY: Mesa's display, no remaining active users.
            unsafe { (mesa.terminate)(self.mesa) }
        } else {
            EGL_TRUE
        }
    }
}

/// A surface: a Mesa pbuffer, possibly standing for a Wayland or fbdev window.
pub struct Surface {
    pub display: &'static Display,
    config: EGLConfig,
    /// The Mesa pbuffer currently standing for this surface: read without the state lock, to
    /// map Mesa's current surface back to a handle.
    mesa: AtomicPtr<core::ffi::c_void>,
    state: Lock<SurfaceState>,
}

struct SurfaceState {
    /// The pbuffer's size.
    size: (i32, i32),
    target: Option<SurfaceTarget>,
}

enum SurfaceTarget {
    Wayland(WaylandTarget),
    Fbdev(FbdevTarget),
}

struct WaylandTarget {
    window: Arc<WlEglWindow>,
    swapchain: Swapchain,
}

struct FbdevTarget {
    window: Arc<FbWindow>,
    scratch: Vec<u8>,
}

// SAFETY: Wayland targets are used under the surface's lock and the display's Wayland lock;
// fbdev targets are pure Rust state + `/dev/fb0` under `FB0`'s mutex.
unsafe impl Send for SurfaceState {}
// SAFETY: the config is an opaque Mesa handle, valid on any thread; everything that changes is
// behind the state lock or atomic.
unsafe impl Send for Surface {}
// SAFETY: as above.
unsafe impl Sync for Surface {}

/// The handle table: a handle is its surface's address.
static SURFACES: HandleTable<Surface> = HandleTable::new();

/// The surface behind a client's handle.
pub fn surface(handle: EGLSurface) -> Option<Arc<Surface>> {
    SURFACES.get(handle)
}

/// The client's handle for one of Mesa's surfaces (Mesa reports the current surface).
pub fn handle_for_mesa_surface(mesa: EGLSurface) -> EGLSurface {
    if mesa.is_null() {
        return EGL_NO_SURFACE;
    }
    SURFACES.find_handle(|surface| surface.mesa() == mesa)
}

impl Surface {
    /// A pbuffer surface of `size`, standing for Wayland `window` if given.
    ///
    /// # Safety
    /// `window` must be NULL or a live window from `wl_egl_window_create`.
    pub unsafe fn create(
        mesa: &Mesa,
        display: &'static Display,
        config: EGLConfig,
        size: (i32, i32),
        window: *mut WlEglWindow,
    ) -> Result<EGLSurface, EGLint> {
        let target = (!window.is_null()).then(|| {
            SurfaceTarget::Wayland(WaylandTarget {
                // SAFETY: a live window per the caller.
                window: unsafe { window::share(window) },
                swapchain: Swapchain::default(),
            })
        });
        Self::register(mesa, display, config, size, target)
    }

    /// A pbuffer surface standing for a Vivante fbdev window (`fbCreateWindow`).
    pub fn create_fbdev(
        mesa: &Mesa,
        display: &'static Display,
        config: EGLConfig,
        window: Arc<FbWindow>,
    ) -> Result<EGLSurface, EGLint> {
        let size = window.size();
        let target = Some(SurfaceTarget::Fbdev(FbdevTarget { window, scratch: Vec::new() }));
        Self::register(mesa, display, config, size, target)
    }

    fn register(
        mesa: &Mesa,
        display: &'static Display,
        config: EGLConfig,
        size: (i32, i32),
        target: Option<SurfaceTarget>,
    ) -> Result<EGLSurface, EGLint> {
        let pbuffer = create_pbuffer(mesa, display, config, size)?;
        let surface = Arc::new(Surface {
            display,
            config,
            mesa: AtomicPtr::new(pbuffer),
            state: Lock::new(SurfaceState { size, target }),
        });
        Ok(SURFACES.insert(surface))
    }

    /// Takes the surface out of the handle table; it goes once no call uses it any more (never
    /// while the table is locked: the table is never held while another lock is taken).
    pub fn destroy(handle: EGLSurface) -> bool {
        SURFACES.remove(handle).is_some()
    }

    /// The Mesa pbuffer currently standing for this surface.
    pub fn mesa(&self) -> EGLSurface {
        self.mesa.load(Ordering::Acquire)
    }

    /// The size of the pbuffer.
    pub fn size(&self) -> (i32, i32) {
        self.state.lock().size
    }

    /// Makes the pbuffer match its window's size if that changed, keeping the surface current
    /// if it was. Does nothing for plain pbuffers and dead windows.
    pub fn follow_window(&self, mesa: &Mesa) -> Result<(), EGLint> {
        let mut state = self.state.lock();
        let Some(SurfaceTarget::Wayland(target)) = &state.target else { return Ok(()) };
        let size = {
            let window = target.window.state();
            if !window.is_alive() {
                return Ok(());
            }
            window.size
        };
        if size == state.size {
            return Ok(());
        }
        let display = self.display.mesa;
        let new = create_pbuffer(mesa, self.display, self.config, size)?;
        let old = self.mesa();
        // SAFETY: Mesa calls on this display, its current context and the surfaces above.
        unsafe {
            let draw = (mesa.get_current_surface)(EGL_DRAW);
            let read = (mesa.get_current_surface)(EGL_READ);
            if draw == old || read == old {
                let swap = |surface| if surface == old { new } else { surface };
                let context = (mesa.get_current_context)();
                (mesa.make_current)(display, swap(draw), swap(read), context);
            }
            (mesa.destroy_surface)(display, old);
        }
        self.mesa.store(new, Ordering::Release);
        state.size = size;
        Ok(())
    }

    /// Shows the frame drawn into a window surface, which must be current on this thread, and
    /// follows the window's new size, if any. Plain pbuffers have nothing to show; a frame the
    /// compositor has no room for yet is dropped.
    pub fn swap(&self, mesa: &Mesa) -> Result<(), EGLint> {
        self.present(mesa)?;
        self.follow_window(mesa)
    }

    fn check_current_draw(&self, mesa: &Mesa, pbuffer: EGLSurface) -> Result<(), EGLint> {
        // SAFETY: plain Mesa query.
        if unsafe { (mesa.get_current_surface)(EGL_DRAW) } != pbuffer {
            Err(EGL_BAD_SURFACE)
        } else {
            Ok(())
        }
    }

    fn present(&self, mesa: &Mesa) -> Result<(), EGLint> {
        let mut state = self.state.lock();
        let size = state.size;
        let pbuffer = self.mesa();
        match state.target.as_mut() {
            None => Ok(()),
            Some(SurfaceTarget::Wayland(target)) => {
                self.check_current_draw(mesa, pbuffer)?;
                self.present_wayland(mesa, pbuffer, size, target)
            }
            Some(SurfaceTarget::Fbdev(target)) => {
                self.check_current_draw(mesa, pbuffer)?;
                let paced = self.present_fbdev(mesa, pbuffer, size, target)?;
                drop(state);
                if let Some(window) = paced {
                    window.pace();
                }
                Ok(())
            }
        }
    }

    fn present_wayland(
        &self,
        mesa: &Mesa,
        pbuffer: EGLSurface,
        size: (i32, i32),
        WaylandTarget { window, swapchain }: &mut WaylandTarget,
    ) -> Result<(), EGLint> {
        let mut wayland = self.display.wayland.lock();
        let connection = wayland.connection()?;
        if !window.state().is_alive() {
            return Ok(());
        }
        // SAFETY: the connection is the client's, live.
        let mut buffer = match unsafe { swapchain.acquire(connection, size) } {
            Ok(buffer) => buffer,
            Err(Unavailable::Busy) => return Ok(()),
            Err(Unavailable::Failed) => return Err(EGL_BAD_ALLOC),
        };
        let pixels = buffer.pixels();
        // SAFETY: the surface is current (checked above), of `size`; `pixels` holds that many
        // RGBA pixels.
        unsafe { read_frame(mesa, self.display, pbuffer, size, pixels) };
        blit::gl_rgba_to_argb(pixels, size.0 as usize, size.1 as usize);
        // Only now the window: the client's GUI thread may resize or destroy it meanwhile.
        let mut window = window.state();
        if window.is_alive() {
            let frame = Frame { surface: window.surface, dx: window.offset.0, dy: window.offset.1 };
            // SAFETY: the window's live surface, on the client's connection.
            unsafe { buffer.attach(connection, &frame) };
            window.offset = (0, 0);
            window.attached = size;
        }
        Ok(())
    }

    fn present_fbdev(
        &self,
        mesa: &Mesa,
        pbuffer: EGLSurface,
        size: (i32, i32),
        FbdevTarget { window, scratch }: &mut FbdevTarget,
    ) -> Result<Option<Arc<FbWindow>>, EGLint> {
        if !window.is_alive() || size.0 <= 0 || size.1 <= 0 {
            return Ok(None);
        }
        let Some(byte_len) =
            (size.0 as usize).checked_mul(size.1 as usize).and_then(|n| n.checked_mul(4))
        else {
            return Err(EGL_BAD_ALLOC);
        };
        if scratch.len() != byte_len {
            scratch.resize(byte_len, 0);
        }
        // SAFETY: the surface is current (checked above), of `size`; `scratch` holds that many
        // RGBA pixels.
        unsafe { read_frame(mesa, self.display, pbuffer, size, scratch) };
        blit::gl_rgba_to_argb(scratch, size.0 as usize, size.1 as usize);
        window.present(scratch);
        Ok(Some(Arc::clone(window)))
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // Wayland buffers go under the Wayland lock: another window's frame may be dispatching
        // their release on the shared queue. Fbdev surfaces clear the cluster pane back to black.
        if let Some(target) = self.state.lock().target.take() {
            match target {
                SurfaceTarget::Wayland(wayland) => {
                    let _lock = self.display.wayland.lock();
                    drop(wayland);
                }
                SurfaceTarget::Fbdev(fbdev) => fbdev.window.clear_if_alive(),
            }
        }
        if let Some(mesa) = mesa::get() {
            // SAFETY: the surface's own pbuffer on its display (Mesa defers the destruction
            // while it is current).
            unsafe { (mesa.destroy_surface)(self.display.mesa, self.mesa()) };
        }
    }
}

impl Wayland {
    /// The client's connection, opened on first use.
    fn connection(&mut self) -> Result<&Connection, EGLint> {
        if self.connection.is_none() {
            if self.native.is_null() {
                return Err(EGL_BAD_NATIVE_WINDOW);
            }
            // SAFETY: the client's live connection, which its windows belong to.
            self.connection = Some(unsafe { Connection::open(self.native) });
        }
        self.connection.as_ref().and_then(Option::as_ref).ok_or(EGL_BAD_NATIVE_WINDOW)
    }
}

/// Reads `pbuffer`, the current draw surface, even if the client reads from another surface:
/// it is made the read surface for the read, then the client's is restored.
///
/// # Safety
/// `pbuffer` must be current as the draw surface, of at least `width × height`, and `pixels`
/// at least that many RGBA pixels.
unsafe fn read_frame(
    mesa: &Mesa,
    display: &Display,
    pbuffer: EGLSurface,
    (width, height): (i32, i32),
    pixels: &mut [u8],
) {
    // SAFETY: Mesa calls on the current context, per the caller.
    unsafe {
        let read = (mesa.get_current_surface)(EGL_READ);
        let context = (mesa.get_current_context)();
        if read != pbuffer {
            (mesa.make_current)(display.mesa, pbuffer, pbuffer, context);
        }
        mesa.read_frame(width, height, pixels.as_mut_ptr());
        if read != pbuffer {
            (mesa.make_current)(display.mesa, pbuffer, read, context);
        }
    }
}

fn create_pbuffer(
    mesa: &Mesa,
    display: &Display,
    config: EGLConfig,
    (width, height): (i32, i32),
) -> Result<EGLSurface, EGLint> {
    let attribs = [EGL_WIDTH, width, EGL_HEIGHT, height, crate::attribs::EGL_NONE];
    // SAFETY: a config of this display and a terminated attribute list.
    let pbuffer = unsafe { (mesa.create_pbuffer_surface)(display.mesa, config, attribs.as_ptr()) };
    if pbuffer.is_null() {
        // SAFETY: plain Mesa query.
        Err(unsafe { (mesa.get_error)() })
    } else {
        Ok(pbuffer)
    }
}
