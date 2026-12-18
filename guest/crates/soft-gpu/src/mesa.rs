//! Mesa, the renderer: its EGL, whose entry points (the same names as this library's) are
//! looked up in it by handle, and the few GL calls this library makes itself to read frames
//! back and fill direct textures.
//!
//! Mesa's EGL is a dependency of this library (see build.rs), so it is loaded with the process;
//! looking it up here only takes its handle. It binds its own references to itself
//! (`-Bsymbolic`), so this library's functions of the same names never stand in for Mesa's.

use core::ffi::{CStr, c_char, c_void};

use crate::cmdline;
use crate::ffi::egl::*;
use crate::ffi::libc::{self, RTLD_LOCAL, RTLD_NOLOAD, RTLD_NOW};
use crate::ffi::log;
use crate::sync::Once;

/// Where Mesa is installed in the guest: its EGL library, its gallium driver and its GL
/// dispatch library (set by build.rs, which also makes it this library's run path). Mesa's
/// `libGLESv2.so.2` and `libGLESv1_CM.so.1` are installed in `/usr/lib`, in place of Vivante's,
/// and find the dispatch library here.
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

/// The GL calls this library makes itself: to read frames back and to fill direct textures.
pub struct Gl {
    pub get_string: unsafe extern "C" fn(GLenum) -> *const u8,
    pub get_integerv: unsafe extern "C" fn(GLenum, *mut GLint),
    pub bind_framebuffer: unsafe extern "C" fn(GLenum, GLuint),
    pub bind_buffer: unsafe extern "C" fn(GLenum, GLuint),
    pub pixel_storei: unsafe extern "C" fn(GLenum, GLint),
    pub read_pixels:
        unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, *mut c_void),
    pub tex_image_2d: unsafe extern "C" fn(
        GLenum,
        GLint,
        GLint,
        GLsizei,
        GLsizei,
        GLint,
        GLenum,
        GLenum,
        *const c_void,
    ),
    pub tex_sub_image_2d: unsafe extern "C" fn(
        GLenum,
        GLint,
        GLint,
        GLint,
        GLsizei,
        GLsizei,
        GLenum,
        GLenum,
        *const c_void,
    ),
}

static MESA: Once<Mesa> = Once::new();

/// Mesa, loaded on first use; `None` if it can't be (logged once).
pub fn get() -> Option<&'static Mesa> {
    MESA.get_or_init(|| {
        load().map_err(|message| log!("can't load Mesa from {DIR}: {message}")).ok()
    })
}

fn load() -> Result<Mesa, alloc::string::String> {
    // Select virgl when the machine booted with `nac.gpu=virgl` on its kernel command line, else
    // force software rendering (softpipe). `overwrite = 0` keeps an explicit environment override.
    let software = if hardware_gpu_enabled() { c"0" } else { c"1" };
    // SAFETY: NUL-terminated strings; done before Mesa reads its environment.
    unsafe { libc::setenv(c"LIBGL_ALWAYS_SOFTWARE".as_ptr(), software.as_ptr(), 0) };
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
            tex_image_2d: gl!(c"glTexImage2D"),
            tex_sub_image_2d: gl!(c"glTexSubImage2D"),
        },
    })
}

/// Whether the machine booted with host-GPU rendering enabled in `/proc/cmdline`.
fn hardware_gpu_enabled() -> bool {
    let mut buf = [0u8; 4096];
    libc::read_small(c"/proc/cmdline", &mut buf).is_some_and(cmdline::hardware_gpu_enabled)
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
    /// Mesa gives a client asking for OpenGL ES 2 an ES 3 context, which may also have its own
    /// read framebuffer bound; it is set aside for the read, like the pack state (see
    /// [`Transfer`]). An OpenGL ES 1 context is read like an ES 2 one: Mesa's has framebuffer
    /// objects (`GL_OES_framebuffer_object`, whose calls and names are ES 2's).
    ///
    /// # Safety
    /// A context must be current on this thread, its read surface at least that large, and
    /// `pixels` at least `width × height × 4` bytes.
    pub unsafe fn read_frame(&self, width: i32, height: i32, pixels: *mut u8) {
        let gl = &self.gl;
        // SAFETY: per the caller, a current context: every call below is valid in it, and the
        // output is a valid integer.
        unsafe {
            let es3 = self.is_es3();
            let (framebuffer, binding) = if es3 {
                (GL_READ_FRAMEBUFFER, GL_READ_FRAMEBUFFER_BINDING)
            } else {
                (GL_FRAMEBUFFER, GL_FRAMEBUFFER_BINDING)
            };
            let mut bound = 0;
            (gl.get_integerv)(binding, &mut bound);
            (gl.bind_framebuffer)(framebuffer, 0);
            self.with_client_memory(Transfer::Pack, es3, || {
                (gl.read_pixels)(0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, pixels.cast())
            });
            (gl.bind_framebuffer)(framebuffer, bound as GLuint);
        }
    }

    /// Fills the texture bound to `target` in the current context with `width × height`
    /// pixels of `format` and `kind` (`glTexImage2D`'s format and type) from `pixels`, rows
    /// packed, leaving the context's unpack state as it was: by `upload`, a new image, or new
    /// contents for an image of that size and format it has.
    ///
    /// # Safety
    /// A context must be current on this thread, and `pixels` must hold such an image.
    pub unsafe fn upload_texture(
        &self,
        target: GLenum,
        upload: Upload,
        (width, height): (i32, i32),
        (format, kind): (GLenum, GLenum),
        pixels: *const u8,
    ) {
        let (gl, pixels) = (&self.gl, pixels.cast());
        // SAFETY: per the caller.
        unsafe {
            self.with_client_memory(Transfer::Unpack, self.is_es3(), || match upload {
                Upload::Define => {
                    let internal_format = format as GLint;
                    (gl.tex_image_2d)(
                        target,
                        0,
                        internal_format,
                        width,
                        height,
                        0,
                        format,
                        kind,
                        pixels,
                    )
                }
                Upload::Replace => {
                    (gl.tex_sub_image_2d)(target, 0, 0, 0, width, height, format, kind, pixels)
                }
            });
        }
    }

    /// Runs `transfer_pixels`, a transfer between the current context and client memory, with
    /// that memory taken as tightly packed rows: the pixel store state of `transfer` and a
    /// pixel buffer the client may have bound for it are set aside for the call.
    ///
    /// # Safety
    /// A context must be current on this thread, OpenGL ES 3 or later if `es3`.
    unsafe fn with_client_memory(
        &self,
        transfer: Transfer,
        es3: bool,
        transfer_pixels: impl FnOnce(),
    ) {
        let gl = &self.gl;
        let get = |name| {
            let mut value = 0;
            // SAFETY: a current context per the caller; a valid output.
            unsafe { (gl.get_integerv)(name, &mut value) };
            value
        };
        let state = transfer.state();
        let store = if es3 { state.store } else { &state.store[..1] };
        let saved: alloc::vec::Vec<GLint> = store.iter().map(|&(name, _)| get(name)).collect();
        let bound_buffer = es3.then(|| get(state.buffer_binding));
        // SAFETY: a current context per the caller, with the state named for its version.
        unsafe {
            if bound_buffer.is_some() {
                (gl.bind_buffer)(state.buffer, 0);
            }
            for &(name, tight) in store {
                (gl.pixel_storei)(name, tight);
            }
            transfer_pixels();
            for (&(name, _), &value) in store.iter().zip(&saved) {
                (gl.pixel_storei)(name, value);
            }
            if let Some(bound) = bound_buffer {
                (gl.bind_buffer)(state.buffer, bound as GLuint);
            }
        }
    }

    /// Queries a GL string (`GL_RENDERER`, `GL_VERSION`, …) from the current context and passes
    /// it to `f` without letting the context-owned reference escape.
    ///
    /// # Safety
    /// A context must be current on the calling thread, and `f` must not destroy or release it.
    unsafe fn with_gl_string<R>(&self, name: GLenum, f: impl FnOnce(Option<&CStr>) -> R) -> R {
        // SAFETY: a current context per the caller; `glGetString` returns NULL or a NUL-terminated
        // string owned by the context, valid for the duration of `f`.
        let ptr = unsafe { (self.gl.get_string)(name) };
        let value = (!ptr.is_null()).then(|| unsafe { CStr::from_ptr(ptr.cast()) });
        f(value)
    }

    /// Logs the active Mesa GL renderer and version from the current context.
    ///
    /// # Safety
    /// A context must be current on the calling thread.
    pub unsafe fn log_renderer(&self) {
        // SAFETY: current context per caller; closures only format the strings and don't escape.
        unsafe {
            self.with_gl_string(GL_RENDERER, |renderer| {
                self.with_gl_string(GL_VERSION, |version| {
                    let renderer = renderer.and_then(|s| s.to_str().ok()).unwrap_or("?");
                    let version = version.and_then(|s| s.to_str().ok()).unwrap_or("?");
                    log!("renderer = {renderer}, {version}");
                });
            });
        }
    }

    /// Whether the current context is OpenGL ES 3 or later. ES 1 contexts have a version of
    /// their own form, `OpenGL ES-CM 1.1`.
    fn is_es3(&self) -> bool {
        // SAFETY: a current context per the callers.
        unsafe {
            self.with_gl_string(GL_VERSION, |version| {
                version.is_some_and(|version| {
                    version
                        .to_bytes()
                        .strip_prefix(b"OpenGL ES ")
                        .and_then(|rest| rest.first())
                        .is_some_and(|&major| major.is_ascii_digit() && major >= b'3')
                })
            })
        }
    }
}

/// How a texture upload treats the texture's image.
#[derive(Clone, Copy)]
pub enum Upload {
    /// Makes a new one (`glTexImage2D`).
    Define,
    /// Replaces the contents of one of the same size and format (`glTexSubImage2D`).
    Replace,
}

/// A direction of pixel transfers between a context and client memory.
#[derive(Clone, Copy)]
enum Transfer {
    /// Reads into client memory (`glReadPixels`).
    Pack,
    /// Writes from client memory (`glTexImage2D`).
    Unpack,
}

/// The client state that shapes a transfer.
struct TransferState {
    /// Pixel store parameters with the values for tightly packed rows. The first, the row
    /// alignment, is the only one OpenGL ES 1 and 2 have; ES 3 has all.
    store: &'static [(GLenum, GLint)],
    /// The pixel buffer target that redirects the transfer in ES 3, and its binding.
    buffer: GLenum,
    buffer_binding: GLenum,
}

impl Transfer {
    fn state(self) -> TransferState {
        match self {
            Transfer::Pack => TransferState {
                store: &[
                    (GL_PACK_ALIGNMENT, 1),
                    (GL_PACK_ROW_LENGTH, 0),
                    (GL_PACK_SKIP_ROWS, 0),
                    (GL_PACK_SKIP_PIXELS, 0),
                ],
                buffer: GL_PIXEL_PACK_BUFFER,
                buffer_binding: GL_PIXEL_PACK_BUFFER_BINDING,
            },
            Transfer::Unpack => TransferState {
                store: &[
                    (GL_UNPACK_ALIGNMENT, 1),
                    (GL_UNPACK_ROW_LENGTH, 0),
                    (GL_UNPACK_SKIP_ROWS, 0),
                    (GL_UNPACK_SKIP_PIXELS, 0),
                    (GL_UNPACK_IMAGE_HEIGHT, 0),
                    (GL_UNPACK_SKIP_IMAGES, 0),
                ],
                buffer: GL_PIXEL_UNPACK_BUFFER,
                buffer_binding: GL_PIXEL_UNPACK_BUFFER_BINDING,
            },
        }
    }
}
