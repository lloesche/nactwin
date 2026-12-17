//! Mesa, the renderer: its EGL, whose entry points (the same names as this library's) are
//! looked up in it by handle, and the few GL calls this library makes itself to read frames
//! back.
//!
//! Mesa's EGL is a dependency of this library (see build.rs), so it is loaded with the process;
//! looking it up here only takes its handle. It binds its own references to itself
//! (`-Bsymbolic`), so this library's functions of the same names never stand in for Mesa's.

use core::ffi::{CStr, c_char, c_void};

use crate::ffi::egl::*;
use crate::ffi::libc::{self, RTLD_LOCAL, RTLD_NOLOAD, RTLD_NOW};
use crate::ffi::log;
use crate::sync::Once;

/// Where Mesa is installed in the guest: its EGL library, its gallium driver and its GL
/// dispatch library (set by build.rs, which also makes it this library's run path). Mesa's
/// `libGLESv2.so.2` is installed in `/usr/lib`, in place of Vivante's, and finds the dispatch
/// library here.
pub const DIR: &str = env!("SOFT_GPU_DIR");

/// Mesa's EGL library, installed under its own name so it can't be mistaken for this one.
const EGL_LIBRARY: &CStr = match CStr::from_bytes_with_nul(
    concat!(env!("SOFT_GPU_DIR"), "/libEGL_mesa.so.1\0").as_bytes(),
) {
    Ok(path) => path,
    Err(_) => panic!("a NUL-terminated path"),
};

/// Mesa's EGL and GL entry points.
pub struct Mesa {
    pub get_platform_display:
        unsafe extern "C" fn(EGLenum, *mut c_void, *const EGLAttrib) -> EGLDisplay,
    pub initialize: unsafe extern "C" fn(EGLDisplay, *mut EGLint, *mut EGLint) -> EGLBoolean,
    pub terminate: unsafe extern "C" fn(EGLDisplay) -> EGLBoolean,
    pub get_error: unsafe extern "C" fn() -> EGLint,
    pub query_string: unsafe extern "C" fn(EGLDisplay, EGLint) -> *const c_char,
    pub get_configs:
        unsafe extern "C" fn(EGLDisplay, *mut EGLConfig, EGLint, *mut EGLint) -> EGLBoolean,
    pub choose_config: unsafe extern "C" fn(
        EGLDisplay,
        *const EGLint,
        *mut EGLConfig,
        EGLint,
        *mut EGLint,
    ) -> EGLBoolean,
    pub get_config_attrib:
        unsafe extern "C" fn(EGLDisplay, EGLConfig, EGLint, *mut EGLint) -> EGLBoolean,
    pub create_context:
        unsafe extern "C" fn(EGLDisplay, EGLConfig, EGLContext, *const EGLint) -> EGLContext,
    pub destroy_context: unsafe extern "C" fn(EGLDisplay, EGLContext) -> EGLBoolean,
    pub query_context:
        unsafe extern "C" fn(EGLDisplay, EGLContext, EGLint, *mut EGLint) -> EGLBoolean,
    pub create_pbuffer_surface:
        unsafe extern "C" fn(EGLDisplay, EGLConfig, *const EGLint) -> EGLSurface,
    pub destroy_surface: unsafe extern "C" fn(EGLDisplay, EGLSurface) -> EGLBoolean,
    pub query_surface:
        unsafe extern "C" fn(EGLDisplay, EGLSurface, EGLint, *mut EGLint) -> EGLBoolean,
    pub make_current:
        unsafe extern "C" fn(EGLDisplay, EGLSurface, EGLSurface, EGLContext) -> EGLBoolean,
    pub bind_api: unsafe extern "C" fn(EGLenum) -> EGLBoolean,
    pub release_thread: unsafe extern "C" fn() -> EGLBoolean,
    pub get_current_context: unsafe extern "C" fn() -> EGLContext,
    pub get_current_surface: unsafe extern "C" fn(EGLint) -> EGLSurface,
    pub get_current_display: unsafe extern "C" fn() -> EGLDisplay,
    pub get_proc_address: unsafe extern "C" fn(*const c_char) -> Proc,
    pub gl: Gl,
}

/// The GL calls used to read a frame back.
pub struct Gl {
    pub get_string: unsafe extern "C" fn(GLenum) -> *const u8,
    pub get_integerv: unsafe extern "C" fn(GLenum, *mut GLint),
    pub bind_framebuffer: unsafe extern "C" fn(GLenum, GLuint),
    pub bind_buffer: unsafe extern "C" fn(GLenum, GLuint),
    pub pixel_storei: unsafe extern "C" fn(GLenum, GLint),
    pub read_pixels:
        unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, *mut c_void),
}

static MESA: Once<Mesa> = Once::new();

/// Mesa, loaded on first use; `None` if it can't be (logged once).
pub fn get() -> Option<&'static Mesa> {
    MESA.get_or_init(|| {
        load().map_err(|message| log!("can't load Mesa from {DIR}: {message}")).ok()
    })
}

fn load() -> Result<Mesa, alloc::string::String> {
    // Software rendering only, whatever DRM devices the machine has.
    // SAFETY: NUL-terminated strings; done before Mesa reads its environment.
    unsafe { libc::setenv(c"LIBGL_ALWAYS_SOFTWARE".as_ptr(), c"1".as_ptr(), 0) };
    // SAFETY: a NUL-terminated path. Only a library already loaded with the process is taken:
    // loading Mesa now would crash in its initialisers (see build.rs).
    let library =
        unsafe { libc::dlopen(EGL_LIBRARY.as_ptr(), RTLD_NOW | RTLD_LOCAL | RTLD_NOLOAD) };
    if library.is_null() {
        return Err("it wasn't loaded with the process (this library was built without it, see \
                    soft-gpu's build.rs)"
            .into());
    }
    let symbol = |name: &CStr| -> Result<*mut c_void, alloc::string::String> {
        // SAFETY: a library handle from dlopen and a NUL-terminated name.
        let address = unsafe { libc::dlsym(library, name.as_ptr()) };
        if address.is_null() {
            Err(alloc::format!("{}: {}", name.to_string_lossy(), libc::dl_error()))
        } else {
            Ok(address)
        }
    };
    macro_rules! egl {
        ($name:literal) => {
            // SAFETY: Mesa exports the EGL 1.5 entry point under its standard signature, which
            // the field's type spells out.
            unsafe { function(symbol($name)?) }
        };
    }
    let get_proc_address: unsafe extern "C" fn(*const c_char) -> Proc = egl!(c"eglGetProcAddress");
    let gl = |name: &CStr| -> Result<unsafe extern "C" fn(), alloc::string::String> {
        // SAFETY: a NUL-terminated name; Mesa returns core GL functions too
        // (EGL_KHR_get_all_proc_addresses).
        unsafe { get_proc_address(name.as_ptr()) }
            .ok_or_else(|| alloc::format!("no {}", name.to_string_lossy()))
    };
    macro_rules! gl {
        ($name:literal) => {
            // SAFETY: the GL ES 2 function of that name, with the signature of the field.
            unsafe { function(gl($name)? as *mut c_void) }
        };
    }
    Ok(Mesa {
        get_platform_display: egl!(c"eglGetPlatformDisplay"),
        initialize: egl!(c"eglInitialize"),
        terminate: egl!(c"eglTerminate"),
        get_error: egl!(c"eglGetError"),
        query_string: egl!(c"eglQueryString"),
        get_configs: egl!(c"eglGetConfigs"),
        choose_config: egl!(c"eglChooseConfig"),
        get_config_attrib: egl!(c"eglGetConfigAttrib"),
        create_context: egl!(c"eglCreateContext"),
        destroy_context: egl!(c"eglDestroyContext"),
        query_context: egl!(c"eglQueryContext"),
        create_pbuffer_surface: egl!(c"eglCreatePbufferSurface"),
        destroy_surface: egl!(c"eglDestroySurface"),
        query_surface: egl!(c"eglQuerySurface"),
        make_current: egl!(c"eglMakeCurrent"),
        bind_api: egl!(c"eglBindAPI"),
        release_thread: egl!(c"eglReleaseThread"),
        get_current_context: egl!(c"eglGetCurrentContext"),
        get_current_surface: egl!(c"eglGetCurrentSurface"),
        get_current_display: egl!(c"eglGetCurrentDisplay"),
        get_proc_address,
        gl: Gl {
            get_string: gl!(c"glGetString"),
            get_integerv: gl!(c"glGetIntegerv"),
            bind_framebuffer: gl!(c"glBindFramebuffer"),
            bind_buffer: gl!(c"glBindBuffer"),
            pixel_storei: gl!(c"glPixelStorei"),
            read_pixels: gl!(c"glReadPixels"),
        },
    })
}

/// The C function of type `F` at `address`.
///
/// # Safety
/// `address` must be a function of type `F`, which must be a function pointer type.
unsafe fn function<F: Copy>(address: *mut c_void) -> F {
    const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
    // SAFETY: same size; a function's address as its pointer type, per the caller.
    unsafe { core::mem::transmute_copy(&address) }
}

impl Mesa {
    /// Reads the current context's default read framebuffer, `width × height` RGBA pixels from
    /// the bottom row up, into `pixels`, leaving the context's pack state and bindings as they
    /// were.
    ///
    /// Mesa gives a client asking for OpenGL ES 2 an ES 3 context, where a client may also have
    /// a pixel-pack buffer bound, pack row length and skips set, and its own read framebuffer;
    /// all of them are set aside for the read.
    ///
    /// # Safety
    /// A context must be current on this thread, its read surface at least that large, and
    /// `pixels` at least `width × height × 4` bytes.
    pub unsafe fn read_frame(&self, width: i32, height: i32, pixels: *mut u8) {
        let gl = &self.gl;
        // SAFETY: per the caller, a current context: every call below is valid in it (the ES 3
        // state only where the context is ES 3), and the outputs are valid integers.
        unsafe {
            let es3 = self.is_es3();
            let (framebuffer, binding, store): (GLenum, GLenum, &[GLenum]) = if es3 {
                (GL_READ_FRAMEBUFFER, GL_READ_FRAMEBUFFER_BINDING, &PACK_STATE_ES3)
            } else {
                (GL_FRAMEBUFFER, GL_FRAMEBUFFER_BINDING, &PACK_STATE_ES2)
            };
            let get = |name| {
                let mut value = 0;
                (gl.get_integerv)(name, &mut value);
                value
            };
            let bound_framebuffer = get(binding);
            let saved: alloc::vec::Vec<(GLenum, GLint)> =
                store.iter().map(|&n| (n, get(n))).collect();
            let bound_pack_buffer = es3.then(|| get(GL_PIXEL_PACK_BUFFER_BINDING));

            (gl.bind_framebuffer)(framebuffer, 0);
            if bound_pack_buffer.is_some() {
                (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, 0);
            }
            for &(name, _) in &saved {
                (gl.pixel_storei)(name, if name == GL_PACK_ALIGNMENT { 4 } else { 0 });
            }
            (gl.read_pixels)(0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, pixels.cast());
            for &(name, value) in &saved {
                (gl.pixel_storei)(name, value);
            }
            if let Some(buffer) = bound_pack_buffer {
                (gl.bind_buffer)(GL_PIXEL_PACK_BUFFER, buffer as GLuint);
            }
            (gl.bind_framebuffer)(framebuffer, bound_framebuffer as GLuint);
        }
    }

    /// Whether the current context is OpenGL ES 3 or later.
    fn is_es3(&self) -> bool {
        // SAFETY: a current context per read_frame's caller; the version is a NUL-terminated
        // string owned by the context.
        let version = unsafe { (self.gl.get_string)(GL_VERSION) };
        if version.is_null() {
            return false;
        }
        // SAFETY: see above.
        let version = unsafe { CStr::from_ptr(version.cast()) }.to_bytes();
        version
            .strip_prefix(b"OpenGL ES ")
            .and_then(|rest| rest.first())
            .is_some_and(|&major| major.is_ascii_digit() && major >= b'3')
    }
}

/// Pack state the read sets aside: what an OpenGL ES 2 context has, and what ES 3 adds.
const PACK_STATE_ES2: [GLenum; 1] = [GL_PACK_ALIGNMENT];
const PACK_STATE_ES3: [GLenum; 4] =
    [GL_PACK_ALIGNMENT, GL_PACK_ROW_LENGTH, GL_PACK_SKIP_ROWS, GL_PACK_SKIP_PIXELS];
