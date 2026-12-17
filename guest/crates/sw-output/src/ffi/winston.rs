//! winston's output-plugin ABI (`docs/winston-output-abi.md`): struct layouts and the functions
//! winston exports to plugins. They resolve at load time against the winston executable, which
//! is linked `-rdynamic`, so they are left undefined in the shared library.
//!
//! Layouts only spell out the fields this plugin touches; the rest is padding. Offsets are
//! checked against the document at compile time.

use core::ffi::{c_char, c_int, c_long, c_void};
use core::mem::offset_of;

use blit::Rect;
use blit::fixed::Fixed;

use super::wayland::{WlArray, WlDisplay, WlList, WlListener, WlResource};

/// Severity for [`wlxs_log`].
#[derive(Clone, Copy)]
#[repr(i32)]
pub enum LogLevel {
    Error = 0,
    Warning = 1,
    Info = 2,
}

/// `wl_shm` format code of ARGB8888; every other format a buffer is created with lacks alpha.
pub const WL_SHM_FORMAT_ARGB8888: u32 = 0;

/// The plugin description winston reads through `wlxs_<name>_plugin_info` (§1.3).
#[repr(C)]
pub struct PluginInfo {
    /// winston only checks the first five characters, `"0.13."`.
    pub version: *const c_char,
    pub description: *const c_char,
    /// NULL-terminated list of lines for `show-help`.
    pub help: *const *const c_char,
}

// SAFETY: a `PluginInfo` only ever points to immutable static strings.
unsafe impl Sync for PluginInfo {}

/// A NULL-terminated array of static C strings, for [`PluginInfo::help`].
#[repr(transparent)]
pub struct CStrList<const N: usize>(pub [*const c_char; N]);

// SAFETY: the list only ever points to immutable static strings.
unsafe impl<const N: usize> Sync for CStrList<N> {}

/// Generic plugin header, the start of the object `_plugin_init` returns (§4.3).
#[repr(C)]
pub struct PluginHeader {
    /// Called by winston at shutdown.
    pub destroy: Option<unsafe extern "C" fn(*mut PluginHeader)>,
    /// Written by winston after init.
    pub name: *mut c_char,
    /// Written by winston after init.
    pub link: WlList,
    /// Written by winston after init.
    pub dl_handle: *mut c_void,
}

/// winston's parsed configuration file, read through `wlxs_config_get_*`.
#[repr(C)]
pub struct Config {
    _private: [u8; 0],
}

/// `struct wlxs_compositor`, of which a plugin only reads the display (§4.1).
#[repr(C)]
pub struct Compositor {
    pub display: *mut WlDisplay,
}

/// `struct wlxs_output`, embedded at the start of the plugin's per-output object (§4.2).
#[repr(C)]
pub struct Output {
    pub link: WlList,
    pub resource_list: WlList,
    pub display: *mut WlDisplay,
    pub global: *mut c_void,
    pub bind: Option<BindFn>,
    /// Global position of the output's top-left corner.
    pub x: i32,
    pub y: i32,
    pub implementation: *const OutputImplementation,
    /// Index for `1 << id` output masks.
    pub id: u32,
    pub compositor: *mut Compositor,
    /// The output rectangle in global coordinates, a `wlxs_region`.
    pub region: WlArray,
}

/// `bind_cb` of `wlxs_output_init`: describes the output to a client binding `wl_output`.
pub type BindFn = unsafe extern "C" fn(*mut WlResource);

impl Output {
    /// The part the plugin sets up before `wlxs_output_init`, which fills in the rest.
    pub const fn new(
        x: i32,
        y: i32,
        implementation: &'static OutputImplementation,
        id: u32,
    ) -> Self {
        const NULL_LIST: WlList =
            WlList { prev: core::ptr::null_mut(), next: core::ptr::null_mut() };
        Self {
            link: NULL_LIST,
            resource_list: NULL_LIST,
            display: core::ptr::null_mut(),
            global: core::ptr::null_mut(),
            bind: None,
            x,
            y,
            implementation,
            id,
            compositor: core::ptr::null_mut(),
            region: WlArray { size: 0, alloc: 0, data: core::ptr::null_mut() },
        }
    }
}

/// `struct wlxs_buffer`, the start of every buffer the plugin creates (§4.4). winston fills it
/// in (`wlxs_buffer_init`) and maintains the reference count.
#[repr(C)]
pub struct Buffer {
    pub destroy_listener: WlListener,
    pub resource: *mut WlResource,
    pub output: *mut Output,
    pub ref_count: i32,
}

impl Buffer {
    pub const fn new() -> Self {
        Self {
            destroy_listener: WlListener {
                link: WlList { prev: core::ptr::null_mut(), next: core::ptr::null_mut() },
                notify: None,
            },
            resource: core::ptr::null_mut(),
            output: core::ptr::null_mut(),
            ref_count: 0,
        }
    }
}

/// `struct wlxs_surface`, as far as `draw_view` reads it (§4.5).
#[repr(C)]
pub struct Surface {
    _private: [u8; 0x20],
    /// Size of the attached buffer.
    pub width: i32,
    pub height: i32,
    pub buffer: *mut Buffer,
}

/// `struct wlxs_view`, as far as `draw_view` reads it (§4.5). Geometry is in 24.8 fixed point.
#[repr(C)]
pub struct View {
    pub surface: *mut Surface,
    _private0: [u8; 0x1c],
    pub has_src_rect: i32,
    pub src_x: Fixed,
    pub src_y: Fixed,
    pub src_width: Fixed,
    pub src_height: Fixed,
    /// Non-zero if a transform (scale) applies; then use [`wlxs_view_transform_to_global`].
    pub transformed: i32,
    /// Corners in global coordinates: top-left, top-right, bottom-left, bottom-right.
    pub vertices: [[Fixed; 2]; 4],
    _private1: [u8; 0x98],
    pub alpha: u32,
    _private2: [u8; 4],
    /// Global coordinates, disjoint `wlxs_rect`s.
    pub opaque_region: WlArray,
    /// Global coordinates, disjoint `wlxs_rect`s; computed by `wlxs_compositor_frame_update`.
    pub visible_region: WlArray,
}

impl View {
    /// # Safety
    /// winston must not change the region while the slice is alive.
    pub unsafe fn opaque_rects(&self) -> &[Rect] {
        // SAFETY: a wlxs_region is a wl_array of wlxs_rects, which `Rect` mirrors.
        unsafe { self.opaque_region.as_slice() }
    }

    /// # Safety
    /// winston must not change the region while the slice is alive.
    pub unsafe fn visible_rects(&self) -> &[Rect] {
        // SAFETY: as above.
        unsafe { self.visible_region.as_slice() }
    }
}

/// The per-surface callback of [`wlxs_output_repaint`] (§3.2).
pub type DrawViewFn = unsafe extern "C" fn(*mut Output, *mut View, c_int, c_int, *mut Surface);

/// `output->implementation`: winston calls the plugin only through this table (§2.1).
#[repr(C)]
pub struct OutputImplementation {
    pub get_width: Option<unsafe extern "C" fn(*mut Output) -> c_int>,
    pub get_height: Option<unsafe extern "C" fn(*mut Output) -> c_int>,
    pub damage: Option<unsafe extern "C" fn(*mut Output, c_int, c_int, c_int, c_int)>,
    pub trigger_update: Option<unsafe extern "C" fn(*mut Output)>,
    pub set_background: Option<unsafe extern "C" fn(*mut Output, *mut Buffer)>,
    pub create_buffer:
        Option<unsafe extern "C" fn(*mut Output, c_int, c_int, u32, c_int) -> *mut Buffer>,
    pub wrap_buffer: Option<unsafe extern "C" fn(*mut Output, *mut WlResource) -> *mut Buffer>,
    pub buffer_update: Option<unsafe extern "C" fn(*mut Buffer)>,
    #[allow(clippy::type_complexity, reason = "the C signature, spelled out")]
    pub buffer_load: Option<
        unsafe extern "C" fn(
            *mut Buffer,
            c_int,
            c_int,
            c_int,
            c_int,
            c_int,
            c_int,
            c_int,
            *const c_void,
        ),
    >,
    pub buffer_free: Option<unsafe extern "C" fn(*mut Buffer)>,
    pub buffer_width: Option<unsafe extern "C" fn(*mut Buffer) -> c_int>,
    pub buffer_height: Option<unsafe extern "C" fn(*mut Buffer) -> c_int>,
    pub buffer_get_pixel: Option<unsafe extern "C" fn(*mut Buffer, c_int, c_int) -> u32>,
    pub buffer_has_alpha: Option<unsafe extern "C" fn(*mut Buffer) -> c_int>,
    #[allow(clippy::type_complexity, reason = "the C signature, spelled out")]
    pub buffer_read_pixels:
        Option<unsafe extern "C" fn(*mut Buffer, c_int, c_int, c_int, c_int, c_int, *mut c_void)>,
    /// Signature unknown; nothing in winston calls it.
    pub set_hw_cursor: Option<unsafe extern "C" fn(*mut Output)>,
    /// Signature unknown; nothing in winston calls it.
    pub move_hw_cursor: Option<unsafe extern "C" fn(*mut Output)>,
    /// Signature unknown; nothing in winston calls it.
    pub destroy_hw_cursor: Option<unsafe extern "C" fn(*mut Output)>,
    pub screenshot: Option<unsafe extern "C" fn(*mut Output, *mut WlResource)>,
    #[allow(clippy::type_complexity, reason = "the C signature, spelled out")]
    pub read_pixels:
        Option<unsafe extern "C" fn(*mut Output, c_int, c_int, c_int, c_int, c_int, *mut c_void)>,
    pub update_pending: Option<unsafe extern "C" fn(*mut Output) -> c_int>,
}

unsafe extern "C" {
    /// printf-style logging; levels see [`LogLevel`]. Messages carry no trailing newline.
    pub fn wlxs_log(level: c_int, format: *const c_char, ...);

    /// Looks up `key`; returns 0 and sets `value` if present, -1 otherwise.
    pub fn wlxs_config_get_string(
        config: *const Config,
        key: *const c_char,
        value: *mut *const c_char,
    ) -> c_int;
    /// Looks up `key` and parses it whole with `strtol(…, 0)`; returns 0 on success, -1 otherwise.
    pub fn wlxs_config_get_int(
        config: *const Config,
        key: *const c_char,
        value: *mut c_long,
    ) -> c_int;

    /// Decodes a PNG into malloc'd straight-alpha ARGB8888 rows (`free` them); NULL on failure.
    pub fn wlxs_load_image(
        path: *const c_char,
        width: *mut c_int,
        height: *mut c_int,
        stride: *mut c_int,
    ) -> *mut c_void;

    /// Registers an output whose `x`, `y`, `implementation` and `id` are set; returns non-zero if its
    /// `wl_output` global could be created. Either way the output is in the compositor's list
    /// afterwards and must be taken out with [`wlxs_output_fini`].
    pub fn wlxs_output_init(
        output: *mut Output,
        compositor: *mut Compositor,
        bind: BindFn,
    ) -> c_int;
    pub fn wlxs_output_fini(output: *mut Output);
    /// Calls `draw` for every visible surface on `output`, bottom-most first.
    pub fn wlxs_output_repaint(output: *mut Output, draw: DrawViewFn);
    /// Sends the frame callbacks of the surfaces that `output` presents.
    pub fn wlxs_output_post_frames(output: *mut Output);
    /// Starts a frame: emits the frame signal and recomputes view transforms and regions.
    pub fn wlxs_compositor_frame_update(compositor: *mut Compositor, output: *mut Output);

    pub fn wlxs_view_get_src_width(view: *const View) -> Fixed;
    pub fn wlxs_view_get_src_height(view: *const View) -> Fixed;
    /// Maps a point in view coordinates to global coordinates, in place.
    pub fn wlxs_view_transform_to_global(view: *mut View, x: *mut Fixed, y: *mut Fixed);
}

const _: () = {
    assert!(size_of::<PluginInfo>() == 0x0c);
    assert!(size_of::<PluginHeader>() == 0x14);
    assert!(offset_of!(PluginHeader, link) == 0x08);
    assert!(offset_of!(PluginHeader, dl_handle) == 0x10);

    assert!(size_of::<Output>() == 0x3c);
    assert!(offset_of!(Output, resource_list) == 0x08);
    assert!(offset_of!(Output, display) == 0x10);
    assert!(offset_of!(Output, bind) == 0x18);
    assert!(offset_of!(Output, x) == 0x1c);
    assert!(offset_of!(Output, y) == 0x20);
    assert!(offset_of!(Output, implementation) == 0x24);
    assert!(offset_of!(Output, id) == 0x28);
    assert!(offset_of!(Output, compositor) == 0x2c);
    assert!(offset_of!(Output, region) == 0x30);

    assert!(size_of::<Buffer>() == 0x18);
    assert!(offset_of!(Buffer, resource) == 0x0c);
    assert!(offset_of!(Buffer, output) == 0x10);
    assert!(offset_of!(Buffer, ref_count) == 0x14);

    assert!(offset_of!(Surface, width) == 0x20);
    assert!(offset_of!(Surface, height) == 0x24);
    assert!(offset_of!(Surface, buffer) == 0x28);

    assert!(offset_of!(View, has_src_rect) == 0x20);
    assert!(offset_of!(View, src_x) == 0x24);
    assert!(offset_of!(View, src_y) == 0x28);
    assert!(offset_of!(View, src_width) == 0x2c);
    assert!(offset_of!(View, src_height) == 0x30);
    assert!(offset_of!(View, transformed) == 0x34);
    assert!(offset_of!(View, vertices) == 0x38);
    assert!(offset_of!(View, alpha) == 0xf0);
    assert!(offset_of!(View, opaque_region) == 0xf8);
    assert!(offset_of!(View, visible_region) == 0x104);

    assert!(size_of::<OutputImplementation>() == 0x54);
    assert!(offset_of!(OutputImplementation, damage) == 0x08);
    assert!(offset_of!(OutputImplementation, create_buffer) == 0x14);
    assert!(offset_of!(OutputImplementation, buffer_load) == 0x20);
    assert!(offset_of!(OutputImplementation, buffer_read_pixels) == 0x38);
    assert!(offset_of!(OutputImplementation, screenshot) == 0x48);
    assert!(offset_of!(OutputImplementation, read_pixels) == 0x4c);
    assert!(offset_of!(OutputImplementation, update_pending) == 0x50);

    assert!(size_of::<Rect>() == 16);
};
