//! The centre console's piano-black face and its trim, and the capacitive keys printed on it
//! around the touchscreen (German left-hand-drive layout): demist keys under a fine printed
//! sweep, a key column on each side of the screen with stepped dividers. START/STOP, the knob
//! and the screen itself are parts of their own.

use eframe::egui::{Color32, Pos2, Rect, Stroke, epaint::PathShape, vec2};

use super::controls::{ControlState, KeyLook};
use super::icons::{self, Icon};
use super::{
    AXIS, CONSOLE_BOTTOM, CONSOLE_TOP, Canvas, Frame, PASSENGER_CORNER_X, PASSENGER_RUN, paint,
    passenger_edge_x, theme,
};
use crate::events::{Key, PanelKey};

/// Where the chrome strip bends down towards the driver; the slope of that bend (dx, dy).
const DRIVER_BEND_X: f32 = AXIS - 457.0;
const DRIVER_SLOPE: (f32, f32) = (-0.775, 0.632);
/// The face's far end, hidden under the steering wheel.
const DRIVER_END_X: f32 = AXIS - 665.0;
/// The radii of the face's rounded corners: the driver-side bend, the passenger side's top and
/// bottom, and the satin trim's bend into the lower trim.
const DRIVER_BEND_RADIUS: f32 = 70.0;
const PASSENGER_TOP_RADIUS: f32 = 40.0;
const PASSENGER_BOTTOM_RADIUS: f32 = 30.0;
const SATIN_BEND_RADIUS: f32 = 34.0;
/// Widths of the chrome strip, the passenger-side satin trim and the lower trim.
const CHROME_WIDTH: f32 = 7.0;
const SATIN_WIDTH: f32 = 17.0;
const LOWER_TRIM_WIDTH: f32 = 5.0;
/// How far the chrome strip runs on beyond the face's end, under the wheel.
const CHROME_OVERRUN: f32 = 120.0;

/// The fine printed line that sweeps over the demist keys: its start, the corner its bend is
/// drawn towards, where the bend ends, its end.
const SWEEP: [(f32, f32); 4] =
    [(AXIS - 495.0, 590.0), (AXIS - 457.0, 546.0), (AXIS - 417.0, 546.0), (AXIS - 339.0, 546.0)];

/// The key rows beside the screen: top and bottom (a divider runs under each).
const ROWS: [(f32, f32); 3] = [(550.0, 614.0), (614.0, 679.0), (679.0, 744.0)];
/// How far above its divider a key's symbol sits.
const SYMBOL_RISE: f32 = 33.0;

/// A key column: its span, where its divider steps from thick (outer) to thin (towards the
/// screen), where its symbols sit, and its keys top to bottom with their symbol sizes.
struct Column {
    span: (f32, f32),
    step: f32,
    symbol_x: f32,
    keys: [(PanelKey, Icon, f32); 3],
}

const LEFT_COLUMN: Column = Column {
    span: (AXIS - 339.0, AXIS - 253.0),
    step: AXIS - 284.0,
    symbol_x: AXIS - 314.0,
    keys: [
        (PanelKey::Climate, Icon::Climate, 30.0),
        (PanelKey::Navigation, Icon::Navigation, 26.0),
        (PanelKey::Media, Icon::Media, 23.0),
    ],
};

const RIGHT_COLUMN: Column = Column {
    span: (AXIS + 343.0, AXIS + 255.0),
    step: AXIS + 287.0,
    symbol_x: AXIS + 315.0,
    keys: [
        (PanelKey::Phone, Icon::Phone, 25.0),
        (PanelKey::Apps, Icon::Apps, 21.0),
        (PanelKey::VehicleSettings, Icon::Vehicle, 27.0),
    ],
};

/// The demist keys left of the climate key: key, symbol, centre x (they share the top row).
const DEMIST_KEYS: [(PanelKey, Icon, f32); 2] = [
    (PanelKey::DemistFront, Icon::DemistFront, AXIS - 448.0),
    (PanelKey::DemistRear, Icon::DemistRear, AXIS - 381.0),
];
const DEMIST_SIZE: (f32, f32) = (62.0, 56.0);

pub(super) fn draw(f: &Frame, controls: &mut ControlState) {
    draw_face(f);
    draw_chrome_strip(f);
    draw_satin_trim(f);
    draw_sweep(f);
    for column in [&LEFT_COLUMN, &RIGHT_COLUMN] {
        draw_column(f, controls, column);
    }
    let symbol_y = ROWS[0].1 - SYMBOL_RISE;
    for (key, icon, x) in DEMIST_KEYS {
        let (w, h) = DEMIST_SIZE;
        let rect = f.centered(x, symbol_y, w, h);
        let look = controls.key(f.ui, rect, Key::Panel(key), f.input);
        draw_symbol(f, rect.center(), icon, 30.0, look);
    }
}

/// The face's outline, its corners before rounding: the end under the wheel, the bend towards
/// the driver, the passenger side's top and bottom.
struct Outline {
    driver_end: (f32, f32),
    driver_bend: (f32, f32),
    passenger_top: (f32, f32),
    passenger_bottom: (f32, f32),
}

fn outline() -> Outline {
    let (dx, dy) = DRIVER_SLOPE;
    let rise = (DRIVER_BEND_X - DRIVER_END_X) / -dx * dy;
    Outline {
        driver_end: (DRIVER_END_X, CONSOLE_TOP + rise),
        driver_bend: (DRIVER_BEND_X, CONSOLE_TOP),
        passenger_top: (PASSENGER_CORNER_X, CONSOLE_TOP),
        passenger_bottom: (passenger_edge_x(CONSOLE_BOTTOM), CONSOLE_BOTTOM),
    }
}

/// A rounded corner at `corner` between the edges towards `from` and `to` (design points).
fn fillet(
    f: &Frame,
    from: (f32, f32),
    corner: (f32, f32),
    to: (f32, f32),
    radius: f32,
) -> Vec<Pos2> {
    let [from, corner, to] = [from, corner, to].map(|(x, y)| f.pos(x, y));
    paint::fillet(from, corner, to, f.len(radius), paint::FILLET_STEPS)
}
fn draw_face(f: &Frame) {
    let o = outline();
    let bottom_left = (DRIVER_END_X, CONSOLE_BOTTOM);
    let mut face = f.points(&[bottom_left, o.driver_end]);
    face.extend(fillet(f, o.driver_end, o.driver_bend, o.passenger_top, DRIVER_BEND_RADIUS));
    face.extend(fillet(
        f,
        o.driver_bend,
        o.passenger_top,
        o.passenger_bottom,
        PASSENGER_TOP_RADIUS,
    ));
    face.extend(fillet(
        f,
        o.passenger_top,
        o.passenger_bottom,
        bottom_left,
        PASSENGER_BOTTOM_RADIUS,
    ));
    paint::gradient_polygon(f.painter, &face, theme::PIANO_BLACK, theme::PIANO_BLACK_DEEP);

    // A broad, soft reflection across the gloss.
    let sheen = f.points(&[
        (DRIVER_BEND_X + 40.0, CONSOLE_TOP + 4.0),
        (DRIVER_BEND_X + 260.0, CONSOLE_TOP + 4.0),
        (DRIVER_BEND_X + 120.0, CONSOLE_BOTTOM - 4.0),
        (DRIVER_BEND_X - 60.0, CONSOLE_BOTTOM - 4.0),
    ]);
    paint::gradient_polygon(f.painter, &sheen, theme::SHEEN, Color32::TRANSPARENT);
}

/// The chrome strip across the dash, along the face's top edge and down its bend towards the
/// driver.
fn draw_chrome_strip(f: &Frame) {
    let p = f.painter;
    let o = outline();
    let (dx, dy) = DRIVER_SLOPE;
    let far = (o.driver_end.0 + dx * CHROME_OVERRUN, o.driver_end.1 + dy * CHROME_OVERRUN);
    let mut chrome = f.points(&[far]);
    chrome.extend(fillet(f, far, o.driver_bend, o.passenger_top, DRIVER_BEND_RADIUS));
    chrome.push(f.pos(Canvas::SIZE.x, CONSOLE_TOP));
    let shadow = paint::translated(&chrome, vec2(0.0, f.len(CHROME_WIDTH * 0.7)));
    let shadow_stroke = Stroke::new(f.len(CHROME_WIDTH), theme::SHADOW);
    p.add(PathShape::line(shadow, shadow_stroke));
    paint::chrome_strip(p, chrome, f.len(CHROME_WIDTH));
}

/// The satin trim outside the face's slanted passenger-side edge, from the chrome strip down
/// and round into the thin lower trim.
fn draw_satin_trim(f: &Frame) {
    let p = f.painter;
    let o = outline();
    // Offset outwards, so the trim's inner edge follows the face's edge.
    let length = PASSENGER_RUN.hypot(1.0);
    let (nx, ny) = (1.0 / length, -PASSENGER_RUN / length);
    let shift = |(x, y): (f32, f32)| (x + nx * SATIN_WIDTH / 2.0, y + ny * SATIN_WIDTH / 2.0);
    let top = shift((o.passenger_top.0 + PASSENGER_RUN * 2.0, CONSOLE_TOP + 2.0));
    let corner = shift(o.passenger_bottom);
    let along_bottom = (corner.0 - 2.0 * SATIN_BEND_RADIUS, corner.1);

    let mut satin = f.points(&[top]);
    satin.extend(fillet(f, top, corner, along_bottom, SATIN_BEND_RADIUS));
    p.add(PathShape::line(satin.clone(), Stroke::new(f.len(SATIN_WIDTH), theme::SATIN_DARK)));
    p.add(PathShape::line(satin, Stroke::new(f.len(SATIN_WIDTH - 5.0), theme::SATIN)));

    let lower = [f.pos(corner.0 - SATIN_BEND_RADIUS, corner.1), f.pos(DRIVER_END_X, corner.1)];
    p.line_segment(lower, Stroke::new(f.len(LOWER_TRIM_WIDTH), theme::SATIN_DARK));
    let highlight = lower.map(|q| q - vec2(0.0, f.len(1.0)));
    p.line_segment(highlight, Stroke::new(f.len(1.5), theme::SATIN));
}

/// The printed line over the demist keys.
fn draw_sweep(f: &Frame) {
    let [start, corner, bend_end, end] = SWEEP.map(|(x, y)| f.pos(x, y));
    let mut line = paint::bezier(start, corner, bend_end, 12);
    line.push(end);
    f.painter.add(PathShape::line(line, Stroke::new(f.len(1.6), theme::KEY_SYMBOL_DIM)));
}

fn draw_column(f: &Frame, controls: &mut ControlState, column: &Column) {
    let (outer, inner) = column.span;
    for ((key, icon, size), (top, bottom)) in column.keys.into_iter().zip(ROWS) {
        let rect = Rect::from_two_pos(f.pos(outer, top), f.pos(inner, bottom));
        let look = controls.key(f.ui, rect, Key::Panel(key), f.input);
        draw_symbol(f, f.pos(column.symbol_x, bottom - SYMBOL_RISE), icon, size, look);
        draw_divider(f, column, bottom);
    }
}

/// A divider: a printed line, a little heavier on its outer part.
fn draw_divider(f: &Frame, column: &Column, y: f32) {
    let p = f.painter;
    let (outer, inner) = column.span;
    p.line_segment(
        [f.pos(outer, y - 0.4), f.pos(column.step, y - 0.4)],
        Stroke::new(f.len(2.6), theme::DIVIDER_HEAVY),
    );
    p.line_segment(
        [f.pos(column.step, y), f.pos(inner, y)],
        Stroke::new(f.len(1.5), theme::DIVIDER_LIGHT),
    );
}

/// A key's printed symbol; while the key is touched, a soft glow and a lit symbol.
fn draw_symbol(f: &Frame, center: Pos2, icon: Icon, size: f32, look: KeyLook) {
    let p = f.painter;
    p.circle_filled(center, f.len(size * 0.9), theme::TOUCH_GLOW.get(look));
    icons::draw(p, icon, center, f.len(size), theme::SYMBOL.get(look));
}
