//! The EGL entry points the firmware's clients call (all of them, as their imports show), each
//! translating to [`state`](crate::state) and Mesa.
//!
//! Errors this library detects itself are kept per thread for `eglGetError`; after a call that
//! went to Mesa, `eglGetError` asks Mesa.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use crate::attribs::{self, EGL_NONE, EGL_SURFACE_TYPE};
use crate::direct::{self, glTexDirectInvalidateVIV, glTexDirectVIV, glTexDirectVIVMap};
use crate::fbdev;
use crate::ffi::egl::*;
use crate::ffi::libc;
use crate::ffi::log;
use crate::mesa::{self, Mesa};
use crate::state::{self, Display, Surface};
use crate::sync::{Once, ThreadValue};
use crate::window::WlEglWindow;

/// This thread's last error from this library; zero to ask Mesa.
static ERROR: ThreadValue = ThreadValue::new();

/// Whether `SOFT_GPU_TRACE` is set in the environment: then the calls that set up and show
/// windows log their arguments and results (to the system log: the journal and DLT).
fn tracing() -> bool {
    static TRACING: Once<bool> = Once::new();
    // SAFETY: a NUL-terminated name; only the result's nullness is used.
    let set = || Some(!unsafe { libc::getenv(c"SOFT_GPU_TRACE".as_ptr()) }.is_null());
    TRACING.get_or_init(set).copied().unwrap_or(false)
}

/// Returns `result`, logged with `call` and this library's own error when tracing.
fn traced<T: core::fmt::Debug>(call: core::fmt::Arguments<'_>, result: T) -> T {
    if tracing() {
        match ERROR.get() {
            0 => log!("{call} = {result:?}"),
            own => log!("{call} = {result:?} (error {own:#x})"),
        }
    }
    result
}

/// Records `error` for this thread and returns EGL's failure value.
fn fail<T: Failure>(error: EGLint) -> T {
    if let Some(mesa) = mesa::get() {
        // SAFETY: plain Mesa call; clears Mesa's own stale error, which this one replaces.
        unsafe { (mesa.get_error)() };
    }
    ERROR.set(error);
    T::FAILURE
}

/// Values a failed call returns.
trait Failure {
    const FAILURE: Self;
}
impl Failure for EGLBoolean {
    const FAILURE: Self = EGL_FALSE;
}
impl Failure for *mut c_void {
    const FAILURE: Self = ptr::null_mut();
}
impl Failure for *const c_char {
    const FAILURE: Self = ptr::null();
}

/// Mesa, about to be called: errors come from it again.
fn forward() -> Result<&'static Mesa, EGLint> {
    ERROR.set(0);
    mesa::get().ok_or(EGL_NOT_INITIALIZED)
}

fn with_display<T: Failure>(
    handle: EGLDisplay,
    call: impl FnOnce(&'static Mesa, &'static Display) -> T,
) -> T {
    match (forward(), state::display(handle)) {
        (Ok(mesa), Some(display)) => call(mesa, display),
        (Err(error), _) => fail(error),
        (_, None) => fail(EGL_BAD_DISPLAY),
    }
}

fn with_surface<T: Failure>(
    display: EGLDisplay,
    handle: EGLSurface,
    call: impl FnOnce(&'static Mesa, &Surface) -> T,
) -> T {
    with_display(display, |mesa, _| match state::surface(handle) {
        Some(surface) => call(mesa, &surface),
        None => fail(EGL_BAD_SURFACE),
    })
}

/// The attributes before `EGL_NONE` of a client's list (NULL for none).
///
/// # Safety
/// `list` must be NULL or a list of name, value pairs ended by `EGL_NONE`.
unsafe fn attrib_list<'a>(list: *const EGLint) -> &'a [EGLint] {
    if list.is_null() {
        return &[];
    }
    let mut len = 0;
    // SAFETY: the list is terminated per the caller.
    while unsafe { *list.add(len) } != EGL_NONE {
        len += 2;
    }
    // SAFETY: `len` readable values, see above.
    unsafe { core::slice::from_raw_parts(list, len) }
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetError() -> EGLint {
    match ERROR.get() {
        0 => mesa::get().map_or(EGL_NOT_INITIALIZED, |mesa| {
            // SAFETY: plain Mesa call.
            unsafe { (mesa.get_error)() }
        }),
        own => {
            ERROR.set(0);
            own
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetDisplay(native: EGLNativeDisplayType) -> EGLDisplay {
    let Ok(mesa) = forward() else { return EGL_NO_DISPLAY };
    let display = state::display_for(mesa, native).map_or(EGL_NO_DISPLAY, |d| d.mesa);
    traced(format_args!("eglGetDisplay({native:?})"), display)
}

/// # Safety
/// `major` and `minor` must be NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglInitialize(
    display: EGLDisplay,
    major: *mut EGLint,
    minor: *mut EGLint,
) -> EGLBoolean {
    let ok = with_display(display, |mesa, display| {
        let ok = display.initialize(mesa);
        if ok != EGL_TRUE {
            return ok;
        }
        // Clients are told the EGL version Vivante's library has (see eglQueryString); Mesa's
        // is newer.
        // SAFETY: outputs are NULL or writable per the caller.
        unsafe {
            if let Some(major) = major.as_mut() {
                *major = 1;
            }
            if let Some(minor) = minor.as_mut() {
                *minor = 4;
            }
        }
        ok
    });
    traced(format_args!("eglInitialize({display:?})"), ok)
}

#[unsafe(no_mangle)]
pub extern "C" fn eglTerminate(display: EGLDisplay) -> EGLBoolean {
    with_display(display, |mesa, display| display.terminate(mesa))
}

#[unsafe(no_mangle)]
pub extern "C" fn eglQueryString(display: EGLDisplay, name: EGLint) -> *const c_char {
    // Mesa's client extensions (EGL_EXT_platform_base and the like) are not offered: their
    // entry points would make displays and surfaces this library doesn't know.
    if display.is_null() {
        return fail(EGL_BAD_DISPLAY);
    }
    with_display(display, |mesa, display| match name {
        EGL_VERSION => c"1.4 soft-gpu (Mesa)".as_ptr(),
        // SAFETY: Mesa's display.
        _ => unsafe { (mesa.query_string)(display.mesa, name) },
    })
}

/// Ask for all matches before applying the caller's limit. In particular a client asking for
/// just one config must get the first supported match even when Mesa ranks other configs higher.
///
/// # Safety
/// `configs` is null or writable for `size` handles. A non-null `count` is writable.
/// `query` follows Mesa's config query contract for this display.
unsafe fn configs_for_unit(
    mesa: &Mesa,
    display: &Display,
    configs: *mut EGLConfig,
    size: EGLint,
    count: *mut EGLint,
    query: impl Fn(*mut EGLConfig, EGLint, *mut EGLint) -> EGLBoolean,
) -> EGLBoolean {
    if count.is_null() || (!configs.is_null() && size < 0) {
        return fail(EGL_BAD_PARAMETER);
    }
    let mut total = 0;
    if query(ptr::null_mut(), 0, &mut total) != EGL_TRUE {
        return EGL_FALSE;
    }
    let mut matches = alloc::vec::Vec::new();
    if matches.try_reserve_exact(total as usize).is_err() {
        return fail(EGL_BAD_ALLOC);
    }
    matches.resize(total as usize, ptr::null_mut());
    if total > 0 && query(matches.as_mut_ptr(), total, &mut total) != EGL_TRUE {
        return EGL_FALSE;
    }
    matches.truncate(total as usize);
    let capacity = (!configs.is_null()).then_some(size as usize);
    let Some(found) = attribs::vivante_configs(&mut matches, capacity, |config, channel| {
        let mut bits = 0;
        // SAFETY: this display's configs from Mesa, and a writable attribute value.
        let ok = unsafe { (mesa.get_config_attrib)(display.mesa, config, channel, &mut bits) };
        (ok == EGL_TRUE).then_some(bits)
    }) else {
        return EGL_FALSE;
    };
    if !configs.is_null() && !found.is_empty() {
        // SAFETY: at most size handles from our private list into the caller's array.
        unsafe { ptr::copy_nonoverlapping(found.as_ptr(), configs, found.len()) };
    }
    // SAFETY: checked non-null, writable per the caller.
    unsafe { *count = found.len() as EGLint };
    EGL_TRUE
}

/// # Safety
/// `configs` must be NULL or have room for `size` configs; `count` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetConfigs(
    display: EGLDisplay,
    configs: *mut EGLConfig,
    size: EGLint,
    count: *mut EGLint,
) -> EGLBoolean {
    // SAFETY: Mesa's display; the caller's buffers.
    with_display(display, |mesa, display| unsafe {
        configs_for_unit(mesa, display, configs, size, count, |list, capacity, found| {
            (mesa.get_configs)(display.mesa, list, capacity, found)
        })
    })
}

/// # Safety
/// `attribs` must be NULL or a terminated list; `configs` NULL or room for `size`; `count`
/// writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglChooseConfig(
    display: EGLDisplay,
    attribs: *const EGLint,
    configs: *mut EGLConfig,
    size: EGLint,
    count: *mut EGLint,
) -> EGLBoolean {
    // SAFETY: per the caller.
    let request = attribs::config_request(unsafe { attrib_list(attribs) });
    // SAFETY: Mesa's display, a terminated list, the caller's buffers.
    let ok = with_display(display, |mesa, display| unsafe {
        configs_for_unit(mesa, display, configs, size, count, |list, capacity, found| {
            (mesa.choose_config)(display.mesa, request.as_ptr(), list, capacity, found)
        })
    });
    // SAFETY: configs_for_unit checked and wrote count on success.
    let found = (ok == EGL_TRUE).then(|| unsafe { *count });
    traced(format_args!("eglChooseConfig({request:?}) found {found:?}"), ok)
}

/// # Safety
/// `value` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetConfigAttrib(
    display: EGLDisplay,
    config: EGLConfig,
    attribute: EGLint,
    value: *mut EGLint,
) -> EGLBoolean {
    with_display(display, |mesa, display| {
        // SAFETY: Mesa's display and config; the caller's output.
        let ok = unsafe { (mesa.get_config_attrib)(display.mesa, config, attribute, value) };
        if ok == EGL_TRUE && attribute == EGL_SURFACE_TYPE {
            // SAFETY: written by Mesa just now.
            unsafe { *value = attribs::reported_surface_type(*value) };
        }
        ok
    })
}

/// # Safety
/// `window` must be a live `wl_egl_window` or Vivante fbdev window from this library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreateWindowSurface(
    display: EGLDisplay,
    config: EGLConfig,
    window: EGLNativeWindowType,
    _attribs: *const EGLint,
) -> EGLSurface {
    let surface = with_display(display, |mesa, display| {
        if let Some(fb_window) = fbdev::window(window) {
            return Surface::create_fbdev(mesa, display, config, fb_window).unwrap_or_else(fail);
        }
        let window = window.cast::<WlEglWindow>();
        // SAFETY: a live window per the caller.
        let Some(native) = (unsafe { window.as_ref() }) else {
            return fail(EGL_BAD_NATIVE_WINDOW);
        };
        let size = native.state().size;
        // SAFETY: a live window per the caller.
        unsafe { Surface::create(mesa, display, config, size, window) }.unwrap_or_else(fail)
    });
    traced(format_args!("eglCreateWindowSurface({window:?})"), surface)
}

/// # Safety
/// `attribs` must be NULL or a terminated list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreatePbufferSurface(
    display: EGLDisplay,
    config: EGLConfig,
    attribs: *const EGLint,
) -> EGLSurface {
    // SAFETY: per the caller.
    let attribs = unsafe { attrib_list(attribs) };
    let lookup =
        |name| attribs.as_chunks::<2>().0.iter().find(|[n, _]| *n == name).map(|[_, value]| *value);
    let size = (lookup(EGL_WIDTH).unwrap_or(0), lookup(EGL_HEIGHT).unwrap_or(0));
    let surface = with_display(display, |mesa, display| {
        // SAFETY: no window.
        unsafe { Surface::create(mesa, display, config, size, ptr::null_mut()) }
            .unwrap_or_else(fail)
    });
    traced(format_args!("eglCreatePbufferSurface({size:?})"), surface)
}

/// The surface goes once no other thread's call uses it any more.
#[unsafe(no_mangle)]
pub extern "C" fn eglDestroySurface(display: EGLDisplay, surface: EGLSurface) -> EGLBoolean {
    let ok = with_display(display, |_, _| {
        if Surface::destroy(surface) { EGL_TRUE } else { fail(EGL_BAD_SURFACE) }
    });
    traced(format_args!("eglDestroySurface({surface:?})"), ok)
}

/// # Safety
/// `value` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglQuerySurface(
    display: EGLDisplay,
    surface: EGLSurface,
    attribute: EGLint,
    value: *mut EGLint,
) -> EGLBoolean {
    with_surface(display, surface, |mesa, surface| {
        let (width, height) = surface.size();
        // SAFETY: writable per the caller; otherwise Mesa's display and pbuffer.
        unsafe {
            match attribute {
                EGL_WIDTH => *value = width,
                EGL_HEIGHT => *value = height,
                _ => {
                    return (mesa.query_surface)(
                        surface.display.mesa,
                        surface.mesa(),
                        attribute,
                        value,
                    );
                }
            }
        }
        EGL_TRUE
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn eglBindAPI(api: EGLenum) -> EGLBoolean {
    // SAFETY: plain Mesa call.
    forward().map_or_else(fail, |mesa| unsafe { (mesa.bind_api)(api) })
}

#[unsafe(no_mangle)]
pub extern "C" fn eglReleaseThread() -> EGLBoolean {
    // SAFETY: plain Mesa call.
    forward().map_or_else(fail, |mesa| unsafe { (mesa.release_thread)() })
}

/// # Safety
/// `attribs` must be NULL or a terminated list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglCreateContext(
    display: EGLDisplay,
    config: EGLConfig,
    share: EGLContext,
    attribs: *const EGLint,
) -> EGLContext {
    // SAFETY: Mesa's display, config and context; the caller's list.
    let context = with_display(display, |mesa, display| unsafe {
        (mesa.create_context)(display.mesa, config, share, attribs)
    });
    traced(format_args!("eglCreateContext(share {share:?})"), context)
}

#[unsafe(no_mangle)]
pub extern "C" fn eglDestroyContext(display: EGLDisplay, context: EGLContext) -> EGLBoolean {
    with_display(display, |mesa, display| {
        // SAFETY: Mesa's display and context.
        let ok = unsafe { (mesa.destroy_context)(display.mesa, context) };
        if ok == EGL_TRUE {
            direct::forget_context(context);
        }
        ok
    })
}

/// # Safety
/// `value` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglQueryContext(
    display: EGLDisplay,
    context: EGLContext,
    attribute: EGLint,
    value: *mut EGLint,
) -> EGLBoolean {
    // SAFETY: Mesa's display and context; the caller's output.
    with_display(display, |mesa, display| unsafe {
        (mesa.query_context)(display.mesa, context, attribute, value)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn eglMakeCurrent(
    display: EGLDisplay,
    draw: EGLSurface,
    read: EGLSurface,
    context: EGLContext,
) -> EGLBoolean {
    let ok = with_display(display, |mesa, display| {
        let mesa_surface = |handle: EGLSurface| -> Result<EGLSurface, EGLint> {
            if handle.is_null() {
                return Ok(EGL_NO_SURFACE);
            }
            let surface = state::surface(handle).ok_or(EGL_BAD_SURFACE)?;
            surface.follow_window(mesa)?;
            Ok(surface.mesa())
        };
        let result = match (mesa_surface(draw), mesa_surface(read)) {
            // SAFETY: Mesa's display, surfaces and context.
            (Ok(draw), Ok(read)) => unsafe {
                (mesa.make_current)(display.mesa, draw, read, context)
            },
            (Err(error), _) | (_, Err(error)) => fail(error),
        };
        if result == EGL_TRUE && !context.is_null() {
            log_renderer_once(mesa);
        }
        result
    });
    traced(format_args!("eglMakeCurrent({draw:?}, {read:?}, {context:?})"), ok)
}

/// Logs the active Mesa GL renderer and version once per process so silent fallbacks to
/// software rendering (such as `softpipe` or Windows WARP) are always visible in the journal.
fn log_renderer_once(mesa: &Mesa) {
    static LOGGED: Once<()> = Once::new();
    LOGGED.get_or_init(|| {
        // SAFETY: called right after a successful `eglMakeCurrent` with a non-null context.
        unsafe { mesa.log_renderer() };
        Some(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetCurrentContext() -> EGLContext {
    // SAFETY: plain Mesa call.
    forward().map_or(EGL_NO_CONTEXT, |mesa| unsafe { (mesa.get_current_context)() })
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetCurrentSurface(which: EGLint) -> EGLSurface {
    let Ok(mesa) = forward() else { return EGL_NO_SURFACE };
    // SAFETY: plain Mesa call.
    state::handle_for_mesa_surface(unsafe { (mesa.get_current_surface)(which) })
}

#[unsafe(no_mangle)]
pub extern "C" fn eglGetCurrentDisplay() -> EGLDisplay {
    // SAFETY: plain Mesa call.
    forward().map_or(EGL_NO_DISPLAY, |mesa| unsafe { (mesa.get_current_display)() })
}

#[unsafe(no_mangle)]
pub extern "C" fn eglSwapBuffers(display: EGLDisplay, surface: EGLSurface) -> EGLBoolean {
    let start = tracing().then(libc::monotonic_ms);
    let ok = with_surface(display, surface, |mesa, surface| match surface.swap(mesa) {
        Ok(()) => EGL_TRUE,
        Err(error) => fail(error),
    });
    match start {
        Some(t0) => {
            let elapsed = libc::monotonic_ms().saturating_sub(t0);
            traced(format_args!("eglSwapBuffers({surface:?}, {elapsed} ms)"), ok)
        }
        None => ok,
    }
}

/// Frames are shown as soon as they are drawn: there is no display refresh to wait for.
#[unsafe(no_mangle)]
pub extern "C" fn eglSwapInterval(display: EGLDisplay, _interval: EGLint) -> EGLBoolean {
    with_display(display, |_, _| EGL_TRUE)
}

/// # Safety
/// `name` must be NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eglGetProcAddress(name: *const c_char) -> Proc {
    // SAFETY: NUL-terminated per the caller.
    let wanted = unsafe { CStr::from_ptr(name) }.to_bytes();
    if let Some(own) = exported_function(wanted) {
        // SAFETY: a function's address; callers cast it back to its real signature.
        return Some(unsafe { core::mem::transmute::<*const (), unsafe extern "C" fn()>(own) });
    }
    // Mesa's other EGL entry points would make displays and surfaces this library doesn't
    // know (platform displays, platform windows) or take its surface handles: only those that
    // work at the display and context level are passed on. GL functions are Mesa's, but for
    // the direct textures this library adds.
    if wanted.starts_with(b"egl") && !MESA_EGL_EXTENSIONS.contains(&wanted) {
        return None;
    }
    // SAFETY: plain Mesa call with the caller's name.
    mesa::get().and_then(|mesa| unsafe { (mesa.get_proc_address)(name) })
}

/// Mesa's EGL extension functions a client may have: images and syncs, which work on the
/// display and the current context only.
const MESA_EGL_EXTENSIONS: &[&[u8]] = &[
    b"eglCreateImageKHR",
    b"eglDestroyImageKHR",
    b"eglCreateSyncKHR",
    b"eglDestroySyncKHR",
    b"eglClientWaitSyncKHR",
    b"eglGetSyncAttribKHR",
    b"eglWaitSyncKHR",
];

/// Expands to a lookup of the functions this library exports, by name, which
/// `eglGetProcAddress` returns instead of Mesa's: clients may look up any of them, the
/// direct textures too (the firmware's Cinemo video device does).
macro_rules! exported_functions {
    ($($name:ident),* $(,)?) => {
        fn exported_function(name: &[u8]) -> Option<*const ()> {
            match name {
                $(n if n == stringify!($name).as_bytes() => Some($name as *const ()),)*
                _ => None,
            }
        }
    };
}

exported_functions![
    eglGetError,
    eglGetDisplay,
    eglInitialize,
    eglTerminate,
    eglQueryString,
    eglGetConfigs,
    eglChooseConfig,
    eglGetConfigAttrib,
    eglCreateWindowSurface,
    eglCreatePbufferSurface,
    eglDestroySurface,
    eglQuerySurface,
    eglBindAPI,
    eglReleaseThread,
    eglCreateContext,
    eglDestroyContext,
    eglQueryContext,
    eglMakeCurrent,
    eglGetCurrentContext,
    eglGetCurrentSurface,
    eglGetCurrentDisplay,
    eglSwapBuffers,
    eglSwapInterval,
    eglGetProcAddress,
    glTexDirectVIV,
    glTexDirectVIVMap,
    glTexDirectInvalidateVIV,
];
