//! Vivante's direct textures (`GL_VIV_direct_texture`), which the firmware's video clients use
//! to show frames without copying them through `glTexImage2D` themselves: the texture's pixels
//! live in memory the client writes to, and `glTexDirectInvalidateVIV` tells the GPU they
//! changed.
//!
//! * `glTexDirectVIV(target, width, height, format, pixels)` gives the texture bound to
//!   `target` memory of its own and returns its address in `pixels[0]` (the formats here have
//!   one plane). MirrorLink draws the phone's screen into it.
//! * `glTexDirectVIVMap(target, width, height, format, logical, physical)` makes the client's
//!   memory at `*logical` the texture's (`physical`, its bus address for the GPU, has no use
//!   here). The video framework maps each captured camera frame.
//! * `glTexDirectInvalidateVIV(target)` makes the bound texture show its memory as it is now.
//!
//! On the unit the GPU samples that memory itself; here the invalidation uploads it into
//! Mesa's texture, converting YUV to RGB. Only the formats the firmware's linked clients use
//! are taken: `GL_RGB565` (MirrorLink) and `GL_VIV_UYVY` (the cameras). A call this library
//! can't serve (another format or target, no current context, a size too large) is logged and
//! does nothing (`glTexDirectVIV` returns no memory), where Vivante's records a GL error.
//!
//! A texture's memory is recorded by context and texture name, until the name is given memory
//! again or the context is destroyed. As on the unit, a texture deleted (by Mesa's call) loses
//! its memory: a texture made later under the same name needs `glTexDirectVIV` or
//! `glTexDirectVIVMap` before an invalidation, which would otherwise show the old memory (or
//! read a mapping the client has given up).
//!
//! An invalidation of a texture whose image (size and format) is unchanged since the last one
//! replaces the contents of Mesa's texture rather than making a new one, and reuses its
//! conversion buffer. Clients that change the texture's image by other calls in between give it
//! memory again (the firmware's do), which starts afresh.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr::null_mut;

use crate::ffi::egl::*;
use crate::ffi::log;
use crate::mesa::{self, Mesa, Upload};
use crate::sync::Lock;

const GL_RGB565: GLenum = 0x8D62;
const GL_VIV_UYVY: GLenum = 0x8FC3;

/// The direct textures.
static TEXTURES: Lock<BTreeMap<Key, Texture>> = Lock::new(BTreeMap::new());

/// A texture: its context (as an address) and its name.
type Key = (usize, GLuint);

struct Texture {
    image: Image,
    memory: Memory,
    /// Whether Mesa's texture has `image` from an earlier upload, which a new one can replace.
    uploaded: bool,
    /// RGBA pixels converted from a YUV image, kept for the next upload.
    converted: Vec<u8>,
}

enum Memory {
    /// From `glTexDirectVIV`, written by the client.
    Own(Vec<u8>),
    /// From `glTexDirectVIVMap`: the client's.
    Mapped(ClientMemory),
}

/// The address of memory a client mapped.
struct ClientMemory(*const u8);

// SAFETY: the client keeps the memory valid while it's mapped (Vivante's contract), whichever
// thread uploads it.
unsafe impl Send for ClientMemory {}

/// What a texture's memory holds.
#[derive(Clone, Copy, PartialEq)]
struct Image {
    width: usize,
    height: usize,
    format: Format,
    /// The bytes of its memory, rows packed.
    len: usize,
}

/// The pixel formats served.
#[derive(Clone, Copy, PartialEq)]
enum Format {
    Rgb565,
    Uyvy,
}

impl Image {
    /// The image a client describes, if this library serves it.
    fn new(width: GLsizei, height: GLsizei, format: GLenum) -> Result<Self, &'static str> {
        let (Ok(width), Ok(height)) = (usize::try_from(width), usize::try_from(height)) else {
            return Err("a negative size");
        };
        let (format, len) = match format {
            GL_RGB565 => (Format::Rgb565, width.checked_mul(height).and_then(|n| n.checked_mul(2))),
            GL_VIV_UYVY => (Format::Uyvy, blit::uyvy_len(width, height)),
            _ => return Err("a format this library doesn't convert"),
        };
        // A conversion to RGBA and GL's sizes have to fit too.
        let rgba_fits = width.checked_mul(height).and_then(|n| n.checked_mul(4)).is_some();
        let gl_fits = i32::try_from(width).is_ok() && i32::try_from(height).is_ok();
        match len {
            Some(len) if rgba_fits && gl_fits => Ok(Image { width, height, format, len }),
            _ => Err("a size too large"),
        }
    }

    /// Uploads `memory`, which holds this image, into the texture bound to `target` in Mesa's
    /// current context, by `upload`, converting it into `converted` if it's YUV.
    ///
    /// # Safety
    /// A context must be current.
    unsafe fn upload(
        self,
        mesa: &Mesa,
        target: GLenum,
        upload: Upload,
        memory: &[u8],
        converted: &mut Vec<u8>,
    ) {
        // Fits: checked when the image was made.
        let size = (self.width as i32, self.height as i32);
        let (pixels, gl_format) = match self.format {
            Format::Rgb565 => (memory, (GL_RGB, GL_UNSIGNED_SHORT_5_6_5)),
            Format::Uyvy => {
                converted.resize(self.width * self.height * 4, 0);
                blit::uyvy_to_rgba(memory, converted, self.width, self.height);
                (&converted[..], (GL_RGBA, GL_UNSIGNED_BYTE))
            }
        };
        // SAFETY: a current context per the caller; an image of that size and format.
        unsafe { mesa.upload_texture(target, upload, size, gl_format, pixels.as_ptr()) };
    }
}

/// # Safety
/// `pixels` must have room for a plane address.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTexDirectVIV(
    target: GLenum,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    pixels: *mut *mut c_void,
) {
    let call = format_args!("glTexDirectVIV({target:#x}, {width}, {height}, {format:#x})");
    let address = match served(call, target, (width, height), format) {
        Some((key, image)) => {
            let mut memory = vec![0; image.len];
            let address = memory.as_mut_ptr().cast();
            give(key, image, Memory::Own(memory));
            address
        }
        None => null_mut(),
    };
    // SAFETY: room for an address per the caller; the memory stays with the texture.
    unsafe { *pixels = address };
}

/// # Safety
/// `logical` must point to the address of memory holding a `width × height` image of
/// `format`, which stays valid until the texture is given other memory or deleted.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glTexDirectVIVMap(
    target: GLenum,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    logical: *mut *mut c_void,
    _physical: *const GLuint,
) {
    let call = format_args!("glTexDirectVIVMap({target:#x}, {width}, {height}, {format:#x})");
    let Some((key, image)) = served(call, target, (width, height), format) else { return };
    // SAFETY: readable per the caller.
    let memory = ClientMemory(unsafe { *logical }.cast());
    give(key, image, Memory::Mapped(memory));
}

#[unsafe(no_mangle)]
pub extern "C" fn glTexDirectInvalidateVIV(target: GLenum) {
    let Some((mesa, key)) = bound(target) else { return };
    let mut textures = TEXTURES.lock();
    let Some(texture) = textures.get_mut(&key) else { return };
    let address = match texture.memory {
        Memory::Own(ref memory) => memory.as_ptr(),
        Memory::Mapped(ClientMemory(address)) => address,
    };
    // SAFETY: the texture's memory, of its image's length (allocated so, or the mapping
    // client's promise).
    let memory = unsafe { core::slice::from_raw_parts(address, texture.image.len) };
    let upload = if texture.uploaded { Upload::Replace } else { Upload::Define };
    // SAFETY: Mesa's context is current (`bound`).
    unsafe { texture.image.upload(mesa, target, upload, memory, &mut texture.converted) };
    texture.uploaded = true;
}

/// Forgets the direct textures of `context`, which has been destroyed.
pub fn forget_context(context: EGLContext) {
    TEXTURES.lock().retain(|&(owner, _), _| owner != context as usize);
}

/// Makes `memory` the memory of texture `key`, holding `image`. What an earlier upload of the
/// same image left (Mesa's texture, the conversion buffer) is kept.
fn give(key: Key, image: Image, memory: Memory) {
    let mut textures = TEXTURES.lock();
    let earlier = textures.remove(&key).filter(|earlier| earlier.image == image);
    let (uploaded, converted) = earlier.map_or((false, Vec::new()), |t| (t.uploaded, t.converted));
    textures.insert(key, Texture { image, memory, uploaded, converted });
}

/// The texture bound to `target` that a client gives memory for an image of `size` and
/// `format` with `call`; `None` (logged) if this library can't serve it.
fn served(
    call: core::fmt::Arguments<'_>,
    target: GLenum,
    (width, height): (GLsizei, GLsizei),
    format: GLenum,
) -> Option<(Key, Image)> {
    let texture = || {
        let image = Image::new(width, height, format)?;
        let (_, key) = bound(target).ok_or("no current context, or a target other than 2D")?;
        Ok((key, image))
    };
    texture().map_err(|reason: &str| log!("{call}: {reason}, ignored")).ok()
}

/// Mesa, and the texture bound to `target` in the current context: `None` without a current
/// context or for a target other than `GL_TEXTURE_2D`.
fn bound(target: GLenum) -> Option<(&'static Mesa, Key)> {
    let mesa = mesa::get()?;
    // SAFETY: plain Mesa call.
    let context = unsafe { (mesa.get_current_context)() };
    if target != GL_TEXTURE_2D || context.is_null() {
        return None;
    }
    let mut name = 0;
    // SAFETY: a current context; a valid output.
    unsafe { (mesa.gl.get_integerv)(GL_TEXTURE_BINDING_2D, &mut name) };
    Some((mesa, (context as usize, name as GLuint)))
}
