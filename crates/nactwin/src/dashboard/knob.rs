//! The head unit's power/volume knob right of the console's keys: press the cap for on/off/mute,
//! turn the knurled ring for volume.

use eframe::egui::{Color32, Stroke, vec2};

use super::controls::ControlState;
use super::icons::{self, Icon};
use super::{AXIS, Frame, paint, theme};
use crate::events::{Key, PanelKey, Rotary};

const CENTER: (f32, f32) = (AXIS + 445.0, 584.0);
/// Radii: the knurled ring's outer edge, the chrome ring's outer edge, the cap.
const KNURL: f32 = 49.0;
const CHROME: f32 = 33.0;
const CAP: f32 = 28.0;
/// Ridges around the knurled ring, and how far one rotary step turns them.
const RIDGES: usize = 72;
const DEGREES_PER_STEP: f32 = 7.5;
/// The direction the knurled ring is lit from (degrees, clockwise from 3 o'clock): the driver's
/// side.
const LIGHT_FROM: f32 = 200.0;

pub(super) fn draw(f: &Frame, controls: &mut ControlState) {
    let p = f.painter;
    let (x, y) = CENTER;
    let center = f.pos(x, y);
    let ring = f.centered(x, y, 2.0 * KNURL, 2.0 * KNURL);
    let turned = controls.rotary(f.ui, ring, Rotary::VolumeKnob, f.len(1.0), f.input);
    let cap = f.centered(x, y, 2.0 * CAP, 2.0 * CAP);
    let look = controls.key(f.ui, cap, Key::Panel(PanelKey::Power), f.input);

    p.circle_filled(center + vec2(0.0, f.len(3.0)), f.len(KNURL + 3.0), theme::SHADOW_DEEP);
    let lit = |deg: f32, (dark, light): (Color32, Color32)| {
        let t = 0.5 + 0.5 * (deg - LIGHT_FROM).to_radians().cos();
        dark.lerp_to_gamma(light, t)
    };
    paint::ring(p, center, f.len(CHROME), f.len(KNURL), |deg| lit(deg, theme::KNURL));
    let turn = turned.position as f32 * DEGREES_PER_STEP;
    for k in 0..RIDGES {
        let deg = turn + k as f32 * 360.0 / RIDGES as f32;
        p.line_segment(
            [
                paint::point_on(center, f.len(CHROME + 4.0), deg),
                paint::point_on(center, f.len(KNURL - 1.5), deg),
            ],
            Stroke::new(f.len(1.3), lit(deg, theme::KNURL_RIDGE)),
        );
    }
    p.circle_stroke(center, f.len(KNURL - 0.5), Stroke::new(f.len(1.0), theme::KNURL_EDGE));

    paint::chrome_ring(p, center, f.len(CAP), f.len(CHROME));
    // A dished cap: lighter towards its lower edge.
    let (middle, rim) = theme::KNOB_CAP.get(look);
    paint::disc(p, center, f.len(CAP), middle, rim, vec2(0.0, 0.35));
    icons::draw(p, Icon::Power, center, f.len(17.0), theme::SYMBOL.get(look));
}
