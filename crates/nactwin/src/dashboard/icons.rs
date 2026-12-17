//! Line icons for the keys and tell-tales, after the symbols printed on the car's keys. Each icon
//! fills a square of the given size around its centre; coordinates below are in that square,
//! from -1 to 1, y down.

use std::f32::consts::TAU;

use eframe::egui::{Align2, Color32, Painter, Pos2, Rect, Shape, Stroke, epaint::PathShape, vec2};

use super::paint;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    DemistFront,
    DemistRear,
    Climate,
    Navigation,
    Media,
    Phone,
    Apps,
    Vehicle,
    Power,
    Voice,
    DriverAssist,
    Brightness,
    Pause,
    Plus,
    Minus,
    Seatbelt,
    ParkingBrake,
    LowBeam,
}

/// The stroke width of the console's printed symbols, as a fraction of the half size.
const THIN: f32 = 0.085;
/// The heavier stroke of the steering wheel's printed symbols.
const BOLD: f32 = 0.12;

/// Draws `icon` centred on `center`, `size` points across, with lines of the given colour.
pub fn draw(painter: &Painter, icon: Icon, center: Pos2, size: f32, color: Color32) {
    let pen = Pen { painter, center, half: size / 2.0, color };
    match icon {
        Icon::DemistFront => demist(&pen, true),
        Icon::DemistRear => demist(&pen, false),
        Icon::Climate => climate(&pen),
        Icon::Navigation => navigation(&pen),
        Icon::Media => media(&pen),
        Icon::Phone => phone(&pen),
        Icon::Apps => apps(&pen),
        Icon::Vehicle => vehicle(&pen),
        Icon::Power => power(&pen),
        Icon::Voice => voice(&pen),
        Icon::DriverAssist => driver_assist(&pen),
        Icon::Brightness => brightness(&pen),
        Icon::Pause => {
            pen.line(&[(-0.25, -0.55), (-0.25, 0.55)], 0.16);
            pen.line(&[(0.25, -0.55), (0.25, 0.55)], 0.16);
        }
        Icon::Plus => {
            pen.line(&[(-0.6, 0.0), (0.6, 0.0)], 0.14);
            pen.line(&[(0.0, -0.6), (0.0, 0.6)], 0.14);
        }
        Icon::Minus => pen.line(&[(-0.6, 0.0), (0.6, 0.0)], 0.14),
        Icon::Seatbelt => seatbelt(&pen),
        Icon::ParkingBrake => parking_brake(&pen, size),
        Icon::LowBeam => low_beam(&pen),
    }
}

/// Front demist: a windscreen with a curved top edge; rear demist: the rear window, a rounded
/// rectangle. Three wavy lines of warm air drop through the lower edge of either.
fn demist(pen: &Pen, front: bool) {
    if front {
        let mut glass = pen.arc_points((0.0, 1.9), 2.55, 251.0, 289.0);
        glass.extend([pen.at((0.52, 0.32)), pen.at((-0.52, 0.32))]);
        pen.painter.add(PathShape::closed_line(glass, pen.stroke(THIN)));
    } else {
        pen.rounded_rect(-0.72, -0.52, 0.72, 0.32, 0.12, THIN);
    }
    for x in [-0.27, 0.0, 0.27] {
        pen.wave(x, -0.22, 0.72, THIN);
    }
}

/// A fan of four round blades beside a thermometer.
fn climate(pen: &Pen) {
    let hub = (-0.3, 0.02);
    for k in 0..4 {
        let deg = 45.0 + k as f32 * 90.0;
        let blade = paint::point_on(pen.at(hub), 0.28 * pen.half, deg);
        pen.painter.circle_stroke(blade, 0.22 * pen.half, pen.stroke(THIN * 0.9));
    }
    // The thermometer: a column with a filled bulb and two scale marks.
    pen.rounded_rect(0.52, -0.62, 0.7, 0.28, 0.09, THIN * 0.9);
    pen.fill_circle((0.61, 0.42), 0.17);
    pen.line(&[(0.61, 0.32), (0.61, -0.12)], 0.12);
    for y in [-0.44, -0.22] {
        pen.line(&[(0.76, y), (0.9, y)], THIN * 0.8);
    }
}

/// A small "N" beside a navigation arrow pointing towards it.
fn navigation(pen: &Pen) {
    pen.line(&[(-0.8, -0.3), (-0.8, -0.78), (-0.46, -0.3), (-0.46, -0.78)], THIN * 0.9);
    pen.closed(&[(-0.38, 0.05), (0.62, -0.48), (0.52, 0.78), (0.2, 0.18)], THIN);
}

/// Two beamed quavers.
fn media(pen: &Pen) {
    pen.fill_circle_scaled((-0.52, 0.58), 0.2, 0.15);
    pen.fill_circle_scaled((0.42, 0.48), 0.2, 0.15);
    pen.line(&[(-0.34, 0.56), (-0.34, -0.5)], THIN);
    pen.line(&[(0.6, 0.46), (0.6, -0.66)], THIN);
    // The beam: an outlined bar, rising to the right.
    pen.closed(&[(-0.34, -0.5), (0.6, -0.66), (0.6, -0.42), (-0.34, -0.26)], THIN);
}

/// A handset curving from the lower left to the upper right, drawn in outline.
fn phone(pen: &Pen) {
    let center = (0.5, 0.05);
    // The grip is a band between two radii; the ear- and mouthpiece reach further in.
    let (outer, inner, piece) = (0.98, 0.76, 0.5);
    let (from, to) = (138.0, 258.0);
    // A piece's rounded end at `deg`, from `start` (an angle around the end's own centre).
    let end = |deg: f32, start: f32| {
        let mid = paint::point_on(pen.at(center), (outer + piece) / 2.0 * pen.half, deg);
        paint::arc_points(mid, (outer - piece) / 2.0 * pen.half, start, start + 180.0, 8)
    };
    let radial = |radius: f32, deg: f32| paint::point_on(pen.at(center), radius * pen.half, deg);
    let mut shape = pen.arc_points(center, outer, from, to);
    // The ends' arcs start and finish on the band's edge: skip the points it already has (a
    // repeated point would make the stroke's joins spike).
    shape.extend(end(to, to).into_iter().skip(1));
    shape.push(radial(piece, to - 22.0));
    shape.extend(pen.arc_points(center, inner, to - 30.0, from + 30.0));
    shape.push(radial(piece, from + 22.0));
    let mut mouthpiece = end(from, from + 180.0);
    mouthpiece.pop();
    shape.extend(mouthpiece);
    pen.painter.add(PathShape::closed_line(shape, pen.stroke(THIN)));
}

fn apps(pen: &Pen) {
    for (x, y) in [(-0.38, -0.38), (0.38, -0.38), (-0.38, 0.38), (0.38, 0.38)] {
        pen.rounded_rect(x - 0.27, y - 0.27, x + 0.27, y + 0.27, 0.04, THIN);
    }
}

/// A car seen from the front: roof and windscreen, the body with its lamps, the wheels below.
fn vehicle(pen: &Pen) {
    pen.closed(&[(-0.48, -0.08), (-0.34, -0.58), (0.34, -0.58), (0.48, -0.08)], THIN);
    pen.rounded_rect(-0.9, -0.08, 0.9, 0.46, 0.16, THIN);
    pen.line(&[(-0.68, 0.1), (-0.42, 0.2)], THIN);
    pen.line(&[(0.68, 0.1), (0.42, 0.2)], THIN);
    pen.line(&[(-0.2, 0.3), (0.2, 0.3)], THIN);
    for x in [-0.62, 0.62] {
        pen.rounded_rect(x - 0.16, 0.46, x + 0.16, 0.72, 0.05, THIN);
    }
}

fn power(pen: &Pen) {
    pen.arc((0.0, 0.08), 0.62, -55.0, 235.0, 0.12);
    pen.line(&[(0.0, -0.78), (0.0, -0.08)], 0.12);
}

/// A head in profile, facing left, speaking.
fn voice(pen: &Pen) {
    let head = [
        (0.45, 0.75),
        (0.5, 0.35),
        (0.62, 0.05),
        (0.62, -0.25),
        (0.45, -0.55),
        (0.15, -0.7),
        (-0.15, -0.65),
        (-0.35, -0.45),
        (-0.4, -0.2),
        (-0.5, 0.02),
        (-0.38, 0.1),
        (-0.38, 0.3),
        (-0.2, 0.36),
        (-0.15, 0.62),
    ];
    pen.line(&head, BOLD);
    for radius in [0.2, 0.36] {
        pen.arc((-0.48, 0.32), radius, 120.0, 240.0, BOLD);
    }
}

/// A car ahead on a striped road: the driving aids.
fn driver_assist(pen: &Pen) {
    pen.rounded_rect(-0.3, -0.8, 0.3, -0.38, 0.16, BOLD);
    pen.closed(&[(-0.42, -0.25), (0.42, -0.25), (0.8, 0.7), (-0.8, 0.7)], BOLD);
    pen.line(&[(-0.53, 0.05), (0.53, 0.05)], BOLD);
    pen.line(&[(-0.66, 0.38), (0.66, 0.38)], BOLD);
}

/// A half-filled sun: the display's brightness.
fn brightness(pen: &Pen) {
    pen.circle((0.0, 0.0), 0.5, THIN);
    let half = paint::arc_points(pen.center, 0.5 * pen.half, 90.0, 270.0, 16);
    pen.painter.add(Shape::convex_polygon(half, pen.color, Stroke::NONE));
}

fn seatbelt(pen: &Pen) {
    pen.fill_circle((0.0, -0.62), 0.2);
    pen.line(&[(-0.45, 0.8), (-0.4, -0.15), (0.0, -0.32), (0.4, -0.15), (0.45, 0.8)], THIN);
    pen.line(&[(-0.4, -0.1), (0.45, 0.6)], 0.14);
}

fn parking_brake(pen: &Pen, size: f32) {
    pen.circle((0.0, 0.0), 0.55, THIN);
    pen.arc((0.0, 0.0), 0.85, 135.0, 225.0, THIN);
    pen.arc((0.0, 0.0), 0.85, -45.0, 45.0, THIN);
    paint::text(pen.painter, pen.center, Align2::CENTER_CENTER, "P", size * 0.42, pen.color);
}

fn low_beam(pen: &Pen) {
    pen.arc((-0.15, 0.0), 0.55, 90.0, 270.0, THIN);
    pen.line(&[(-0.15, -0.55), (-0.15, 0.55)], THIN);
    for y in [-0.4, -0.05, 0.3] {
        pen.line(&[(0.15, y), (0.85, y + 0.3)], THIN);
    }
}

/// Draws in an icon's square.
struct Pen<'a> {
    painter: &'a Painter,
    center: Pos2,
    half: f32,
    color: Color32,
}

impl Pen<'_> {
    fn at(&self, (x, y): (f32, f32)) -> Pos2 {
        self.center + vec2(x, y) * self.half
    }

    fn stroke(&self, width: f32) -> Stroke {
        Stroke::new((width * self.half).max(1.0), self.color)
    }

    fn line(&self, points: &[(f32, f32)], width: f32) {
        let points = points.iter().map(|&p| self.at(p)).collect();
        self.painter.add(PathShape::line(points, self.stroke(width)));
    }

    fn closed(&self, points: &[(f32, f32)], width: f32) {
        let points = points.iter().map(|&p| self.at(p)).collect();
        self.painter.add(PathShape::closed_line(points, self.stroke(width)));
    }

    /// The outline of a rounded rectangle from (x0, y0) to (x1, y1) with corner radius `r`.
    fn rounded_rect(&self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, width: f32) {
        let rect = Rect::from_min_max(self.at((x0, y0)), self.at((x1, y1)));
        let points = paint::rounded_rect_points(rect, r * self.half);
        self.painter.add(PathShape::closed_line(points, self.stroke(width)));
    }

    fn circle(&self, center: (f32, f32), radius: f32, width: f32) {
        self.painter.circle_stroke(self.at(center), radius * self.half, self.stroke(width));
    }

    fn fill_circle(&self, center: (f32, f32), radius: f32) {
        self.painter.circle_filled(self.at(center), radius * self.half, self.color);
    }

    /// A filled ellipse, tilted like a note head.
    fn fill_circle_scaled(&self, center: (f32, f32), rx: f32, ry: f32) {
        let c = self.at(center);
        let tilt = -20.0_f32.to_radians();
        let points = (0..24)
            .map(|k| {
                let t = k as f32 / 24.0 * TAU;
                let (x, y) = (rx * t.cos() * self.half, ry * t.sin() * self.half);
                c + vec2(x * tilt.cos() - y * tilt.sin(), x * tilt.sin() + y * tilt.cos())
            })
            .collect();
        self.painter.add(Shape::convex_polygon(points, self.color, Stroke::NONE));
    }

    fn arc_points(&self, center: (f32, f32), radius: f32, from: f32, to: f32) -> Vec<Pos2> {
        paint::arc_points(self.at(center), radius * self.half, from, to, 24)
    }

    fn arc(&self, center: (f32, f32), radius: f32, from: f32, to: f32, width: f32) {
        let points = self.arc_points(center, radius, from, to);
        self.painter.add(PathShape::line(points, self.stroke(width)));
    }

    /// A wavy line of warm air at `x`, from `y0` down to `y1`.
    fn wave(&self, x: f32, y0: f32, y1: f32, width: f32) {
        let points = (0..=16)
            .map(|i| {
                let t = i as f32 / 16.0;
                self.at((x + 0.06 * (t * TAU * 1.5).sin(), y0 + (y1 - y0) * t))
            })
            .collect();
        self.painter.add(PathShape::line(points, self.stroke(width)));
    }
}
