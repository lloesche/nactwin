//! The steering wheel with its two button pods and four scroll wheels (see `docs/dashboard.md`
//! for which unit owns which control).

use eframe::egui::{Align2, Color32, Pos2, Rect, Shape, Stroke, epaint::PathShape, vec2};

use super::controls::{ControlState, KeyLook};
use super::icons::{self, Icon};
use super::{Frame, theme};
use crate::events::{Key, Rotary, WheelButton};

const CENTER: (f32, f32) = (300.0, 655.0);
const RIM_RADIUS: f32 = 222.0;
const RIM_WIDTH: f32 = 46.0;

/// What a button shows.
#[derive(Clone, Copy)]
enum Face {
    Icon(Icon),
    Label(&'static str),
}

/// A pod's controls, as offsets from the wheel's centre: buttons (x, y, w, h) and rollers.
struct Pod {
    buttons: &'static [(WheelButton, Face, f32, f32, f32, f32)],
    roller: (Rotary, f32, f32, f32),
    outline: (f32, f32, f32, f32),
}

const PODS: [Pod; 4] = [
    // Left, upper: speed limiter / cruise control.
    Pod {
        buttons: &[
            (WheelButton::CruisePlus, Face::Icon(Icon::Plus), -176.0, -82.0, 34.0, 24.0),
            (WheelButton::CruisePause, Face::Icon(Icon::Pause), -136.0, -82.0, 34.0, 24.0),
            (WheelButton::CruiseMinus, Face::Icon(Icon::Minus), -176.0, -30.0, 34.0, 24.0),
            (WheelButton::CruiseMemory, Face::Label("MEM"), -136.0, -30.0, 34.0, 24.0),
        ],
        roller: (Rotary::LimitCruise, -156.0, -56.0, 46.0),
        outline: (-198.0, -100.0, 84.0, 88.0),
    },
    // Left, lower: driver assistance, cluster MODE, display.
    Pod {
        buttons: &[
            (WheelButton::DriverAssist, Face::Icon(Icon::DriverAssist), -156.0, 12.0, 44.0, 24.0),
            (WheelButton::Display, Face::Icon(Icon::Brightness), -156.0, 72.0, 44.0, 24.0),
        ],
        roller: (Rotary::Mode, -156.0, 42.0, 40.0),
        outline: (-190.0, -4.0, 68.0, 94.0),
    },
    // Right, upper: voice, volume, LIST.
    Pod {
        buttons: &[
            (WheelButton::Voice, Face::Icon(Icon::Voice), 136.0, -82.0, 34.0, 24.0),
            (WheelButton::VolumeUp, Face::Icon(Icon::Plus), 176.0, -82.0, 34.0, 24.0),
            (WheelButton::List, Face::Label("LIST"), 136.0, -30.0, 34.0, 24.0),
            (WheelButton::VolumeDown, Face::Icon(Icon::Minus), 176.0, -30.0, 34.0, 24.0),
        ],
        roller: (Rotary::Volume, 156.0, -56.0, 46.0),
        outline: (114.0, -100.0, 84.0, 88.0),
    },
    // Right, lower: source, scroll, phone.
    Pod {
        buttons: &[
            (WheelButton::Source, Face::Label("SRC"), 156.0, 12.0, 44.0, 24.0),
            (WheelButton::Call, Face::Icon(Icon::Phone), 156.0, 72.0, 44.0, 24.0),
        ],
        roller: (Rotary::Scroll, 156.0, 42.0, 40.0),
        outline: (122.0, -4.0, 68.0, 94.0),
    },
];

pub(super) fn draw(f: &Frame, controls: &mut ControlState) {
    let (cx, cy) = CENTER;
    let at = |dx: f32, dy: f32| f.pos(cx + dx, cy + dy);
    draw_frame(f, at(0.0, 0.0));
    draw_hub(f, at(0.0, 5.0));
    for pod in &PODS {
        draw_pod(f, controls, pod);
    }
}

/// Rim and spokes.
fn draw_frame(f: &Frame, c: Pos2) {
    let p = f.painter;
    let r = f.len(RIM_RADIUS);
    p.circle_stroke(
        c + vec2(0.0, f.len(8.0)),
        r,
        Stroke::new(f.len(RIM_WIDTH + 6.0), Color32::from_black_alpha(90)),
    );

    // Spokes, under the rim: left, right and the lower one.
    let inner = RIM_RADIUS - RIM_WIDTH / 2.0 + 4.0;
    for side in [-1.0, 1.0] {
        let edge = |dy: f32| (inner * inner - dy * dy).sqrt() * side;
        let spoke =
            [(side * 100.0, -24.0), (edge(-34.0), -34.0), (edge(74.0), 74.0), (side * 100.0, 64.0)];
        let points: Vec<Pos2> = spoke.iter().map(|&(x, y)| c + vec2(f.len(x), f.len(y))).collect();
        theme::gradient_polygon(p, &order_convex(points), theme::LEATHER_LIGHT, theme::LEATHER);

        // The chrome inserts along the spokes' lower edge.
        let chrome: Vec<Pos2> = [(108.0, 96.0), (150.0, 110.0), (188.0, 90.0)]
            .iter()
            .map(|&(x, y)| c + vec2(f.len(side * x), f.len(y)))
            .collect();
        p.add(PathShape::line(chrome.clone(), Stroke::new(f.len(13.0), theme::CHROME_DARK)));
        p.add(PathShape::line(chrome, Stroke::new(f.len(8.0), theme::CHROME_LIGHT)));
    }
    let lower = [(-46.0, 110.0), (46.0, 110.0), (64.0, inner + 6.0), (-64.0, inner + 6.0)];
    let lower: Vec<Pos2> = lower.iter().map(|&(x, y)| c + vec2(f.len(x), f.len(y))).collect();
    theme::gradient_polygon(p, &order_convex(lower), theme::LEATHER, theme::PIANO_BLACK);

    // Rim: leather, a soft highlight, the 12 o'clock marker.
    p.circle_stroke(c, r, Stroke::new(f.len(RIM_WIDTH), theme::LEATHER));
    for edge in [-1.0, 1.0] {
        let radius = r + edge * f.len(RIM_WIDTH / 2.0);
        p.circle_stroke(c, radius, Stroke::new(f.len(1.5), Color32::from_rgb(58, 58, 63)));
    }
    theme::arc(p, c, r + f.len(12.0), 195.0, 345.0, Stroke::new(f.len(6.0), theme::LEATHER_LIGHT));
    theme::arc(
        p,
        c,
        r - f.len(14.0),
        20.0,
        160.0,
        Stroke::new(f.len(3.0), Color32::from_rgb(20, 20, 22)),
    );
    theme::arc(p, c, r, 265.5, 274.5, Stroke::new(f.len(RIM_WIDTH), Color32::from_rgb(88, 88, 92)));
    // Stitching on the inner edge.
    let seam = r - f.len(RIM_WIDTH / 2.0 - 3.0);
    for k in 0..90 {
        let deg = k as f32 * 4.0;
        let a = theme::point_on(c, seam, deg);
        let b = theme::point_on(c, seam, deg + 1.6);
        p.line_segment([a, b], Stroke::new(f.len(1.0), theme::SEAM));
    }
}

/// Sorts points of a convex quad into polygon order around their centroid.
fn order_convex(mut points: Vec<Pos2>) -> Vec<Pos2> {
    let n = points.len() as f32;
    let centroid = points.iter().fold(Pos2::ZERO, |acc, p| acc + p.to_vec2() / n);
    points.sort_by(|a, b| {
        let angle = |p: &Pos2| (p.y - centroid.y).atan2(p.x - centroid.x);
        angle(a).total_cmp(&angle(b))
    });
    points
}

/// The airbag cover with a neutral emblem.
fn draw_hub(f: &Frame, c: Pos2) {
    let p = f.painter;
    let (a, b) = (f.len(108.0), f.len(120.0));
    let points: Vec<Pos2> = (0..72)
        .map(|k| {
            let t = (k as f32 * 5.0).to_radians();
            // A superellipse: a rounded, slightly square cover.
            let (cos, sin) = (t.cos(), t.sin());
            c + vec2(a * cos.signum() * cos.abs().powf(0.7), b * sin.signum() * sin.abs().powf(0.7))
        })
        .collect();
    p.add(Shape::convex_polygon(
        points.iter().map(|q| *q + vec2(0.0, f.len(5.0))).collect(),
        Color32::from_black_alpha(110),
        Stroke::NONE,
    ));
    theme::gradient_polygon(
        p,
        &points,
        Color32::from_rgb(48, 49, 53),
        Color32::from_rgb(24, 24, 27),
    );
    let mut outline = points;
    outline.push(outline[0]);
    p.add(PathShape::line(outline, Stroke::new(f.len(1.5), Color32::from_rgb(60, 61, 66))));

    let emblem = c - vec2(0.0, f.len(14.0));
    p.add(Shape::ellipse_stroke(
        emblem,
        vec2(f.len(30.0), f.len(13.0)),
        Stroke::new(f.len(5.0), theme::CHROME_DARK),
    ));
    p.add(Shape::ellipse_stroke(
        emblem,
        vec2(f.len(30.0), f.len(13.0)),
        Stroke::new(f.len(2.5), theme::CHROME_LIGHT),
    ));
    theme::text(
        p,
        c + vec2(0.0, f.len(92.0)),
        Align2::CENTER_CENTER,
        "AIRBAG",
        f.len(9.0),
        Color32::from_rgb(70, 71, 76),
    );
}

fn draw_pod(f: &Frame, controls: &mut ControlState, pod: &Pod) {
    let p = f.painter;
    let (cx, cy) = CENTER;
    let (x, y, w, h) = pod.outline;
    let body = f.rect(cx + x, cy + y, w, h);
    p.rect_filled(
        body.translate(vec2(0.0, f.len(3.0))),
        f.len(12.0),
        Color32::from_black_alpha(120),
    );
    p.rect_filled(body, f.len(12.0), Color32::from_rgb(18, 18, 20));
    p.rect_stroke(
        body,
        f.len(12.0),
        Stroke::new(f.len(1.0), theme::SEAM),
        eframe::egui::StrokeKind::Inside,
    );

    for &(button, face, bx, by, bw, bh) in pod.buttons {
        let rect = f.centered(cx + bx, cy + by, bw, bh);
        let look = controls.key(f.ui, rect, Key::Wheel(button), f.input);
        draw_button(f, rect, face, look);
    }

    let (rotary, rx, ry, rw) = pod.roller;
    let rect = f.centered(cx + rx, cy + ry, rw, 18.0);
    let position =
        controls.rotary(f.ui, rect.expand(f.len(4.0)), rotary, f.canvas.len(1.0), f.input);
    draw_roller(f, rect, position, f.ui.rect_contains_pointer(rect.expand(f.len(4.0))));
}

fn draw_button(f: &Frame, rect: Rect, face: Face, look: KeyLook) {
    let p = f.painter;
    let fill = if look.held {
        theme::PLASTIC_PRESSED
    } else if look.hovered {
        theme::lighten(theme::PLASTIC, 0.08)
    } else {
        theme::PLASTIC
    };
    p.rect_filled(rect, f.len(5.0), fill);
    // A sliver of light along the top edge.
    p.line_segment(
        [
            rect.left_top() + vec2(f.len(4.0), f.len(1.0)),
            rect.right_top() + vec2(-f.len(4.0), f.len(1.0)),
        ],
        Stroke::new(f.len(1.0), Color32::from_white_alpha(22)),
    );
    let color = if look.held { theme::ACCENT } else { theme::KEY_SYMBOL };
    match face {
        Face::Icon(icon) => icons::draw(p, icon, rect.center(), rect.height() * 0.62, color),
        Face::Label(label) => {
            theme::text(p, rect.center(), Align2::CENTER_CENTER, label, rect.height() * 0.42, color)
        }
    }
}

/// A knurled thumb wheel whose ridges move as it turns.
fn draw_roller(f: &Frame, rect: Rect, position: i32, hovered: bool) {
    let p = f.painter;
    p.rect_filled(rect.expand(f.len(2.0)), f.len(4.0), Color32::from_rgb(8, 8, 9));
    let base = if hovered { Color32::from_rgb(70, 72, 78) } else { Color32::from_rgb(52, 54, 58) };
    theme::vertical_gradient(p, rect, base, Color32::from_rgb(20, 20, 22));
    let pitch = f.len(4.0);
    let offset = (position as f32 * pitch * 0.5).rem_euclid(pitch);
    let mut y = rect.top() + offset;
    while y < rect.bottom() {
        p.line_segment(
            [Pos2::new(rect.left() + f.len(2.0), y), Pos2::new(rect.right() - f.len(2.0), y)],
            Stroke::new(f.len(1.0), Color32::from_rgb(14, 14, 16)),
        );
        y += pitch;
    }
}
