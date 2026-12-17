//! Drawing one surface of a view into an output's frame (ABI doc §3.3).
//!
//! winston walks its views bottom to top and calls [`draw_view`] for every surface with a
//! buffer on the output. Only the part inside the output's damage and the view's visible region
//! is drawn. Plain views are copied 1:1 (the opaque part without blending); transformed views
//! are scaled. The pixel geometry, including its fixed-point rounding, matches the original
//! plugin.

use core::ffi::c_int;

use blit::fixed::{self, Fixed};
use blit::{Op, Rect, Region, blit, stretch_blit};

use crate::buffer::Buffer;
use crate::ffi::winston::{self, Surface, View};
use crate::output::Output;

/// The callback for `wlxs_output_repaint`: draws `surface`, at `(x, y)` relative to the
/// view's main surface (subsurfaces), as part of `view`.
pub unsafe extern "C" fn draw_view(
    output: *mut winston::Output,
    view: *mut View,
    x: c_int,
    y: c_int,
    surface: *mut Surface,
) {
    // SAFETY: winston passes its live output, view and surface. Of these, only the view is
    // modified during the call: by `wlxs_view_transform_to_global` in `scaled_placement`,
    // before any reference to it is created.
    let output = unsafe { Output::from_base(output) };
    let (alpha, transformed, is_main_surface) = unsafe {
        ((*view).alpha.min(255) as i32, (*view).transformed != 0, (*view).surface == surface)
    };
    let surface = unsafe { &*surface };
    let Some(buffer) = (unsafe { Buffer::from_raw(surface.buffer) }) else { return };
    if alpha == 0 {
        return;
    }
    let offset = (fixed::from_int(x), fixed::from_int(y));
    let placement = if transformed {
        unsafe { scaled_placement(view, surface, offset) }
    } else {
        unsafe { plain_placement(&*view, surface, offset, is_main_surface) }
    };
    let view = unsafe { &*view };
    // SAFETY: winston doesn't touch the view's regions while drawing.
    let (visible, opaque) = unsafe { (view.visible_rects(), view.opaque_rects()) };
    let area = output.damaged().intersect_rect(&placement.dst()).intersect(visible);
    if area.is_empty() {
        return;
    }
    let image = buffer.image();
    let mut shadow = output.shadow_mut();
    let (ox, oy) = output.origin();
    match placement {
        Placement::Plain { offset: (bx, by), .. } => {
            let draw = |shadow: &mut _, region: &Region, op| {
                for r in region.rects() {
                    let src = Rect::new(r.x1 - bx, r.y1 - by, r.width(), r.height());
                    blit(shadow, (r.x1 - ox, r.y1 - oy), image, src, op);
                }
            };
            let mut blended = area;
            if alpha == 255 {
                let opaque = blended.intersect(opaque);
                draw(&mut shadow, &opaque, Op::Copy);
                blended = blended.subtract(opaque.rects());
            }
            draw(&mut shadow, &blended, Op::for_source(image.format(), alpha));
        }
        Placement::Scaled { dst, src } => {
            let op = Op::for_source(image.format(), alpha);
            let dst = dst.translate(-ox, -oy);
            for r in area.rects() {
                stretch_blit(&mut shadow, r.translate(-ox, -oy), dst, image, src, op);
            }
        }
    }
}

/// Where a surface's pixels go, in global coordinates.
enum Placement {
    /// 1:1: the surface covers `dst`; global `(x, y)` shows buffer pixel `(x, y) - offset`.
    Plain { dst: Rect, offset: (i32, i32) },
    /// Buffer rect `src` scaled to `dst`.
    Scaled { dst: Rect, src: Rect },
}

impl Placement {
    fn dst(&self) -> Rect {
        match self {
            Placement::Plain { dst, .. } | Placement::Scaled { dst, .. } => *dst,
        }
    }
}

/// Placement of an untransformed view's surface, `offset` from the view's position.
///
/// # Safety
/// `view` must be live.
unsafe fn plain_placement(
    view: &View,
    surface: &Surface,
    offset: (Fixed, Fixed),
    is_main_surface: bool,
) -> Placement {
    let x = offset.0 + view.vertices[0][0];
    let y = offset.1 + view.vertices[0][1];
    let (src_x, src_y) = (fixed::ceil(view.src_x), fixed::ceil(view.src_y));
    let mut width = surface.width - src_x;
    let mut height = surface.height - src_y;
    if is_main_surface {
        // SAFETY: a live view.
        let (src_width, src_height) = unsafe {
            (winston::wlxs_view_get_src_width(view), winston::wlxs_view_get_src_height(view))
        };
        width = width.min(fixed::floor(src_width));
        height = height.min(fixed::floor(src_height));
    }
    Placement::Plain {
        dst: Rect::new(fixed::trunc(x), fixed::trunc(y), width, height),
        offset: (fixed::trunc(x - view.src_x), fixed::trunc(y - view.src_y)),
    }
}

/// Placement of a transformed (scaled) view's surface, `offset` from the view's origin.
///
/// # Safety
/// `view` must be live and not referenced elsewhere: winston updates its transform.
unsafe fn scaled_placement(
    view: *mut View,
    surface: &Surface,
    offset: (Fixed, Fixed),
) -> Placement {
    // The surface's corners in view coordinates, cut to the view's source rect if it has one.
    let (mut x0, mut y0) = offset;
    let (mut x1, mut y1) =
        (x0 + fixed::from_int(surface.width), y0 + fixed::from_int(surface.height));
    let mut src = Rect::new(0, 0, surface.width, surface.height);
    // SAFETY: a live view, read before winston touches it again below.
    let (has_src_rect, src_x, src_y, src_width, src_height) = unsafe {
        let v = &*view;
        (v.has_src_rect != 0, v.src_x, v.src_y, v.src_width, v.src_height)
    };
    if has_src_rect {
        let (skip_x, skip_y) = ((src_x - x0).max(0), (src_y - y0).max(0));
        (x0, y0) = (x0.max(src_x), y0.max(src_y));
        (x1, y1) = (x1.min(src_x + src_width), y1.min(src_y + src_height));
        src = Rect::new(
            fixed::round(skip_x),
            fixed::round(skip_y),
            fixed::round(x1 - x0),
            fixed::round(y1 - y0),
        );
    }
    // SAFETY: a live view, not referenced during the calls.
    unsafe {
        winston::wlxs_view_transform_to_global(view, &mut x0, &mut y0);
        winston::wlxs_view_transform_to_global(view, &mut x1, &mut y1);
    }
    let dst =
        Rect::new(fixed::round(x0), fixed::round(y0), fixed::round(x1 - x0), fixed::round(y1 - y0));
    Placement::Scaled { dst, src }
}
