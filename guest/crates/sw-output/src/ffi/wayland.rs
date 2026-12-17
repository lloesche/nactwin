//! The parts of `libwayland-server.so.0` (the firmware's own build) that the plugin uses, with
//! owning wrappers for event sources.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr::NonNull;

macro_rules! opaque {
    ($($(#[$meta:meta])* $name:ident),* $(,)?) => {$(
        $(#[$meta])*
        #[repr(C)]
        pub struct $name {
            _private: [u8; 0],
        }
    )*};
}

opaque!(
    /// `struct wl_display`.
    WlDisplay,
    /// `struct wl_event_loop`.
    WlEventLoop,
    /// `struct wl_event_source`.
    WlEventSource,
    /// `struct wl_resource`.
    WlResource,
);

/// `struct wl_list`.
#[repr(C)]
pub struct WlList {
    pub prev: *mut WlList,
    pub next: *mut WlList,
}

/// `struct wl_listener`.
#[repr(C)]
pub struct WlListener {
    pub link: WlList,
    pub notify: Option<unsafe extern "C" fn(*mut WlListener, *mut c_void)>,
}

/// `struct wl_array`.
#[repr(C)]
pub struct WlArray {
    pub size: usize,
    pub alloc: usize,
    pub data: *mut c_void,
}

impl WlArray {
    /// The array's contents as elements of type `T`.
    ///
    /// # Safety
    /// The array must hold valid, properly aligned `T`s and must not change while the returned
    /// slice is alive.
    pub unsafe fn as_slice<T>(&self) -> &[T] {
        if self.size == 0 {
            return &[];
        }
        // SAFETY: per the caller, `data` holds `size` bytes of `T`s.
        unsafe { core::slice::from_raw_parts(self.data.cast(), self.size / size_of::<T>()) }
    }
}

type IdleFn = unsafe extern "C" fn(*mut c_void);
type TimerFn = unsafe extern "C" fn(*mut c_void) -> c_int;

#[link(name = "wayland-server")]
unsafe extern "C" {
    fn wl_display_get_event_loop(display: *mut WlDisplay) -> *mut WlEventLoop;
    fn wl_event_loop_add_idle(
        event_loop: *mut WlEventLoop,
        func: IdleFn,
        data: *mut c_void,
    ) -> *mut WlEventSource;
    fn wl_event_loop_add_timer(
        event_loop: *mut WlEventLoop,
        func: TimerFn,
        data: *mut c_void,
    ) -> *mut WlEventSource;
    fn wl_event_source_timer_update(source: *mut WlEventSource, ms_delay: c_int) -> c_int;
    fn wl_event_source_remove(source: *mut WlEventSource) -> c_int;
    fn wl_resource_post_event(resource: *mut WlResource, opcode: u32, ...);
    pub fn wl_resource_get_user_data(resource: *mut WlResource) -> *mut c_void;
}

/// The compositor's main loop.
#[derive(Clone, Copy)]
pub struct EventLoop(NonNull<WlEventLoop>);

impl EventLoop {
    /// The event loop of `display`.
    ///
    /// # Safety
    /// `display` must be a live `wl_display` that outlives the returned loop.
    pub unsafe fn of(display: *mut WlDisplay) -> Option<Self> {
        // SAFETY: per the caller.
        NonNull::new(unsafe { wl_display_get_event_loop(display) }).map(Self)
    }
}

/// A one-shot callback the event loop runs once it is idle. Dropping it before it ran cancels
/// it.
pub struct Idle(NonNull<WlEventSource>);

impl Idle {
    /// Schedules `func(data)`.
    ///
    /// # Safety
    /// `data` must stay valid for `func` until the callback ran or the `Idle` is dropped, and
    /// the callback must call [`Idle::ran`] on this `Idle` instead of dropping it.
    pub unsafe fn add(event_loop: EventLoop, func: IdleFn, data: *mut c_void) -> Option<Self> {
        // SAFETY: the loop is live (EventLoop invariant); `data` per the caller.
        NonNull::new(unsafe { wl_event_loop_add_idle(event_loop.0.as_ptr(), func, data) }).map(Self)
    }

    /// Forgets the source once its callback runs: the event loop has already destroyed it.
    pub fn ran(self) {
        core::mem::forget(self);
    }
}

impl Drop for Idle {
    fn drop(&mut self) {
        // SAFETY: the source is still registered: it neither ran (see `ran`) nor was removed.
        unsafe { wl_event_source_remove(self.0.as_ptr()) };
    }
}

/// A timer on the event loop, removed when dropped.
pub struct Timer(NonNull<WlEventSource>);

impl Timer {
    /// Creates a disarmed timer that calls `func(data)` when it expires.
    ///
    /// # Safety
    /// `data` must stay valid for `func` as long as the `Timer` exists.
    pub unsafe fn add(event_loop: EventLoop, func: TimerFn, data: *mut c_void) -> Option<Self> {
        // SAFETY: the loop is live (EventLoop invariant); `data` per the caller.
        NonNull::new(unsafe { wl_event_loop_add_timer(event_loop.0.as_ptr(), func, data) })
            .map(Self)
    }

    /// Fires the timer once, `ms` milliseconds from now.
    pub fn arm(&self, ms: u32) {
        let ms = c_int::try_from(ms.max(1)).unwrap_or(c_int::MAX);
        // SAFETY: the source is registered as long as `self` exists.
        unsafe { wl_event_source_timer_update(self.0.as_ptr(), ms) };
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // SAFETY: the source is registered as long as `self` exists.
        unsafe { wl_event_source_remove(self.0.as_ptr()) };
    }
}

/// `wl_output.geometry` (event 0) and `wl_output.mode` (event 1).
pub mod wl_output {
    use super::*;

    /// `wl_output.mode` flags: the mode is the current one.
    pub const MODE_CURRENT: u32 = 1;
    /// `wl_output.mode` flags: the mode is the preferred one.
    pub const MODE_PREFERRED: u32 = 2;

    /// The output's position, physical size in mm and description; no subpixel layout or
    /// transform.
    pub struct Geometry<'a> {
        pub x: i32,
        pub y: i32,
        pub physical_width: i32,
        pub physical_height: i32,
        pub make: &'a CStr,
        pub model: &'a CStr,
    }

    /// Sends `geometry` and the single current mode to a freshly bound `wl_output`.
    ///
    /// # Safety
    /// `resource` must be a live `wl_output` resource.
    pub unsafe fn send_description(
        resource: *mut WlResource,
        geometry: &Geometry,
        (width, height): (i32, i32),
        refresh_mhz: i32,
    ) {
        const SUBPIXEL_UNKNOWN: c_int = 0;
        const TRANSFORM_NORMAL: c_int = 0;
        let make: *const c_char = geometry.make.as_ptr();
        let model: *const c_char = geometry.model.as_ptr();
        // SAFETY: `resource` is a wl_output (caller); the arguments match the event signatures
        // "iiiiissi" and "uiii".
        unsafe {
            wl_resource_post_event(
                resource,
                0,
                geometry.x,
                geometry.y,
                geometry.physical_width,
                geometry.physical_height,
                SUBPIXEL_UNKNOWN,
                make,
                model,
                TRANSFORM_NORMAL,
            );
            wl_resource_post_event(
                resource,
                1,
                MODE_CURRENT | MODE_PREFERRED,
                width,
                height,
                refresh_mhz,
            );
        }
    }
}
