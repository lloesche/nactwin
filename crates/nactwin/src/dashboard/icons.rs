//! Line icons for the keys and tell-tales, drawn from simple shapes. Each icon fills a square of
//! the given size around its centre; coordinates below are in that square, from -1 to 1.

use eframe::egui::{Color32, Painter, Pos2, Shape, Stroke, epaint::PathShape, vec2};

use super::theme;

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

/// Draws `icon` centred on `center`, `size` points across, with lines of the given colour.
pub fn draw(painter: &Painter, icon: Icon, center: Pos2, size: f32, color: Color32) {
    let pen = Pen { painter, center, half: size / 2.0, color };
    let thin = 0.09;
    match icon {
        Icon::Plus => {
            pen.line(&[(-0.6, 0.0), (0.6, 0.0)], 0.14);
            pen.line(&[(0.0, -0.6), (0.0, 0.6)], 0.14);
        }
        Icon::Minus => pen.line(&[(-0.6, 0.0), (0.6, 0.0)], 0.14),
        Icon::Pause => {
            pen.line(&[(-0.25, -0.55), (-0.25, 0.55)], 0.16);
            pen.line(&[(0.25, -0.55), (0.25, 0.55)], 0.16);
        }
        Icon::Power => {
            pen.arc((0.0, 0.08), 0.62, -60.0, 240.0, 0.12);
            pen.line(&[(0.0, -0.75), (0.0, -0.05)], 0.12);
        }
        Icon::DemistFront => {
            // Windscreen with warm air rising.
            pen.closed(&[(-0.9, 0.55), (0.9, 0.55), (0.65, -0.55), (-0.65, -0.55)], thin);
            for x in [-0.35, 0.0, 0.35] {
                pen.wave(x, 0.35, -0.35, thin);
            }
        }
        Icon::DemistRear => {
            pen.closed(&[(-0.85, 0.5), (0.85, 0.5), (0.85, -0.5), (-0.85, -0.5)], thin);
            for x in [-0.35, 0.0, 0.35] {
                pen.wave(x, 0.32, -0.32, thin);
            }
        }
        Icon::Climate => {
            // A fan of four rounded blades and a thermometer.
            let hub = pen.at((-0.25, 0.0));
            for k in 0..4 {
                let deg = k as f32 * 90.0 + 30.0;
                let blade_center = theme::point_on(hub, 0.32 * pen.half, deg);
                let mut blade =
                    theme::arc_points(blade_center, 0.24 * pen.half, deg - 90.0, deg + 90.0, 12);
                blade.push(hub);
                painter.add(PathShape::closed_line(blade, pen.stroke(thin * 0.8)));
            }
            pen.fill_circle((-0.25, 0.0), 0.08);
            pen.line(&[(0.7, -0.7), (0.7, 0.3)], thin);
            pen.circle((0.7, 0.5), 0.17, thin);
        }
        Icon::Navigation => {
            // An "N" above an arrowhead.
            pen.line(&[(-0.7, -0.15), (-0.7, -0.75), (-0.3, -0.15), (-0.3, -0.75)], thin);
            pen.closed(&[(-0.05, 0.05), (0.8, -0.35), (0.45, 0.75), (0.3, 0.25)], thin);
        }
        Icon::Media => {
            pen.fill_circle((-0.35, 0.5), 0.22);
            pen.fill_circle((0.45, 0.32), 0.22);
            pen.line(&[(-0.15, 0.5), (-0.15, -0.6), (0.65, -0.78), (0.65, 0.32)], thin);
            pen.line(&[(-0.15, -0.3), (0.65, -0.48)], thin);
        }
        Icon::Phone => {
            // A handset: a curved grip, ear and mouth pieces pointing up and right.
            let (c, r) = (pen.at((0.25, -0.25)), 0.8 * pen.half);
            pen.path(theme::arc_points(c, r, 75.0, 195.0, 24), 0.2);
            for deg in [75.0, 195.0] {
                let end = theme::point_on(c, r, deg);
                let inward = (c - end).normalized() * 0.16 * pen.half;
                pen.painter.line_segment([end - inward * 0.3, end + inward], pen.stroke(0.42));
            }
        }
        Icon::Apps => {
            for (x, y) in [(-0.4, -0.4), (0.4, -0.4), (-0.4, 0.4), (0.4, 0.4)] {
                pen.closed(
                    &[
                        (x - 0.27, y - 0.27),
                        (x + 0.27, y - 0.27),
                        (x + 0.27, y + 0.27),
                        (x - 0.27, y + 0.27),
                    ],
                    thin,
                );
            }
        }
        Icon::Vehicle => {
            pen.closed(
                &[
                    (-0.95, 0.35),
                    (-0.95, 0.0),
                    (-0.6, -0.1),
                    (-0.35, -0.5),
                    (0.35, -0.5),
                    (0.6, -0.1),
                    (0.95, 0.0),
                    (0.95, 0.35),
                ],
                thin,
            );
            pen.circle((-0.5, 0.38), 0.17, thin);
            pen.circle((0.5, 0.38), 0.17, thin);
        }
        Icon::Voice => {
            // A microphone.
            pen.closed(&rounded(-0.22, -0.8, 0.22, 0.15), thin);
            pen.arc((0.0, -0.1), 0.45, 0.0, 180.0, thin);
            pen.line(&[(0.0, 0.35), (0.0, 0.7)], thin);
            pen.line(&[(-0.3, 0.7), (0.3, 0.7)], thin);
        }
        Icon::DriverAssist => {
            // A car between lane markings.
            pen.closed(&[(-0.4, 0.4), (0.4, 0.4), (0.3, -0.1), (-0.3, -0.1)], thin);
            pen.line(&[(-0.45, 0.4), (-0.45, 0.6)], thin);
            pen.line(&[(0.45, 0.4), (0.45, 0.6)], thin);
            pen.line(&[(-0.95, 0.75), (-0.6, -0.75)], thin);
            pen.line(&[(0.95, 0.75), (0.6, -0.75)], thin);
        }
        Icon::Brightness => {
            pen.circle((0.0, 0.0), 0.55, thin);
            let half: Vec<Pos2> = theme::arc_points(pen.center, 0.55 * pen.half, 90.0, 270.0, 16);
            painter.add(Shape::convex_polygon(half, color, Stroke::NONE));
        }
        Icon::Seatbelt => {
            pen.fill_circle((0.0, -0.62), 0.2);
            pen.line(&[(-0.45, 0.8), (-0.4, -0.15), (0.0, -0.32), (0.4, -0.15), (0.45, 0.8)], thin);
            pen.line(&[(-0.4, -0.1), (0.45, 0.6)], 0.14);
        }
        Icon::ParkingBrake => {
            pen.circle((0.0, 0.0), 0.55, thin);
            pen.arc((0.0, 0.0), 0.85, 135.0, 225.0, thin);
            pen.arc((0.0, 0.0), 0.85, -45.0, 45.0, thin);
            theme::text(
                painter,
                center,
                eframe::egui::Align2::CENTER_CENTER,
                "P",
                size * 0.42,
                color,
            );
        }
        Icon::LowBeam => {
            pen.arc((-0.15, 0.0), 0.55, 90.0, 270.0, thin);
            pen.line(&[(-0.15, -0.55), (-0.15, 0.55)], thin);
            for y in [-0.4, -0.05, 0.3] {
                pen.line(&[(0.15, y), (0.85, y + 0.3)], thin);
            }
        }
    }
}

fn rounded(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<(f32, f32)> {
    let r = (x1 - x0) / 2.0;
    let mut points = Vec::new();
    for k in 0..=8 {
        let a = (180.0 + k as f32 * 22.5_f32).to_radians();
        points.push((x0 + r + r * a.cos(), y0 + r + r * a.sin()));
    }
    for k in 0..=8 {
        let a = (k as f32 * 22.5_f32).to_radians();
        points.push((x1 - r + r * a.cos(), y1 - r + r * a.sin()));
    }
    points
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
        self.path(points, width);
    }

    fn path(&self, points: Vec<Pos2>, width: f32) {
        self.painter.add(PathShape::line(points, self.stroke(width)));
    }

    fn closed(&self, points: &[(f32, f32)], width: f32) {
        let points = points.iter().map(|&p| self.at(p)).collect();
        self.painter.add(PathShape::closed_line(points, self.stroke(width)));
    }

    fn circle(&self, center: (f32, f32), radius: f32, width: f32) {
        self.painter.circle_stroke(self.at(center), radius * self.half, self.stroke(width));
    }

    fn fill_circle(&self, center: (f32, f32), radius: f32) {
        self.fill_circle_at(self.at(center), radius);
    }

    fn fill_circle_at(&self, center: Pos2, radius: f32) {
        self.painter.circle_filled(center, radius * self.half, self.color);
    }

    fn arc_points(&self, center: (f32, f32), radius: f32, from: f32, to: f32) -> Vec<Pos2> {
        theme::arc_points(self.at(center), radius * self.half, from, to, 24)
    }

    fn arc(&self, center: (f32, f32), radius: f32, from: f32, to: f32, width: f32) {
        let points = self.arc_points(center, radius, from, to);
        self.path(points, width);
    }

    /// A rising wavy line (warm air) at `x`, from `y0` (bottom) to `y1` (top).
    fn wave(&self, x: f32, y0: f32, y1: f32, width: f32) {
        let points = (0..=12)
            .map(|i| {
                let t = i as f32 / 12.0;
                let y = y0 + (y1 - y0) * t;
                self.at((x + 0.08 * (t * std::f32::consts::TAU * 1.5).sin(), y))
            })
            .collect();
        self.path(points, width);
        // Arrowhead.
        self.line(&[(x - 0.1, y1 + 0.1), (x, y1 - 0.02), (x + 0.1, y1 + 0.1)], width);
    }
}
