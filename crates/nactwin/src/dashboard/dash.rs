//! The surfaces behind everything: the windscreen's foot, the dark upper dash and the lighter,
//! grained lower dash that frames the centre console from below and on the passenger side.

use eframe::egui::{Rect, pos2};

use super::{
    CONSOLE_BOTTOM, CONSOLE_TOP, Canvas, Frame, VENTS_BOTTOM, paint, passenger_edge_x, theme,
};

/// Where the upper dash meets the windscreen.
const DASH_TOP: f32 = 150.0;

/// The lower dash starts just under the console's lower trim.
const LOWER_DASH_TOP: f32 = CONSOLE_BOTTOM - 2.0;
/// The passenger-side lower dash starts this far inside the console's slanted edge, so the
/// console covers the seam.
const PASSENGER_OVERLAP: f32 = 35.0;

pub(super) fn draw(f: &Frame, window: Rect) {
    let p = f.painter;
    let band = |top: f32, bottom: f32| {
        Rect::from_min_max(pos2(window.min.x, top), pos2(window.max.x, bottom))
    };
    let (dash_top, upper_bottom) = (f.pos(0.0, DASH_TOP).y, f.pos(0.0, VENTS_BOTTOM).y);
    // The window may be taller than the canvas: the windscreen and the lower dash continue.
    paint::vertical_gradient(
        p,
        band(window.top(), dash_top),
        theme::PIANO_BLACK_DEEP,
        theme::DASH_UPPER_LIT,
    );
    paint::vertical_gradient(
        p,
        band(dash_top, upper_bottom),
        theme::DASH_UPPER_LIT,
        theme::DASH_UPPER,
    );
    // Beside the console, towards the driver, the dark dash runs down to the lower dash.
    let lower_top = f.pos(0.0, LOWER_DASH_TOP).y;
    paint::vertical_gradient(
        p,
        band(upper_bottom, lower_top),
        theme::DASH_UPPER,
        theme::PIANO_BLACK_DEEP,
    );

    let edge = |y: f32| (passenger_edge_x(y) - PASSENGER_OVERLAP, y);
    let (top, bottom) = (edge(CONSOLE_TOP), edge(Canvas::SIZE.y));
    let passenger = [
        f.pos(top.0, top.1),
        pos2(window.max.x, f.pos(0.0, top.1).y),
        pos2(window.max.x, f.pos(0.0, bottom.1).y),
        f.pos(bottom.0, bottom.1),
    ];
    paint::gradient_polygon(p, &passenger, theme::DASH_LOWER, theme::DASH_LOWER_SHADE);
    let lower = band(lower_top, window.max.y);
    paint::vertical_gradient(p, lower, theme::DASH_LOWER, theme::DASH_LOWER_SHADE);
}
