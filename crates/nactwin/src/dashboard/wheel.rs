//! The steering wheel, after a straight-on photo of the car's own: a leather rim with a grey
//! 12-o'clock marker and a separate upper and lower section, the large fixed airbag cover, satin
//! side spokes that drop past open gaps, and on each side an upper and a lower control pod (see
//! `docs/dashboard.md` for which unit owns which control).
//!
//! Shapes are in wheel units, measured on that photo relative to the wheel's centre (the rim is
//! 752 units across), and drawn for the left side; the right side mirrors them with its own
//! controls.

use eframe::egui::{Align2, Color32, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};

use super::controls::{ControlState, KeyLook, RotaryLook};
use super::icons::{self, Icon};
use super::{Frame, paint, theme};
use crate::events::{Key, Rotary, WheelButton};

/// The wheel's centre on the canvas, and design units per wheel unit.
const CENTER: (f32, f32) = (240.0, 690.0);
const SCALE: f32 = 0.628;

/// The rim's outer and inner radii (x, y): the wheel is a little wider than tall.
const RIM_OUTER: (f32, f32) = (376.0, 356.0);
const RIM_INNER: (f32, f32) = (306.0, 286.0);
/// The rim's sections (parametric angles, clockwise from 3 o'clock): the upper section between
/// its two joints, the lower insert, and half the 12-o'clock marker's width.
const UPPER_SECTION: (f32, f32) = (219.7, 321.2);
const LOWER_SECTION: (f32, f32) = (69.0, 107.5);
const MARKER_HALF_WIDTH: f32 = 1.9;
/// The stitching along the rim's inner edge: how far in from the edge, how far it runs on past
/// the lower insert on either side, and its stitch length and pitch (degrees).
const STITCH_INSET: f32 = 5.0;
const STITCH_OVERRUN: f32 = 15.0;
const STITCH_LENGTH: f32 = 0.8;
const STITCH_PITCH: f32 = 1.6;
/// The wheel's shadow on the dash: how far it drops and how much wider than the rim it spreads.
const RIM_SHADOW_DROP: f32 = 14.0;
const RIM_SHADOW_SPREAD: f32 = 13.0;

/// The left side spoke's leather body between the rim and the hub, behind the pods.
const SPOKE: [(f32, f32); 5] =
    [(-296.0, -98.0), (-226.0, -80.0), (-124.0, -104.0), (-124.0, 54.0), (-300.0, 54.0)];
/// The bar under the hub that the satin spokes run into.
const BOTTOM_BAR: Rect = Rect::from_min_max(pos2(-190.0, 196.0), pos2(190.0, 249.0));
/// The left satin spoke: its centre line from the rim down and round under the hub, and its
/// width along it.
const SATIN_SPINE: [(f32, f32); 7] = [
    (-328.0, 57.0),
    (-324.0, 109.0),
    (-318.0, 165.0),
    (-302.0, 203.0),
    (-266.0, 226.0),
    (-200.0, 230.0),
    (-132.0, 229.0),
];
const SATIN_WIDTHS: [f32; 7] = [58.0, 60.0, 60.0, 52.0, 40.0, 36.0, 34.0];

/// The airbag cover's right half, top to bottom (mirrored), and how round its corners are.
const HUB: [(f32, f32); 6] =
    [(0.0, -110.0), (64.0, -109.0), (128.0, -106.0), (128.0, 170.0), (108.0, 224.0), (0.0, 226.0)];
const HUB_CORNER: f32 = 26.0;
/// The cover's shadow drop; the neutral emblem's centre and radii.
const HUB_SHADOW_DROP: f32 = 8.0;
const EMBLEM: (f32, f32) = (0.0, -5.0);
const EMBLEM_RADII: (f32, f32) = (42.0, 18.0);
const AIRBAG_LABEL: (f32, f32) = (0.0, 159.0);

/// The pods' raised surrounds.
const UPPER_BEZEL: [(f32, f32); 14] = [
    (-300.0, 37.0),
    (-298.0, 5.0),
    (-284.0, -27.0),
    (-262.0, -55.0),
    (-234.0, -76.0),
    (-200.0, -90.0),
    (-160.0, -95.0),
    (-136.0, -95.0),
    (-132.0, -88.0),
    (-152.0, -50.0),
    (-158.0, -44.0),
    (-158.0, 36.0),
    (-166.0, 42.0),
    (-250.0, 44.0),
];
const LOWER_BEZEL: [(f32, f32); 5] =
    [(-240.0, 47.0), (-118.0, 47.0), (-116.0, 205.0), (-190.0, 207.0), (-214.0, 150.0)];
const BEZEL_CORNER: f32 = 8.0;
const BEZEL_SHADOW_DROP: f32 = 4.0;
const KEY_CORNER: f32 = 4.0;

/// A place in a pod: the key's (or the roller's recess's) outline, the area that reacts to the
/// pointer, and where its symbol (or roller) sits.
struct Slot {
    shape: &'static [(f32, f32)],
    hit: Rect,
    symbol: (f32, f32),
}

/// The upper pod: the two large keys along its outer edge, split by a diagonal seam; the angled
/// key at the top; the roller in its recess; the angled key at the bottom.
const UPPER_SLOTS: [Slot; 5] = [
    Slot {
        shape: &[
            (-261.0, -29.0),
            (-252.0, -48.0),
            (-234.0, -65.0),
            (-212.0, -73.0),
            (-188.0, -76.0),
            (-198.0, -40.0),
            (-212.0, -34.0),
            (-214.0, -16.0),
            (-261.0, -2.0),
        ],
        hit: Rect::from_min_max(pos2(-256.0, -66.0), pos2(-214.0, -30.0)),
        symbol: (-217.0, -48.0),
    },
    Slot {
        shape: &[
            (-261.0, 2.0),
            (-214.0, -12.0),
            (-214.0, 9.0),
            (-218.0, 32.0),
            (-244.0, 32.0),
            (-256.0, 25.0),
            (-262.0, 14.0),
        ],
        hit: Rect::from_min_max(pos2(-256.0, -2.0), pos2(-218.0, 28.0)),
        symbol: (-235.0, 10.0),
    },
    Slot {
        shape: &[
            (-184.0, -82.0),
            (-138.0, -86.0),
            (-134.0, -80.0),
            (-154.0, -49.0),
            (-194.0, -44.0),
        ],
        hit: Rect::from_min_max(pos2(-182.0, -80.0), pos2(-150.0, -52.0)),
        symbol: (-167.0, -64.0),
    },
    Slot {
        shape: &[(-212.0, -35.0), (-164.0, -37.0), (-162.0, -6.0), (-210.0, -4.0)],
        hit: Rect::from_min_max(pos2(-212.0, -33.0), pos2(-166.0, -5.0)),
        symbol: (-191.0, -19.0),
    },
    Slot {
        shape: &[
            (-212.0, 1.0),
            (-166.0, 1.0),
            (-162.0, 6.0),
            (-162.0, 34.0),
            (-168.0, 39.0),
            (-217.0, 33.0),
        ],
        hit: Rect::from_min_max(pos2(-210.0, 6.0), pos2(-168.0, 32.0)),
        symbol: (-189.0, 19.0),
    },
];

/// The lower pod: a key, the roller in its recess, a key, each leaning with the pod.
const LOWER_SLOTS: [Slot; 3] = [
    Slot {
        shape: &[
            (-236.0, 52.0),
            (-162.0, 52.0),
            (-156.0, 59.0),
            (-156.0, 83.0),
            (-162.0, 89.0),
            (-214.0, 89.0),
        ],
        hit: Rect::from_min_max(pos2(-226.0, 56.0), pos2(-160.0, 86.0)),
        symbol: (-198.0, 70.0),
    },
    Slot {
        shape: &[
            (-208.0, 93.0),
            (-160.0, 93.0),
            (-156.0, 99.0),
            (-156.0, 124.0),
            (-194.0, 129.0),
            (-206.0, 99.0),
        ],
        hit: Rect::from_min_max(pos2(-204.0, 94.0), pos2(-158.0, 124.0)),
        symbol: (-173.0, 112.0),
    },
    Slot {
        shape: &[
            (-198.0, 137.0),
            (-142.0, 137.0),
            (-136.0, 145.0),
            (-136.0, 169.0),
            (-142.0, 175.0),
            (-182.0, 177.0),
        ],
        hit: Rect::from_min_max(pos2(-192.0, 140.0), pos2(-140.0, 172.0)),
        symbol: (-166.0, 156.0),
    },
];

/// A roller's size in its recess.
const ROLLER: (f32, f32) = (22.0, 21.0);

/// What sits in a slot.
#[derive(Clone, Copy)]
enum Part {
    Button(WheelButton, Face),
    Roller(Rotary),
}

/// What a button shows, and how large (wheel units).
#[derive(Clone, Copy)]
enum Face {
    Icon(Icon, f32),
    Label(&'static str),
}

/// Small lettering printed on a pod beside its controls.
struct PrintedLabel {
    text: &'static str,
    at: (f32, f32),
}

/// The printed labels' size (wheel units).
const LABEL_SIZE: f32 = 6.0;

/// One side's controls, in the order of `UPPER_SLOTS` then `LOWER_SLOTS`, and the labels printed
/// beside them.
struct Side {
    mirror: f32,
    parts: [Part; 8],
    labels: &'static [PrintedLabel],
}

/// Left: speed limiter / cruise control above, driver assistance and the cluster below.
const LEFT: Side = Side {
    mirror: 1.0,
    parts: [
        Part::Button(WheelButton::CruisePlus, Face::Icon(Icon::Plus, 14.0)),
        Part::Button(WheelButton::CruiseMinus, Face::Icon(Icon::Minus, 14.0)),
        Part::Button(WheelButton::CruisePause, Face::Icon(Icon::Pause, 12.0)),
        Part::Roller(Rotary::LimitCruise),
        Part::Button(WheelButton::CruiseMemory, Face::Label("MEM")),
        Part::Button(WheelButton::DriverAssist, Face::Icon(Icon::DriverAssist, 16.0)),
        Part::Roller(Rotary::Mode),
        Part::Button(WheelButton::Display, Face::Icon(Icon::Brightness, 14.0)),
    ],
    labels: &[
        PrintedLabel { text: "LIMIT", at: (-190.0, -33.0) },
        PrintedLabel { text: "CRUISE", at: (-190.0, -5.0) },
        PrintedLabel { text: "0", at: (-209.0, -19.0) },
        PrintedLabel { text: "–", at: (-170.0, -19.0) },
        PrintedLabel { text: "MODE", at: (-173.0, 127.0) },
    ],
};

/// Right: voice, volume and LIST above, source, scroll and phone below.
const RIGHT: Side = Side {
    mirror: -1.0,
    parts: [
        Part::Button(WheelButton::VolumeUp, Face::Icon(Icon::Plus, 14.0)),
        Part::Button(WheelButton::VolumeDown, Face::Icon(Icon::Minus, 14.0)),
        Part::Button(WheelButton::Voice, Face::Icon(Icon::Voice, 16.0)),
        Part::Roller(Rotary::Volume),
        Part::Button(WheelButton::List, Face::Label("LIST")),
        Part::Button(WheelButton::Source, Face::Label("SRC")),
        Part::Roller(Rotary::Scroll),
        Part::Button(WheelButton::Call, Face::Icon(Icon::Phone, 15.0)),
    ],
    labels: &[],
};

pub(super) fn draw(f: &Frame, controls: &mut ControlState) {
    let wheel = Wheel { f };
    wheel.shadow();
    for side in [&LEFT, &RIGHT] {
        wheel.spoke(side.mirror);
    }
    wheel.bottom_bar();
    wheel.rim();
    for side in [&LEFT, &RIGHT] {
        wheel.satin_spoke(side.mirror);
    }
    wheel.hub();
    for side in [&LEFT, &RIGHT] {
        wheel.pods(controls, side);
    }
}

/// Draws in wheel units.
struct Wheel<'a, 'f> {
    f: &'a Frame<'f>,
}

impl Wheel<'_, '_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.f.pos(CENTER.0 + x * SCALE, CENTER.1 + y * SCALE)
    }

    fn center(&self) -> Pos2 {
        self.at(0.0, 0.0)
    }

    /// A length in wheel units, on screen.
    fn units(&self, v: f32) -> f32 {
        self.f.len(v * SCALE)
    }

    /// Left-side points, mirrored to the side `mirror` (1 left, -1 right). Mirrored outlines
    /// are reversed to keep their winding.
    fn points(&self, points: &[(f32, f32)], mirror: f32) -> Vec<Pos2> {
        let mut out: Vec<Pos2> = points.iter().map(|&(x, y)| self.at(mirror * x, y)).collect();
        if mirror < 0.0 {
            out.reverse();
        }
        out
    }

    fn rect(&self, r: Rect, mirror: f32) -> Rect {
        Rect::from_two_pos(self.at(mirror * r.min.x, r.min.y), self.at(mirror * r.max.x, r.max.y))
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
        paint::outline(p, outline, Stroke::new(self.f.len(edge_width), edge));
    }

    fn shadow(&self) {
        let unit = self.units(1.0);
        let (outer, inner) =
            (vec2(RIM_OUTER.0, RIM_OUTER.1) * unit, vec2(RIM_INNER.0, RIM_INNER.1) * unit);
        let spread = vec2(1.0, 1.0) * self.units(RIM_SHADOW_SPREAD);
        let center = self.center() + vec2(0.0, self.units(RIM_SHADOW_DROP));
        paint::elliptic_ring(self.f.painter, center, inner, outer + spread, (0.0, 360.0), |_| {
            theme::RIM_SHADOW
        });
    }
    /// A side spoke's leather body behind the pods.
    fn spoke(&self, mirror: f32) {
        let body = self.points(&SPOKE, mirror);
        paint::gradient_polygon(self.f.painter, &body, theme::SPOKE, theme::SPOKE_SHADE);
    }

    fn bottom_bar(&self) {
        let bar = self.rect(BOTTOM_BAR, 1.0);
        paint::vertical_gradient(self.f.painter, bar, theme::SPOKE_SHADE, theme::LEATHER_SHADE);
    }

    /// The leather rim, lit from above: the side sections, the upper section with its marker,
    /// the lower insert, the joints and the stitching along the upper and lower inner edge.
    fn rim(&self) {
        let p = self.f.painter;
        let c = self.center();
        let unit = self.units(1.0);
        let (outer, inner) =
            (vec2(RIM_OUTER.0, RIM_OUTER.1) * unit, vec2(RIM_INNER.0, RIM_INNER.1) * unit);
        // Lit from above: brightest at 12 o'clock.
        let lit = |deg: f32, dark: Color32, light: Color32| {
            let t = (0.5 + 0.5 * (deg - 270.0).to_radians().cos()).powf(1.5);
            dark.lerp_to_gamma(light, t)
        };
        let full = (0.0, 360.0);
        paint::elliptic_ring(p, c, inner, outer, full, |deg| {
            lit(deg, theme::LEATHER_SHADE, theme::LEATHER)
        });
        // The rim's rounded top: a band of light along its middle.
        let middle = (outer + inner) / 2.0;
        let band = vec2(1.0, 1.0) * self.units(10.0);
        paint::elliptic_ring(p, c, middle - band, middle + band, full, |deg| {
            lit(deg, theme::LEATHER, theme::LEATHER_LIT)
        });
        paint::elliptic_ring(p, c, inner, outer, LOWER_SECTION, |deg| {
            lit(deg, theme::LEATHER_SHADE, theme::RIM_INSERT)
        });
        let marker = (270.0 - MARKER_HALF_WIDTH, 270.0 + MARKER_HALF_WIDTH);
        paint::elliptic_ring(p, c, inner, outer, marker, |_| theme::RIM_MARKER);

        let on = |radii: Vec2, deg: f32| paint::ellipse_point(c, radii, deg);
        for (radii, color) in [(inner, theme::RIM_INNER_EDGE), (outer, theme::RIM_OUTER_EDGE)] {
            p.add(Shape::ellipse_stroke(c, radii, Stroke::new(self.f.len(1.2), color)));
        }
        let (from, to) = UPPER_SECTION;
        let joint = Stroke::new(self.f.len(1.2), theme::RIM_JOINT);
        for deg in [from, to, LOWER_SECTION.0, LOWER_SECTION.1] {
            p.line_segment([on(inner, deg), on(outer, deg)], joint);
        }
        let stitch_radii = inner + vec2(1.0, 1.0) * self.units(STITCH_INSET);
        let stitch = Stroke::new(self.f.len(0.9), theme::STITCH);
        let lower = (LOWER_SECTION.0 - STITCH_OVERRUN, LOWER_SECTION.1 + STITCH_OVERRUN);
        for (from, to) in [UPPER_SECTION, lower] {
            let mut deg = from + STITCH_PITCH / 2.0;
            while deg < to - STITCH_PITCH / 2.0 {
                p.line_segment(
                    [on(stitch_radii, deg), on(stitch_radii, deg + STITCH_LENGTH)],
                    stitch,
                );
                deg += STITCH_PITCH;
            }
        }
    }

    /// A satin spoke: from the rim's inner half down past the gap and round into the bar under
    /// the hub, lighter towards the inside.
    fn satin_spoke(&self, mirror: f32) {
        // A ribbon is open, so unlike the outlines in `points` its mirror keeps its order: both
        // spokes run from the rim down to the bar, and only their shading swaps sides.
        let spine: Vec<Pos2> = SATIN_SPINE.iter().map(|&(x, y)| self.at(mirror * x, y)).collect();
        let (spine, widths) = paint::spline(&spine, &SATIN_WIDTHS.map(|w| self.units(w)), 8);
        // Walking down the left spoke, its inside is on the walker's left.
        let (inside, outside) = (theme::SATIN_LIGHT, theme::SATIN_DARK);
        let (left, right) = if mirror > 0.0 { (inside, outside) } else { (outside, inside) };
        paint::ribbon(self.f.painter, &spine, &widths, left, right);
    }

    /// The fixed airbag cover with a neutral emblem.
    fn hub(&self) {
        let p = self.f.painter;
        // The right half as given, then the left half mirrored (`points` reverses it, so the
        // outline runs on), without the centre points twice.
        let mut cover = self.points(&HUB, 1.0);
        cover.extend(self.points(&HUB[1..HUB.len() - 1], -1.0));
        let outline = paint::rounded_polygon(&cover, self.units(HUB_CORNER));
        let shading = (theme::HUB, theme::SHADOW_LIGHT, theme::HUB_EDGE);
        self.raised(&outline, HUB_SHADOW_DROP, shading, 1.2);

        let emblem = self.at(EMBLEM.0, EMBLEM.1);
        for (width, color) in [(5.0, theme::CHROME_DARK), (2.5, theme::CHROME_LIGHT)] {
            p.add(Shape::ellipse_stroke(
                emblem,
                vec2(self.units(EMBLEM_RADII.0), self.units(EMBLEM_RADII.1)),
                Stroke::new(self.f.len(width), color),
            ));
        }
        let label = self.at(AIRBAG_LABEL.0, AIRBAG_LABEL.1);
        paint::text(
            p,
            label,
            Align2::CENTER_CENTER,
            "AIRBAG",
            self.units(11.0),
            theme::HUB_LETTERING,
        );
    }

    /// One side's upper and lower pod: surrounds, keys, rollers, printed labels.
    fn pods(&self, controls: &mut ControlState, side: &Side) {
        let p = self.f.painter;
        for bezel in [&UPPER_BEZEL[..], &LOWER_BEZEL[..]] {
            let outline =
                paint::rounded_polygon(&self.points(bezel, side.mirror), self.units(BEZEL_CORNER));
            let shading = (theme::BEZEL, theme::SHADOW, theme::BEZEL_EDGE);
            self.raised(&outline, BEZEL_SHADOW_DROP, shading, 1.0);
        }
        let slots = UPPER_SLOTS.iter().chain(&LOWER_SLOTS);
        for (slot, &part) in slots.zip(&side.parts) {
            let hit = self.rect(slot.hit, side.mirror);
            match part {
                Part::Button(button, face) => {
                    let look = controls.key(self.f.ui, hit, Key::Wheel(button), self.f.input);
                    self.key(slot, side.mirror, face, look);
                }
                Part::Roller(rotary) => {
                    let turned =
                        controls.rotary(self.f.ui, hit, rotary, self.f.len(1.0), self.f.input);
                    self.roller(slot, side.mirror, turned);
                }
            }
        }
        for label in side.labels {
            let at = self.at(side.mirror * label.at.0, label.at.1);
            let size = self.units(LABEL_SIZE);
            paint::text(p, at, Align2::CENTER_CENTER, label.text, size, theme::KEY_SYMBOL_DIM);
        }
    }

    /// A key: matte plastic, its edges catching the light as thin bright seams.
    fn key(&self, slot: &Slot, mirror: f32, face: Face, look: KeyLook) {
        let p = self.f.painter;
        let outline =
            paint::rounded_polygon(&self.points(slot.shape, mirror), self.units(KEY_CORNER));
        let (top, bottom) = theme::WHEEL_KEY.get(look);
        paint::gradient_polygon(p, &outline, top, bottom);
        paint::outline(p, &outline, Stroke::new(self.f.len(0.8), theme::WHEEL_SEAM));
        let at = self.at(mirror * slot.symbol.0, slot.symbol.1);
        let color = theme::SYMBOL.get(look);
        match face {
            Face::Icon(icon, size) => icons::draw(p, icon, at, self.units(size), color),
            Face::Label(label) => {
                paint::text(p, at, Align2::CENTER_CENTER, label, self.units(9.0), color)
            }
        }
    }

    /// A knurled roller in its recess, shaded as a cylinder, whose ridges move as it turns.
    fn roller(&self, slot: &Slot, mirror: f32, turned: RotaryLook) {
        let p = self.f.painter;
        let recess =
            paint::rounded_polygon(&self.points(slot.shape, mirror), self.units(KEY_CORNER));
        paint::fill_polygon(p, &recess, theme::ROLLER_RECESS);
        paint::outline(p, &recess, Stroke::new(self.f.len(0.8), theme::WHEEL_SEAM));

        let (w, h) = ROLLER;
        let center = self.at(mirror * slot.symbol.0, slot.symbol.1);
        let rect = Rect::from_center_size(center, vec2(self.units(w), self.units(h)));
        p.rect_filled(rect.expand(self.f.len(1.0)), self.f.len(2.0), theme::ROLLER_RECESS);
        let light = if turned.hovered { theme::ROLLER_LIT_HOVERED } else { theme::ROLLER_LIT };
        let middle = rect.center().y;
        let (upper, lower) = (
            Rect::from_x_y_ranges(rect.x_range(), rect.top()..=middle),
            Rect::from_x_y_ranges(rect.x_range(), middle..=rect.bottom()),
        );
        paint::vertical_gradient(p, upper, theme::ROLLER_TOP, light);
        paint::vertical_gradient(p, lower, light, theme::ROLLER_BOTTOM);
        let pitch = self.units(4.0);
        let offset = (turned.position as f32 * pitch * 0.5).rem_euclid(pitch);
        let mut y = rect.top() + offset;
        let inset = self.f.len(1.0);
        while y < rect.bottom() {
            p.line_segment(
                [pos2(rect.left() + inset, y), pos2(rect.right() - inset, y)],
                Stroke::new(self.f.len(0.9), theme::ROLLER_RIDGE),
            );
            y += pitch;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `paint::gradient_polygon` fills a shape as a fan around its centroid: that is right only
    /// if every fan triangle turns the same way (the centroid sees the whole outline).
    #[test]
    fn wheel_shapes_fill_from_their_centroid() {
        let mut hub = HUB.to_vec();
        hub.extend(HUB[1..HUB.len() - 1].iter().rev().map(|&(x, y)| (-x, y)));
        let mut shapes: Vec<&[(f32, f32)]> = vec![&SPOKE, &UPPER_BEZEL, &LOWER_BEZEL, &hub];
        shapes.extend(UPPER_SLOTS.iter().chain(&LOWER_SLOTS).map(|slot| slot.shape));
        for shape in shapes {
            let n = shape.len() as f32;
            let (cx, cy) =
                shape.iter().fold((0.0, 0.0), |(sx, sy), &(x, y)| (sx + x / n, sy + y / n));
            let turns: Vec<bool> = (0..shape.len())
                .map(|i| {
                    let ((ax, ay), (bx, by)) = (shape[i], shape[(i + 1) % shape.len()]);
                    (ax - cx) * (by - cy) - (ay - cy) * (bx - cx) > 0.0
                })
                .collect();
            assert!(turns.iter().all(|&t| t == turns[0]), "{shape:?}");
        }
    }

    /// Every hit area lies inside the drawn key's bounds, and no two hit areas of a pod overlap.
    #[test]
    fn hit_areas_sit_on_their_keys() {
        let slots: Vec<&Slot> = UPPER_SLOTS.iter().chain(&LOWER_SLOTS).collect();
        for slot in &slots {
            let bounds = slot.shape.iter().fold(Rect::NOTHING, |r, &(x, y)| {
                r.union(Rect::from_min_max(pos2(x, y), pos2(x, y)))
            });
            assert!(
                bounds.expand(1.0).contains_rect(slot.hit),
                "{:?} outside {bounds:?}",
                slot.hit
            );
        }
        for (i, a) in slots.iter().enumerate() {
            for b in &slots[i + 1..] {
                assert!(!a.hit.intersects(b.hit), "{:?} overlaps {:?}", a.hit, b.hit);
            }
        }
    }
}
