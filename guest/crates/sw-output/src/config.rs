//! The plugin's settings in winston's configuration file (`/etc/wayland/compositor.conf`).
//!
//! winston stores `key = value` as `key`, and a list `key = a, b, ...` as `key.0`, `key.1`, ...
//! The keys are global, shared by all plugins. This plugin reads:
//!
//! | key | meaning |
//! |---|---|
//! | `fb = <fbdev>, ...` | one output per entry; the same device may appear more than once |
//! | `output-N-viewport = <x>, <y>, <width>, <height>` | the part of the framebuffer output N shows (default: all of it) |
//! | `output-N-origin = <x>, <y>` | output N's position in the global compositor space (default: 0, 0) |
//! | `output-N-geometry = <width>, <height>` | output N's physical size in mm (default: from the fbdev) |
//! | `output-N-vsync = <n>` | output N repaints at most every n-th refresh (default: 1) |
//! | `background = <png>` | image tiled behind all outputs (default: what the framebuffer showed) |
//!
//! `N` counts the outputs set up successfully, in `fb` order. Except for `viewport`, the keys
//! are those of the original `viv-output` plugin.

use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_long};
use core::fmt::{self, Write};

use blit::Rect;

use crate::ffi::log;
use crate::ffi::winston::{self, wlxs_config_get_int, wlxs_config_get_string};

/// Maximum number of `fb.N` entries, as in the original plugin.
const MAX_FRAMEBUFFERS: usize = 10;

/// winston's configuration, borrowed for the plugin's initialisation.
pub struct Config<'a>(&'a winston::Config);

impl<'a> Config<'a> {
    /// # Safety
    /// `config` must be the configuration winston passed to the plugin's init function, used
    /// only before init returns.
    pub unsafe fn new(config: *const winston::Config) -> Self {
        // SAFETY: per the caller.
        Self(unsafe { &*config })
    }

    /// The fbdev paths from `fb`, in order.
    pub fn framebuffers(&self) -> Vec<&'a CStr> {
        if let Some(path) = self.string(c"fb") {
            return Vec::from([path]);
        }
        (0..MAX_FRAMEBUFFERS)
            .map_while(|i| self.string(Key::new(format_args!("fb.{i}")).as_c_str()))
            .collect()
    }

    /// `background`.
    pub fn background(&self) -> Option<&'a CStr> {
        self.string(c"background")
    }

    /// The `output-N-*` settings for output `id`.
    pub fn output(&self, id: u32) -> OutputConfig {
        let key = |name| Key::new(format_args!("output-{id}-{name}"));
        let viewport = self.ints(&key("viewport")).map(|[x, y, w, h]| Rect::new(x, y, w, h));
        let vsync_interval = self.int(key("vsync").as_c_str());
        OutputConfig {
            viewport,
            origin: self.ints(&key("origin")).map_or((0, 0), |[x, y]| (x, y)),
            physical_size: self.ints(&key("geometry")).map(|[w, h]| (w, h)),
            vsync_interval: vsync_interval
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .unwrap_or(1),
        }
    }

    fn string(&self, key: &CStr) -> Option<&'a CStr> {
        let mut value: *const c_char = core::ptr::null();
        // SAFETY: a live config (Config invariant) and a NUL-terminated key.
        let found = unsafe { wlxs_config_get_string(self.0, key.as_ptr(), &mut value) } == 0;
        // SAFETY: winston returns a NUL-terminated string owned by the config.
        (found && !value.is_null()).then(|| unsafe { CStr::from_ptr(value) })
    }

    fn int(&self, key: &CStr) -> Option<i32> {
        let mut value: c_long = 0;
        // SAFETY: a live config (Config invariant) and a NUL-terminated key.
        let found = unsafe { wlxs_config_get_int(self.0, key.as_ptr(), &mut value) } == 0;
        found.then_some(value)
    }

    /// The list `key = a, b, ...` with exactly `N` integers, stored as `key.0` ... `key.N-1`.
    /// A list that is present but malformed is logged and ignored.
    fn ints<const N: usize>(&self, key: &Key) -> Option<[i32; N]> {
        let items: Vec<Option<i32>> = (0..N)
            .map(|i| self.int(Key::new(format_args!("{}.{i}", key.as_str())).as_c_str()))
            .collect();
        if items.iter().all(Option::is_none) {
            return None;
        }
        let values: Option<Vec<i32>> = items.into_iter().collect();
        let values = values.and_then(|v| <[i32; N]>::try_from(v).ok());
        if values.is_none() {
            log!(
                Error,
                "%s: expected %d integers, ignored",
                key.as_c_str().as_ptr(),
                N as core::ffi::c_int
            );
        }
        values
    }
}

/// Settings of one output, see the module documentation.
pub struct OutputConfig {
    pub viewport: Option<Rect>,
    pub origin: (i32, i32),
    pub physical_size: Option<(i32, i32)>,
    pub vsync_interval: u32,
}

/// A configuration key built on the stack.
struct Key {
    bytes: [u8; 40],
    len: usize,
}

impl Key {
    /// Formats a key; keys too long for the buffer are cut short (and won't be found).
    fn new(args: fmt::Arguments) -> Self {
        let mut key = Key { bytes: [0; 40], len: 0 };
        let _ = key.write_fmt(args);
        key
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }

    fn as_c_str(&self) -> &CStr {
        CStr::from_bytes_until_nul(&self.bytes).expect("always NUL-terminated")
    }
}

impl Write for Key {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        // Keep the last byte for the terminating NUL.
        let end = self.len + s.len();
        if end >= self.bytes.len() {
            return Err(fmt::Error);
        }
        self.bytes[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}
