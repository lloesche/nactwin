//! The central air vents under the cluster: a chrome eyebrow around the upper slots, the louvred
//! outlets with their adjuster tabs, the shut-off thumbwheels at either end, and the hazard
//! switch between the outlets (a vehicle control, not the head unit's).

use eframe::egui::{Rect, Shape, Stroke, StrokeKind, epaint::PathShape, vec2};

use super::controls::ControlState;
use super::{AXIS, CentredBox, Frame, VENTS_BOTTOM, VENTS_TOP, Vehicle, paint, theme};
use crate::events::{Key, PanelKey};

/// An opening on each side of the axis, mirrored: its inner and outer distance from the axis,
/// its top and bottom.
#[derive(Clone, Copy)]
struct Opening {
    inner: f32,
    outer: f32,
    top: f32,
    bottom: f32,
}

impl Opening {
    fn rect(self, f: &Frame, side: f32) -> Rect {
        let (a, b) = (AXIS + side * self.inner, AXIS + side * self.outer);
        f.rect(a.min(b), self.top, (b - a).abs(), self.bottom - self.top)
    }
}

/// Half the vent band's width.
const BAND_HALF_WIDTH: f32 = 515.0;
/// The chrome eyebrow: half its width, its top and bottom.
const EYEBROW: (f32, f32, f32) = (501.0, VENTS_TOP + 2.0, 395.0);
/// The upper slots in the eyebrow and the louvred outlets below.
const SLOTS: Opening = Opening { inner: 52.0, outer: 432.0, top: 354.0, bottom: 386.0 };
const OUTLETS: Opening = Opening { inner: 52.0, outer: 413.0, top: 402.0, bottom: 460.0 };
/// The outlets' horizontal blades: centre height and thickness.
const BLADES: [(f32, f32); 2] = [(420.0, 5.0), (448.0, 3.5)];
/// The right outlet's adjuster tab and the right shut-off thumbwheel (mirrored on the left).
const TAB: CentredBox = CentredBox::new(AXIS + 240.0, 420.0, 116.0, 19.0);
const THUMBWHEEL: CentredBox = CentredBox::new(AXIS + 467.0, 439.0, 72.0, 24.0);
const HAZARD: CentredBox = CentredBox::new(AXIS, 436.0, 80.0, 46.0);

pub(super) fn draw(f: &Frame, controls: &mut ControlState, vehicle: &Vehicle) {
    let p = f.painter;
    let half = BAND_HALF_WIDTH;
    let band = f.rect(AXIS - half, VENTS_TOP, 2.0 * half, VENTS_BOTTOM - VENTS_TOP);
    p.rect_filled(band, f.len(20.0), theme::VENT_FRAME);
    // Below the outlets the band darkens into the dash.
    let below = OUTLETS.bottom + 1.0;
    let lower = f.rect(AXIS - half, below, 2.0 * half, VENTS_BOTTOM - below);
    paint::vertical_gradient(p, lower, theme::VENT_FOOT, theme::DASH_UPPER);

    draw_eyebrow(f);
    for side in [-1.0, 1.0] {
        draw_outlet(f, side);
        draw_thumbwheel(f, side);
    }
    draw_hazard(f, controls, vehicle);
}

/// A box on the right, mirrored to `side`.
fn mirrored(b: CentredBox, side: f32) -> CentredBox {
    CentredBox { cx: AXIS + side * (b.cx - AXIS), ..b }
}

/// The chrome loop around the upper slots, rounded at both ends, with a dark centre piece.
fn draw_eyebrow(f: &Frame) {
    let p = f.painter;
    let (half, top, bottom) = EYEBROW;
    let outer = f.rect(AXIS - half, top, 2.0 * half, bottom - top);
    let shape = paint::rounded_rect_points(outer, f.len(24.0));
    paint::gradient_polygon(p, &shape, theme::CHROME_MID, theme::SATIN_DARK);
    paint::outline(p, &shape, Stroke::new(f.len(1.0), theme::SATIN_DARK));
    // The top edge, rounded over, catches the light.
    p.line_segment(
        [f.pos(AXIS - half + 22.0, top + 2.0), f.pos(AXIS + half - 22.0, top + 2.0)],
        Stroke::new(f.len(3.0), theme::CHROME_LIGHT),
    );
    for side in [-1.0, 1.0] {
        let slot = SLOTS.rect(f, side);
        p.rect_filled(slot, f.len(12.0), theme::VENT_DEPTH);
        // The slot's lower lip catches light.
        let lip = vec2(f.len(10.0), 0.0);
        p.line_segment(
            [slot.left_bottom() + lip, slot.right_bottom() - lip],
            Stroke::new(f.len(1.0), theme::VENT_LIP),
        );
    }
    // The lower rail: a bright line along the eyebrow's foot.
    p.line_segment(
        [f.pos(AXIS - half + 20.0, bottom - 3.0), f.pos(AXIS + half - 20.0, bottom - 3.0)],
        Stroke::new(f.len(2.0), theme::CHROME_LIGHT),
    );
    // The centre piece between the slots, set into the chrome.
    let (inner, slot_top, slot_bottom) = (SLOTS.inner, SLOTS.top, SLOTS.bottom);
    let centre = f.points(&[
        (AXIS - inner + 14.0, slot_top + 8.0),
        (AXIS + inner - 14.0, slot_top + 8.0),
        (AXIS + inner - 4.0, slot_bottom + 4.0),
        (AXIS - inner + 4.0, slot_bottom + 4.0),
    ]);
    paint::gradient_polygon(p, &centre, theme::VENT_CENTRE.0, theme::VENT_CENTRE.1);
}

/// One louvred outlet: a deep opening with vertical vanes, horizontal blades and the tab.
fn draw_outlet(f: &Frame, side: f32) {
    let p = f.painter;
    let opening = OUTLETS.rect(f, side);
    p.rect_filled(opening.expand(f.len(2.0)), f.len(7.0), theme::VENT_RIM);
    p.rect_filled(opening, f.len(6.0), theme::VENT_DEPTH);
    let vane = Stroke::new(f.len(1.5), theme::VENT_VANE);
    let pitch = f.len(42.0);
    let mut x = opening.left() + pitch / 2.0;
    while x < opening.right() {
        p.line_segment([(x, opening.top()).into(), (x, opening.bottom()).into()], vane);
        x += pitch;
    }
    for (y, height) in BLADES {
        let blade = Rect::from_x_y_ranges(
            opening.x_range(),
            f.pos(0.0, y - height / 2.0).y..=f.pos(0.0, y + height / 2.0).y,
        );
        paint::vertical_gradient(p, blade, theme::VENT_BLADE.0, theme::VENT_BLADE.1);
    }

    let tab = f.boxed(mirrored(TAB, side));
    let radius = f.len(9.0);
    p.rect_filled(tab.translate(vec2(0.0, f.len(2.0))), radius, theme::SHADOW);
    p.rect_filled(tab, radius, theme::VENT_TAB);
    p.rect_stroke(tab, radius, Stroke::new(f.len(1.5), theme::CHROME_MID), StrokeKind::Inside);
    let grip = tab.shrink2(vec2(f.len(14.0), f.len(7.5)));
    paint::vertical_gradient(p, grip, theme::CHROME_LIGHT, theme::SATIN_DARK);
}

/// A shut-off thumbwheel: a knurled, rounded block with its open/closed marks.
fn draw_thumbwheel(f: &Frame, side: f32) {
    let p = f.painter;
    let wheel = f.boxed(mirrored(THUMBWHEEL, side));
    p.rect_filled(wheel.expand(f.len(3.0)), f.len(9.0), theme::THUMBWHEEL_RECESS);
    let (top, bottom) = theme::THUMBWHEEL;
    paint::vertical_gradient(p, wheel.shrink(f.len(1.0)), top, bottom);
    // Knurling: a fine dot grid.
    for row in 0..4 {
        for col in 0..14 {
            let at = wheel.left_top()
                + vec2(f.len(6.0 + col as f32 * 4.6), f.len(5.0 + row as f32 * 4.6));
            p.circle_filled(at, f.len(0.9), theme::THUMBWHEEL_KNURL);
        }
    }
    for k in [-1.0, 0.0, 1.0] {
        let mark = Rect::from_center_size(
            wheel.center() + vec2(f.len(k * 20.0), f.len(1.0)),
            vec2(f.len(13.0), f.len(3.5)),
        );
        p.rect_filled(mark, f.len(1.0), theme::THUMBWHEEL_MARK);
    }
}

/// The hazard switch: a satin grey key with the red warning triangle, which blinks with the
/// hazard lights.
fn draw_hazard(f: &Frame, controls: &mut ControlState, vehicle: &Vehicle) {
    let p = f.painter;
    let rect = f.boxed(HAZARD);
    let look = controls.key(f.ui, rect, Key::Panel(PanelKey::Hazard), f.input);
    p.rect_filled(rect.expand(f.len(3.0)), f.len(5.0), theme::HAZARD_RECESS);
    let (top, bottom) = theme::HAZARD_KEY.get(look);
    paint::vertical_gradient(p, rect, top, bottom);

    let lit = vehicle.hazard && f.blink();
    let (red, white) = if lit {
        (theme::HAZARD_LIT, theme::HAZARD_WHITE_LIT)
    } else {
        (theme::HAZARD_RED, theme::HAZARD_WHITE)
    };
    let c = rect.center() + vec2(0.0, f.len(1.5));
    let triangle = |size: f32| -> Vec<_> {
        (0..3).map(|k| paint::point_on(c, f.len(size), -90.0 + 120.0 * k as f32)).collect()
    };
    p.add(Shape::convex_polygon(triangle(19.0), red, Stroke::NONE));
    // The inner, concentric triangles: white, red, white.
    p.add(PathShape::closed_line(triangle(11.5), Stroke::new(f.len(2.2), white)));
    p.add(PathShape::closed_line(triangle(5.5), Stroke::new(f.len(1.6), white)));
    if lit {
        p.circle_filled(c, f.len(30.0), theme::HAZARD_GLOW);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirroring_keeps_the_size_and_flips_around_the_axis() {
        let left = mirrored(TAB, -1.0);
        assert_eq!(left.cx, AXIS - 240.0);
        assert_eq!((left.cy, left.w, left.h), (TAB.cy, TAB.w, TAB.h));
        assert_eq!(mirrored(TAB, 1.0), TAB);
    }
}
