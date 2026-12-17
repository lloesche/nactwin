//! The steering wheel: the leather rim with its stitched inner edge and its joints, the leather
//! side spokes, the satin trim along the rim's lower inside, the airbag cover with a neutral
//! emblem, and on each side an upper and a lower control pod (see `docs/dashboard.md` for which
//! unit owns which control). Its shapes, traced from a photo, are in [`geometry`]; this draws
//! them.

mod geometry;

use eframe::egui::{Align2, Color32, Pos2, Rect, Shape, Stroke, pos2, vec2};

use self::geometry::{
    AIRBAG_LABEL, EMBLEM, EMBLEM_RADII, HUB, KEYS, LEFT_PRINT, LOWER_HOUSING, LOWER_SPOKE, Outline,
    RIM_INNER, RIM_JOINTS, RIM_OPEN, RIM_OUTER, ROCKER, ROCKER_HITS, ROCKER_SYMBOLS, ROLLERS,
    SATIN, SATIN_FACE, STRIPS, UPPER_HOUSING, UPPER_SPOKE, polar, rim_degrees, rim_radius,
};
use super::controls::{ControlState, KeyLook, RotaryLook};
use super::icons::{self, Icon};
use super::{Frame, paint, theme};
use crate::events::{Key, Rotary, WheelButton};

/// The wheel's centre on the canvas, and design units per wheel unit.
const CENTER: (f32, f32) = (240.0, 690.0);
const SCALE: f32 = 0.441;

/// The rim's light from above, and how sharply it falls off round the rim (higher, the more it
/// gathers at the top); the shine along its rounded top: half its width.
const RIM_LIGHT_FALLOFF: f32 = 1.5;
const RIM_SHINE: f32 = 14.0;
/// The width of the rim's edge lines and joints.
const RIM_LINE: f32 = 2.0;
/// The stitching: how far in from the inner edge, the stitch length and pitch (degrees), the
/// thread's width.
const STITCH_INSET: f32 = 7.0;
const STITCH_LENGTH: f32 = 0.55;
const STITCH_PITCH: f32 = 1.1;
const STITCH_WIDTH: f32 = 1.6;
/// The wheel's shadow on the dash: how far it drops and how much wider than the rim it spreads.
const RIM_SHADOW_DROP: f32 = 20.0;
const RIM_SHADOW_SPREAD: f32 = 18.0;

/// The dark gap round the cover, its shadow's drop, the emblem's two rings (width, colour:
/// a dark rim with a bright core) and the lettering's size.
const HUB_GAP: f32 = 3.5;
const HUB_SHADOW_DROP: f32 = 6.0;
const EMBLEM_RINGS: [(f32, Color32); 2] = [(7.0, theme::CHROME_DARK), (3.5, theme::CHROME_LIGHT)];
const AIRBAG_LABEL_SIZE: f32 = 13.0;

/// The pod housings' rounded corners, their edge line, their shadow's drop.
const HOUSING_CORNER: f32 = 4.0;
const HOUSING_EDGE: f32 = 1.5;
const HOUSING_SHADOW_DROP: f32 = 3.0;

/// The keys' rounded corners, the dark gap round each, and the light its edge catches.
const KEY_CORNER: f32 = 3.0;
const KEY_GAP: f32 = 3.0;
const KEY_EDGE: f32 = 0.7;
/// The width of the bright strips beside the rocker.
const STRIP_WIDTH: f32 = 3.5;
/// The rollers: their recess's rounded corners; the ridges' pitch, how far they stop short of
/// the roller's ends, their width.
const ROLLER_RECESS_CORNER: f32 = 4.0;
const ROLLER_RIDGE_PITCH: f32 = 5.0;
const ROLLER_RIDGE_INSET: f32 = 2.0;
const ROLLER_RIDGE_WIDTH: f32 = 1.4;

/// What a key shows, and how large (wheel units).
#[derive(Clone, Copy)]
enum Face {
    Icon(Icon, f32),
    Label(&'static str),
}

/// The size of the lettering on keys, and of the small print beside them.
const KEY_LABEL_SIZE: f32 = 9.0;
const PRINT_SIZE: f32 = 7.0;

/// One side's controls: the rocker's upper and lower end, the keys in the order of `KEYS`, the
/// upper and lower roller, and what is printed beside them (text, centre).
struct Side {
    mirror: f32,
    rocker: [(WheelButton, Face); 2],
    keys: [(WheelButton, Face); 4],
    rollers: [Rotary; 2],
    print: &'static [(&'static str, (f32, f32))],
}

/// Left: speed limiter / cruise control above, driver assistance and the cluster below.
const LEFT: Side = Side {
    mirror: 1.0,
    rocker: [
        (WheelButton::CruisePlus, Face::Icon(Icon::Plus, 15.0)),
        (WheelButton::CruiseMinus, Face::Icon(Icon::Minus, 15.0)),
    ],
    keys: [
        (WheelButton::CruisePause, Face::Icon(Icon::Pause, 14.0)),
        (WheelButton::CruiseMemory, Face::Label("MEM")),
        (WheelButton::DriverAssist, Face::Icon(Icon::DriverAssist, 20.0)),
        (WheelButton::Display, Face::Icon(Icon::Brightness, 16.0)),
    ],
    rollers: [Rotary::LimitCruise, Rotary::Mode],
    print: LEFT_PRINT,
};

/// Right: voice, volume and LIST above, source, scroll and phone below.
const RIGHT: Side = Side {
    mirror: -1.0,
    rocker: [
        (WheelButton::VolumeUp, Face::Icon(Icon::Plus, 15.0)),
        (WheelButton::VolumeDown, Face::Icon(Icon::Minus, 15.0)),
    ],
    keys: [
        (WheelButton::Voice, Face::Icon(Icon::Voice, 18.0)),
        (WheelButton::List, Face::Label("LIST")),
        (WheelButton::Source, Face::Label("SRC")),
        (WheelButton::Call, Face::Icon(Icon::Phone, 17.0)),
    ],
    rollers: [Rotary::Volume, Rotary::Scroll],
    print: &[],
};

pub(super) fn draw(f: &Frame, controls: &mut ControlState) {
    let wheel = Wheel { f };
    wheel.shadow();
    for side in [&LEFT, &RIGHT] {
        wheel.spokes(side.mirror);
    }
    wheel.rim();
    for side in [&LEFT, &RIGHT] {
        wheel.satin(side.mirror);
        wheel.housings(side.mirror);
    }
    wheel.hub();
    for side in [&LEFT, &RIGHT] {
        wheel.controls(controls, side);
    }
}

/// Draws in wheel units.
struct Wheel<'a, 'f> {
    f: &'a Frame<'f>,
}

impl Wheel<'_, '_> {
    fn at(&self, (x, y): (f32, f32)) -> Pos2 {
        self.f.pos(CENTER.0 + x * SCALE, CENTER.1 + y * SCALE)
    }

    /// A length in wheel units, on screen.
    fn units(&self, v: f32) -> f32 {
        self.f.len(v * SCALE)
    }

    /// Left-side points, mirrored to the side `mirror` (1 left, -1 right). Mirrored outlines
    /// are reversed to keep their winding.
    fn points(&self, points: &[(f32, f32)], mirror: f32) -> Vec<Pos2> {
        let mut out: Vec<Pos2> = points.iter().map(|&(x, y)| self.at((mirror * x, y))).collect();
        if mirror < 0.0 {
            out.reverse();
        }
        out
    }

    fn rect(&self, r: Rect, mirror: f32) -> Rect {
        Rect::from_two_pos(
            self.at((mirror * r.min.x, r.min.y)),
            self.at((mirror * r.max.x, r.max.y)),
        )
    }

    /// A raised surface: its shadow `drop` wheel units below it, its body shaded top to bottom,
    /// its edge. `shading` is ((top, bottom), shadow, edge).
    fn raised(
        &self,
        outline: &[Pos2],
        drop: f32,
        ((top, bottom), shadow, edge): ((Color32, Color32), Color32, Color32),
        edge_width: f32,
    ) {
        let p = self.f.painter;
        let below = paint::translated(outline, vec2(0.0, self.units(drop)));
        paint::fill_polygon(p, &below, shadow);
        paint::gradient_polygon(p, outline, top, bottom);
        paint::outline(p, outline, Stroke::new(self.units(edge_width), edge));
    }

    /// Points along the rim at the radii `radius(deg)`, at the angles `degrees`.
    fn rim_line(&self, degrees: &[f32], radius: impl Fn(f32) -> f32) -> Vec<Pos2> {
        degrees.iter().map(|&deg| self.at(polar(radius(deg), deg))).collect()
    }

    fn shadow(&self) {
        let drop = vec2(0.0, self.units(RIM_SHADOW_DROP));
        let full = rim_degrees((0.0, 360.0));
        let inner = paint::translated(&self.rim_line(&full, |d| rim_radius(&RIM_INNER, d)), drop);
        let outer = paint::translated(
            &self.rim_line(&full, |d| rim_radius(&RIM_OUTER, d) + RIM_SHADOW_SPREAD),
            drop,
        );
        paint::band(self.f.painter, &inner, &outer, |_| (theme::RIM_SHADOW, theme::RIM_SHADOW));
    }

    /// A side's leather spoke and the body below its gap.
    fn spokes(&self, mirror: f32) {
        for body in [UPPER_SPOKE, LOWER_SPOKE] {
            let body = self.points(body, mirror);
            paint::gradient_polygon(self.f.painter, &body, theme::SPOKE, theme::SPOKE_SHADE);
        }
    }

    /// The leather rim, lit from above, with its joints, and its inner edge stitched along the
    /// openings.
    fn rim(&self) {
        let p = self.f.painter;
        let full = rim_degrees((0.0, 360.0));
        let outer_r = |deg| rim_radius(&RIM_OUTER, deg);
        let inner_r = |deg| rim_radius(&RIM_INNER, deg);
        // Lit from above: brightest at 12 o'clock.
        let lit =
            |k: usize| (0.5 + 0.5 * (full[k] - 270.0).to_radians().cos()).powf(RIM_LIGHT_FALLOFF);
        let leather = |k| theme::LEATHER_SHADE.lerp_to_gamma(theme::LEATHER, lit(k));
        let shine = |k| theme::LEATHER.lerp_to_gamma(theme::LEATHER_LIT, lit(k));
        let (inner, outer) = (self.rim_line(&full, inner_r), self.rim_line(&full, outer_r));
        paint::band(p, &inner, &outer, |k| (leather(k), leather(k)));
        // The rim's rounded top: light along its middle, fading out to either side.
        let middle = |deg| (inner_r(deg) + outer_r(deg)) / 2.0;
        let line = |offset: f32| self.rim_line(&full, |d| middle(d) + offset);
        paint::band(p, &line(-RIM_SHINE), &line(0.0), |k| (leather(k), shine(k)));
        paint::band(p, &line(0.0), &line(RIM_SHINE), |k| (shine(k), leather(k)));

        p.add(Shape::closed_line(outer, Stroke::new(self.units(RIM_LINE), theme::RIM_OUTER_EDGE)));
        let joint = Stroke::new(self.units(RIM_LINE), theme::RIM_JOINT);
        for (on_inner, on_outer) in RIM_JOINTS {
            for (i, o) in [(on_inner, on_outer), (180.0 - on_inner, 180.0 - on_outer)] {
                p.line_segment(
                    [self.at(polar(inner_r(i), i)), self.at(polar(outer_r(o), o))],
                    joint,
                );
            }
        }
        let edge = Stroke::new(self.units(RIM_LINE), theme::RIM_INNER_EDGE);
        let stitch = Stroke::new(self.units(STITCH_WIDTH), theme::STITCH);
        let stitched = |deg| inner_r(deg) + STITCH_INSET;
        for span in RIM_OPEN {
            p.add(Shape::line(self.rim_line(&rim_degrees(span), inner_r), edge));
            let mut deg = span.0 + STITCH_PITCH / 2.0;
            while deg < span.1 - STITCH_PITCH / 2.0 {
                let end = deg + STITCH_LENGTH;
                p.line_segment(
                    [self.at(polar(stitched(deg), deg)), self.at(polar(stitched(end), end))],
                    stitch,
                );
                deg += STITCH_PITCH;
            }
        }
    }

    /// A side's satin trim: the piece in the shade of its inside, then its bright face.
    fn satin(&self, mirror: f32) {
        let p = self.f.painter;
        paint::fill_polygon(p, &self.points(SATIN, mirror), theme::SATIN_DARK);
        paint::gradient_polygon(
            p,
            &self.points(SATIN_FACE, mirror),
            theme::SATIN_LIGHT,
            theme::SATIN,
        );
    }

    /// A side's pod housings.
    fn housings(&self, mirror: f32) {
        for housing in [UPPER_HOUSING, LOWER_HOUSING] {
            let outline =
                paint::rounded_polygon(&self.points(housing, mirror), self.units(HOUSING_CORNER));
            let shading = (theme::BEZEL, theme::SHADOW, theme::BEZEL_EDGE);
            self.raised(&outline, HOUSING_SHADOW_DROP, shading, HOUSING_EDGE);
        }
    }

    /// The fixed airbag cover with a neutral emblem.
    fn hub(&self) {
        let p = self.f.painter;
        // The left half as given, then the right half mirrored (`points` reverses it, so the
        // outline runs on), without the centre points twice.
        let mut cover = self.points(HUB, 1.0);
        cover.extend(self.points(&HUB[1..HUB.len() - 1], -1.0));
        let shading = (theme::HUB, theme::SHADOW_LIGHT, theme::WHEEL_GAP);
        self.raised(&cover, HUB_SHADOW_DROP, shading, HUB_GAP);

        let emblem = self.at(EMBLEM);
        for (width, color) in EMBLEM_RINGS {
            p.add(Shape::ellipse_stroke(
                emblem,
                vec2(self.units(EMBLEM_RADII.0), self.units(EMBLEM_RADII.1)),
                Stroke::new(self.units(width), color),
            ));
        }
        paint::text(
            p,
            self.at(AIRBAG_LABEL),
            Align2::CENTER_CENTER,
            "AIRBAG",
            self.units(AIRBAG_LABEL_SIZE),
            theme::HUB_LETTERING,
        );
    }

    /// One side's controls: the rocker, the keys, the strips beside the rocker, the rollers
    /// and the print.
    fn controls(&self, controls: &mut ControlState, side: &Side) {
        let (p, mirror) = (self.f.painter, side.mirror);
        let mut press = |hit: Rect, button| {
            controls.key(self.f.ui, self.rect(hit, mirror), Key::Wheel(button), self.f.input)
        };
        let [up, down] = side.rocker;
        let looks = [press(ROCKER_HITS[0], up.0), press(ROCKER_HITS[1], down.0)];
        // The rocker tilts as a whole: it looks held (or hovered) if either end is.
        let look = KeyLook {
            held: looks.iter().any(|l| l.held),
            hovered: looks.iter().any(|l| l.hovered),
        };
        self.key_face(ROCKER, mirror, look);
        for ((_, face), at) in [up, down].into_iter().zip(ROCKER_SYMBOLS) {
            self.symbol(face, at, mirror, look);
        }
        for (shape, &(button, face)) in KEYS.iter().zip(&side.keys) {
            let look = press(shape.hit, button);
            self.key_face(shape.outline, mirror, look);
            self.symbol(face, shape.symbol, mirror, look);
        }
        for [a, b] in STRIPS {
            let (a, b) = (self.at((mirror * a.0, a.1)), self.at((mirror * b.0, b.1)));
            p.line_segment([a, b], Stroke::new(self.units(STRIP_WIDTH), theme::WHEEL_SEAM));
        }
        for (&(recess, roller), &rotary) in ROLLERS.iter().zip(&side.rollers) {
            let hit = self.rect(roller, mirror);
            let turned = controls.rotary(self.f.ui, hit, rotary, self.f.len(1.0), self.f.input);
            self.roller(self.rect(recess, mirror), hit, turned);
        }
        for &(text, (x, y)) in side.print {
            let size = self.units(PRINT_SIZE);
            let at = self.at((mirror * x, y));
            paint::text(p, at, Align2::CENTER_CENTER, text, size, theme::KEY_SYMBOL_DIM);
        }
    }

    /// A key's face: matte plastic in a dark gap, its edge catching the light.
    fn key_face(&self, outline: Outline, mirror: f32, look: KeyLook) {
        let p = self.f.painter;
        let outline = paint::rounded_polygon(&self.points(outline, mirror), self.units(KEY_CORNER));
        paint::outline(p, &outline, Stroke::new(self.units(KEY_GAP), theme::WHEEL_GAP));
        let (top, bottom) = theme::WHEEL_KEY.get(look);
        paint::gradient_polygon(p, &outline, top, bottom);
        paint::outline(p, &outline, Stroke::new(self.units(KEY_EDGE), theme::WHEEL_SEAM));
    }

    /// A key's symbol or lettering at `at`.
    fn symbol(&self, face: Face, at: (f32, f32), mirror: f32, look: KeyLook) {
        let (p, at) = (self.f.painter, self.at((mirror * at.0, at.1)));
        let color = theme::SYMBOL.get(look);
        match face {
            Face::Icon(icon, size) => icons::draw(p, icon, at, self.units(size), color),
            Face::Label(label) => {
                paint::text(p, at, Align2::CENTER_CENTER, label, self.units(KEY_LABEL_SIZE), color)
            }
        }
    }

    /// A knurled roller in its recess, shaded as a cylinder, whose ridges move as it turns.
    fn roller(&self, recess: Rect, rect: Rect, turned: RotaryLook) {
        let p = self.f.painter;
        let recess = paint::rounded_rect_points(recess, self.units(ROLLER_RECESS_CORNER));
        paint::fill_polygon(p, &recess, theme::ROLLER_RECESS);
        paint::outline(p, &recess, Stroke::new(self.units(KEY_EDGE), theme::BEZEL_EDGE));

        let light = if turned.hovered { theme::ROLLER_LIT_HOVERED } else { theme::ROLLER_LIT };
        let middle = rect.center().y;
        let (upper, lower) = (
            Rect::from_x_y_ranges(rect.x_range(), rect.top()..=middle),
            Rect::from_x_y_ranges(rect.x_range(), middle..=rect.bottom()),
        );
        paint::vertical_gradient(p, upper, theme::ROLLER_TOP, light);
        paint::vertical_gradient(p, lower, light, theme::ROLLER_BOTTOM);
        let pitch = self.units(ROLLER_RIDGE_PITCH);
        let offset = (turned.position as f32 * pitch * 0.5).rem_euclid(pitch);
        let mut y = rect.top() + offset;
        let inset = self.units(ROLLER_RIDGE_INSET);
        while y < rect.bottom() {
            p.line_segment(
                [pos2(rect.left() + inset, y), pos2(rect.right() - inset, y)],
                Stroke::new(self.units(ROLLER_RIDGE_WIDTH), theme::ROLLER_RIDGE),
            );
            y += pitch;
        }
    }
}
