//! The output implementation table: every call winston makes into an output (ABI doc §2).

use crate::buffer;
use crate::ffi::winston::OutputImplementation;
use crate::output::callbacks as output;

pub static IMPLEMENTATION: OutputImplementation = OutputImplementation {
    get_width: Some(output::get_width),
    get_height: Some(output::get_height),
    damage: Some(output::damage),
    trigger_update: Some(output::trigger_update),
    // Reached only through `wlxs_output_set_background`, which nothing calls; the background
    // comes from the configuration instead.
    set_background: None,
    create_buffer: Some(buffer::create_buffer),
    wrap_buffer: Some(buffer::wrap_buffer),
    buffer_update: Some(buffer::buffer_update),
    buffer_load: Some(buffer::buffer_load),
    buffer_free: Some(buffer::buffer_free),
    buffer_width: Some(buffer::buffer_width),
    buffer_height: Some(buffer::buffer_height),
    buffer_get_pixel: Some(buffer::buffer_get_pixel),
    buffer_has_alpha: Some(buffer::buffer_has_alpha),
    buffer_read_pixels: Some(buffer::buffer_read_pixels),
    // No hardware cursor planes.
    set_hw_cursor: None,
    move_hw_cursor: None,
    destroy_hw_cursor: None,
    // Without it winston reads screenshots through `read_pixels` into the shm buffer itself.
    screenshot: None,
    read_pixels: Some(output::read_pixels),
    update_pending: Some(output::update_pending),
};
