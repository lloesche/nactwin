//! Drawing one surface of a view into an output's frame (ABI doc §3.3).
//!
//! winston walks its views bottom to top and calls [`draw_view`] for every surface with a
//! buffer on the output. Only the part inside the output's damage and the view's visible region
//! is drawn. Plain views are copied 1:1 (the opaque part without blending); transformed views
//! are scaled. The pixel geometry, including its fixed-point rounding, matches the original
//! plugin.

use core::ffi::c_int;

use blit::fixed::{self, Fixed};
use blit::{Image, Op, Rect, Region, blit, stretch_blit};

use crate::buffer::Buffer;
use crate::ffi::winston::{self, Surface, View, ViewSurface};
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
    // SAFETY: winston passes its live output, view and surface for the duration of the call;
    // the surface's buffer, if any, is one of ours and doesn't change while drawing.
    let (output, view, buffer) = unsafe {
        let view = ViewSurface::read(view, surface);
        let buffer = Buffer::from_raw(view.buffer);
        (Output::from_base(output), view, buffer)
    };
    if let Some(buffer) = buffer {
        draw(output, &view, buffer.image(), (x, y));
    }
}

/// Draws `image`, the buffer of the surface in `view`, at `(x, y)` from the view's position.
fn draw(output: &Output, view: &ViewSurface, image: &Image, (x, y): (i32, i32)) {
    let alpha = view.alpha.min(255) as i32;
    if alpha == 0 {
        return;
    }
    let offset = (fixed::from_int(x), fixed::from_int(y));
    let placement = if view.transformed {
        scaled_placement(view, offset)
    } else {
        plain_placement(view, offset)
    };
    let area = output.damaged().intersect_rect(&placement.dst()).intersect(view.visible);
    if area.is_empty() {
        return;
    }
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
                let opaque = blended.intersect(view.opaque);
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
fn plain_placement(view: &ViewSurface, offset: (Fixed, Fixed)) -> Placement {
    let x = offset.0 + view.position[0];
    let y = offset.1 + view.position[1];
    let (src_x, src_y) = (fixed::ceil(view.src_x), fixed::ceil(view.src_y));
    let (surface_width, surface_height) = view.surface_size;
    let mut width = surface_width - src_x;
    let mut height = surface_height - src_y;
    if view.is_main_surface {
        width = width.min(fixed::floor(view.src_size.0));
        height = height.min(fixed::floor(view.src_size.1));
    }
    Placement::Plain {
        dst: Rect::new(fixed::trunc(x), fixed::trunc(y), width, height),
        offset: (fixed::trunc(x - view.src_x), fixed::trunc(y - view.src_y)),
    }
}

/// Placement of a transformed (scaled) view's surface, `offset` from the view's origin.
fn scaled_placement(view: &ViewSurface, offset: (Fixed, Fixed)) -> Placement {
    // The surface's corners in view coordinates, cut to the view's source rect if it has one.
    let (surface_width, surface_height) = view.surface_size;
    let (mut x0, mut y0) = offset;
    let (mut x1, mut y1) =
        (x0 + fixed::from_int(surface_width), y0 + fixed::from_int(surface_height));
    let mut src = Rect::new(0, 0, surface_width, surface_height);
    if view.has_src_rect {
        let (src_x, src_y) = (view.src_x, view.src_y);
        let (skip_x, skip_y) = ((src_x - x0).max(0), (src_y - y0).max(0));
        (x0, y0) = (x0.max(src_x), y0.max(src_y));
        (x1, y1) = (x1.min(src_x + view.src_width), y1.min(src_y + view.src_height));
        src = Rect::new(
            fixed::round(skip_x),
            fixed::round(skip_y),
            fixed::round(x1 - x0),
            fixed::round(y1 - y0),
        );
    }
    let (x0, y0) = view.transform_to_global((x0, y0));
    let (x1, y1) = view.transform_to_global((x1, y1));
    let dst =
        Rect::new(fixed::round(x0), fixed::round(y0), fixed::round(x1 - x0), fixed::round(y1 - y0));
    Placement::Scaled { dst, src }
}
