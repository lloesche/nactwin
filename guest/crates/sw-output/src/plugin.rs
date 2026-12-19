//! The plugin's entry points (ABI doc §1).
//!
//! winston derives the symbol names from the plugin name in its `plugin = ...` list, mapping
//! every non-alphanumeric character to `_`: `sw-output` loads `libwlxs-sw-output.so` and looks
//! up `wlxs_sw_output_plugin_info` and `wlxs_sw_output_plugin_init`.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::{CStr, c_int};

use blit::{Image, PixelFormat, Pixels, Rect, Region};

use crate::config::Config;
use crate::ffi::log;
use crate::ffi::text::Lossy;
use crate::ffi::wayland::EventLoop;
use crate::ffi::{libc, winston};
use crate::output::{Output, OutputHandle};

#[unsafe(no_mangle)]
#[allow(non_upper_case_globals, reason = "the symbol name winston looks up")]
pub static wlxs_sw_output_plugin_info: winston::PluginInfo = winston::PluginInfo {
    version: c"0.13.2 nactwin".as_ptr(),
    description: c"output plugin compositing in software into fbdev framebuffers".as_ptr(),
    help: HELP.0.as_ptr(),
};

static HELP: winston::CStrList<7> = winston::CStrList([
    c"fb = <fbdev-0>, <fbdev-1>, ...   (devices may repeat)".as_ptr(),
    c"output-<N>-viewport = <x>, <y>, <width>, <height>   (part of the fbdev shown)".as_ptr(),
    c"output-<N>-origin = <x>, <y>".as_ptr(),
    c"output-<N>-geometry = <phys_width>, <phys_height>".as_ptr(),
    c"output-<N>-vsync = <refreshes per frame>".as_ptr(),
    c"background = <png>".as_ptr(),
    core::ptr::null(),
]);

/// The object winston keeps for the plugin.
#[repr(C)]
struct Plugin {
    /// winston fills in all but `destroy` after init.
    header: UnsafeCell<winston::PluginHeader>,
    outputs: Vec<OutputHandle>,
}

/// Sets up one output per configured framebuffer. Returns NULL, which winston logs, if none
/// could be set up.
///
/// # Safety
/// winston calls it once, with its compositor and configuration.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wlxs_sw_output_plugin_init(
    compositor: *mut winston::Compositor,
    config: *const winston::Config,
) -> *mut winston::PluginHeader {
    // SAFETY: valid for the duration of this call.
    let config = unsafe { Config::new(config) };
    // SAFETY: winston's compositor and display live until the plugins are destroyed.
    let Some(event_loop) = (unsafe { EventLoop::of((*compositor).display) }) else {
        return core::ptr::null_mut();
    };
    let background = config.background().and_then(load_image).map(Rc::new);
    let mut outputs: Vec<(&CStr, OutputHandle)> = Vec::new();
    for path in config.framebuffers() {
        let id = outputs.len() as u32;
        let output_config = config.output(id);
        // SAFETY: as above; the plugin owns the outputs and is destroyed before the compositor.
        match unsafe {
            Output::create(compositor, event_loop, id, path, output_config, background.as_ref())
        } {
            Some(output) => outputs.push((path, output)),
            None => log!(Error, "failed to set up an output on {}", Lossy(path)),
        }
    }
    if outputs.is_empty() {
        log!(Error, "no output (see the fb key)");
        return core::ptr::null_mut();
    }
    // Clear any visible framebuffer area not claimed by any configured output on the same device
    // (such as early boot splash pixels on the LVDS2 half of `/dev/fb0`).
    for (idx, (path, output)) in outputs.iter().enumerate() {
        if outputs[..idx].iter().any(|(prev, _)| prev == path) {
            continue;
        }
        let viewports: Vec<Rect> = outputs[idx..]
            .iter()
            .filter(|(other_path, _)| other_path == path)
            .map(|(_, other)| other.viewport())
            .collect();
        let unused = Region::from(output.framebuffer_visible()).subtract(&viewports);
        if !unused.is_empty() {
            output.clear_framebuffer_region(&unused);
        }
    }
    let outputs: Vec<OutputHandle> = outputs.into_iter().map(|(_, output)| output).collect();
    log!(Info, "{} output(s)", outputs.len());
    let header = winston::PluginHeader {
        destroy: Some(destroy),
        name: core::ptr::null_mut(),
        link: crate::ffi::wayland::WlList {
            prev: core::ptr::null_mut(),
            next: core::ptr::null_mut(),
        },
        dl_handle: core::ptr::null_mut(),
    };
    Box::into_raw(Box::new(Plugin { header: UnsafeCell::new(header), outputs })).cast()
}

/// Called by winston at shutdown: tears down all outputs.
unsafe extern "C" fn destroy(plugin: *mut winston::PluginHeader) {
    // SAFETY: the object returned by init; winston doesn't use it afterwards.
    drop(unsafe { Box::from_raw(plugin.cast::<Plugin>()) });
}

/// Loads the PNG at `path` as straight-alpha ARGB. Failures are logged.
fn load_image(path: &CStr) -> Option<Image> {
    let (mut width, mut height, mut stride): (c_int, c_int, c_int) = (0, 0, 0);
    // SAFETY: a NUL-terminated path and three out-parameters.
    let data =
        unsafe { winston::wlxs_load_image(path.as_ptr(), &mut width, &mut height, &mut stride) };
    if data.is_null() {
        log!(Error, "cannot load the background {}", Lossy(path));
        return None;
    }
    let (w, h, s) = (width.max(0) as usize, height.max(0) as usize, stride.max(0) as usize);
    let image = blit::span(w, h, s).map(|len| {
        // SAFETY: winston returns `height` rows of `stride` bytes.
        let bytes = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), len) };
        let mut image = Image::new(w, h, PixelFormat::ARGB);
        image.load(
            (0, 0),
            &Pixels::new(bytes, w, h, s).expect("span checked"),
            Rect::new(0, 0, width, height),
        );
        image
    });
    // SAFETY: the pixels are malloc'd and ours.
    unsafe { libc::free(data) };
    image
}
