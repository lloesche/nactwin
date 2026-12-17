//! The START/STOP button left of the console's keys: the ignition, a vehicle control. Switching
//! the ignition powers the head unit (see `Vehicle::apply`).

use eframe::egui::{Align2, vec2};

use super::controls::ControlState;
use super::{AXIS, Frame, paint, theme};
use crate::events::{Key, PanelKey};

const CENTER: (f32, f32) = (AXIS - 511.0, 672.0);
/// Radii: the chrome ring's outer and inner edge, the dark bevel inside it (the cap's edge).
const RING_OUTER: f32 = 48.0;
const RING_INNER: f32 = 41.0;
const CAP: f32 = 37.0;

pub(super) fn draw(f: &Frame, controls: &mut ControlState) {
    let p = f.painter;
    let (x, y) = CENTER;
    let center = f.pos(x, y);
    let hit = f.centered(x, y, 2.0 * RING_OUTER, 2.0 * RING_OUTER);
    let look = controls.key(f.ui, hit, Key::Panel(PanelKey::StartStop), f.input);

    p.circle_filled(center + vec2(0.0, f.len(2.0)), f.len(RING_OUTER + 3.0), theme::SHADOW_DEEP);
    paint::chrome_ring(p, center, f.len(RING_INNER), f.len(RING_OUTER));
    let (bevel_dark, bevel_light) = theme::BEVEL;
    paint::ring(p, center, f.len(CAP), f.len(RING_INNER), |deg| {
        paint::chrome_at(deg + 180.0, bevel_dark, bevel_light)
    });
    let (middle, rim) = theme::START_CAP.get(look);
    paint::disc(p, center, f.len(CAP), middle, rim, vec2(0.0, 0.25));

    for (text, dy, size) in [("START", -5.0, 16.0), ("STOP", 11.0, 9.5)] {
        let at = center + vec2(0.0, f.len(dy));
        paint::bold_text(p, at, Align2::CENTER_CENTER, text, f.len(size), theme::KEY_SYMBOL);
    }
}
