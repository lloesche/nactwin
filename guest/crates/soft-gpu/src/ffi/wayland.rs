//! The parts of `libwayland-client.so.0` (the firmware's own build, Wayland 1.4) used here,
//! with the request opcodes of the core protocol objects involved.
//!
//! New objects are made with `wl_proxy_create`, given a queue and only then requested with
//! `wl_proxy_marshal`, so no event for them can be dispatched on another thread's queue first
//! (the library predates `wl_proxy_create_wrapper`).

use core::ffi::{c_char, c_int, c_void};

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
    /// `struct wl_display`, the client's connection.
    WlDisplay,
    /// `struct wl_event_queue`.
    WlEventQueue,
    /// `struct wl_proxy`: any protocol object.
    WlProxy,
    /// `struct wl_interface`: a protocol interface's description.
    WlInterface,
);

pub const WL_DISPLAY_SYNC: u32 = 0;
pub const WL_DISPLAY_GET_REGISTRY: u32 = 1;
pub const WL_REGISTRY_BIND: u32 = 0;
pub const WL_SHM_CREATE_POOL: u32 = 0;
pub const WL_SHM_POOL_CREATE_BUFFER: u32 = 0;
pub const WL_SHM_POOL_DESTROY: u32 = 1;
pub const WL_BUFFER_DESTROY: u32 = 0;
pub const WL_SURFACE_ATTACH: u32 = 1;
pub const WL_SURFACE_DAMAGE: u32 = 2;
pub const WL_SURFACE_COMMIT: u32 = 6;

/// `WL_SHM_FORMAT_ARGB8888`: 32-bit native-endian `0xAARRGGBB`, premultiplied.
pub const WL_SHM_FORMAT_ARGB8888: u32 = 0;

/// `struct wl_registry_listener`.
#[repr(C)]
pub struct RegistryListener {
    pub global: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32, *const c_char, u32),
    pub global_remove: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
}

/// `struct wl_callback_listener`.
#[repr(C)]
pub struct CallbackListener {
    pub done: unsafe extern "C" fn(*mut c_void, *mut WlProxy, u32),
}

/// `struct wl_buffer_listener`.
#[repr(C)]
pub struct BufferListener {
    pub release: unsafe extern "C" fn(*mut c_void, *mut WlProxy),
}

#[link(name = "wayland-client")]
unsafe extern "C" {
    pub static wl_registry_interface: WlInterface;
    pub static wl_callback_interface: WlInterface;
    pub static wl_shm_interface: WlInterface;
    pub static wl_shm_pool_interface: WlInterface;
    pub static wl_buffer_interface: WlInterface;

    pub fn wl_display_create_queue(display: *mut WlDisplay) -> *mut WlEventQueue;
    pub fn wl_event_queue_destroy(queue: *mut WlEventQueue);
    pub fn wl_display_dispatch_queue_pending(
        display: *mut WlDisplay,
        queue: *mut WlEventQueue,
    ) -> c_int;
    pub fn wl_display_flush(display: *mut WlDisplay) -> c_int;
    pub fn wl_display_get_fd(display: *mut WlDisplay) -> c_int;
    pub fn wl_display_prepare_read_queue(
        display: *mut WlDisplay,
        queue: *mut WlEventQueue,
    ) -> c_int;
    pub fn wl_display_read_events(display: *mut WlDisplay) -> c_int;
    pub fn wl_display_cancel_read(display: *mut WlDisplay);

    pub fn wl_proxy_create(factory: *mut WlProxy, interface: *const WlInterface) -> *mut WlProxy;
    pub fn wl_proxy_marshal(proxy: *mut WlProxy, opcode: u32, ...);
    pub fn wl_proxy_add_listener(
        proxy: *mut WlProxy,
        implementation: *const c_void,
        data: *mut c_void,
    ) -> c_int;
    pub fn wl_proxy_set_queue(proxy: *mut WlProxy, queue: *mut WlEventQueue);
    pub fn wl_proxy_destroy(proxy: *mut WlProxy);
}

/// A new object of `interface` made by `factory`, on `queue`, not yet requested from the
/// compositor: the caller sends the request that makes it, passing it as the new id.
///
/// # Safety
/// `factory` and `queue` must be valid and belong to the same connection.
pub unsafe fn new_object(
    factory: *mut WlProxy,
    interface: &WlInterface,
    queue: *mut WlEventQueue,
) -> *mut WlProxy {
    // SAFETY: valid arguments per the caller.
    unsafe {
        let proxy = wl_proxy_create(factory, interface);
        if !proxy.is_null() {
            wl_proxy_set_queue(proxy, queue);
        }
        proxy
    }
}
