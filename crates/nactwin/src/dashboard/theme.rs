//! Colours and drawing helpers shared by the cockpit's parts.

use eframe::egui::{
    Align2, Color32, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, Vec2, epaint::PathShape,
    vec2,
};

// Dashboard materials.
pub const DASH_TOP: Color32 = Color32::from_rgb(30, 31, 35);
pub const DASH_BOTTOM: Color32 = Color32::from_rgb(16, 17, 19);
pub const HOOD: Color32 = Color32::from_rgb(22, 23, 26);
pub const PIANO_BLACK: Color32 = Color32::from_rgb(12, 13, 15);
pub const GLASS: Color32 = Color32::from_rgb(4, 5, 7);
pub const LEATHER: Color32 = Color32::from_rgb(26, 26, 28);
pub const LEATHER_LIGHT: Color32 = Color32::from_rgb(44, 44, 47);
pub const PLASTIC: Color32 = Color32::from_rgb(34, 35, 38);
pub const PLASTIC_PRESSED: Color32 = Color32::from_rgb(58, 60, 66);
pub const CHROME_LIGHT: Color32 = Color32::from_rgb(222, 226, 232);
pub const CHROME_DARK: Color32 = Color32::from_rgb(120, 124, 132);
pub const SEAM: Color32 = Color32::from_rgb(56, 57, 61);

// Lettering and lights.
pub const KEY_SYMBOL: Color32 = Color32::from_rgb(214, 218, 224);
pub const KEY_SYMBOL_DIM: Color32 = Color32::from_rgb(150, 154, 160);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(130, 136, 146);
pub const ACCENT: Color32 = Color32::from_rgb(64, 190, 210);
pub const ACCENT_DARK: Color32 = Color32::from_rgb(30, 128, 150);
pub const WARNING_RED: Color32 = Color32::from_rgb(232, 52, 44);
pub const INDICATOR_GREEN: Color32 = Color32::from_rgb(70, 200, 90);
pub const AMBER: Color32 = Color32::from_rgb(244, 160, 40);

// The NAC's own look (teal status bar over a dark screen).
pub const NAC_BAR_TOP: Color32 = Color32::from_rgb(78, 196, 214);
pub const NAC_BAR_BOTTOM: Color32 = Color32::from_rgb(40, 150, 172);
pub const NAC_SCREEN_TOP: Color32 = Color32::from_rgb(20, 24, 30);
pub const NAC_SCREEN_BOTTOM: Color32 = Color32::from_rgb(8, 10, 13);

/// A rectangle with a vertical colour gradient.
pub fn vertical_gradient(painter: &Painter, rect: Rect, top: Color32, bottom: Color32) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    painter.add(Shape::mesh(mesh));
}

/// A convex polygon whose colour fades from `top` to `bottom`.
pub fn gradient_polygon(painter: &Painter, points: &[Pos2], top: Color32, bottom: Color32) {
    if points.len() < 3 {
        return;
    }
    let (min_y, max_y) =
        points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.y), hi.max(p.y)));
    let span = (max_y - min_y).max(1.0);
    let mut mesh = Mesh::default();
    for p in points {
        mesh.colored_vertex(*p, top.lerp_to_gamma(bottom, (p.y - min_y) / span));
    }
    for i in 1..points.len() as u32 - 1 {
        mesh.add_triangle(0, i, i + 1);
    }
    painter.add(Shape::mesh(mesh));
}

/// A rounded rectangle as a polygon (any radius, unlike egui's 8-bit corner radii).
pub fn rounded_rect_points(rect: Rect, radius: f32) -> Vec<Pos2> {
    let r = radius.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let corners = [
        (rect.right_bottom() - vec2(r, r), 0.0),
        (rect.left_bottom() + vec2(r, -r), 90.0),
        (rect.left_top() + vec2(r, r), 180.0),
        (rect.right_top() + vec2(-r, r), 270.0),
    ];
    let mut points = Vec::with_capacity(4 * 9);
    for (center, start) in corners {
        for step in 0..=8 {
            let angle = (start + step as f32 * 90.0 / 8.0_f32).to_radians();
            points.push(center + r * Vec2::angled(angle));
        }
    }
    points
}

/// Points along a circular arc (angles in degrees, clockwise from 3 o'clock on screen).
pub fn arc_points(
    center: Pos2,
    radius: f32,
    from_deg: f32,
    to_deg: f32,
    steps: usize,
) -> Vec<Pos2> {
    (0..=steps)
        .map(|i| {
            let deg = from_deg + (to_deg - from_deg) * i as f32 / steps as f32;
            center + radius * Vec2::angled(deg.to_radians())
        })
        .collect()
}

pub fn arc(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    from_deg: f32,
    to_deg: f32,
    stroke: Stroke,
) {
    let steps = ((to_deg - from_deg).abs() / 4.0).ceil().max(2.0) as usize;
    painter.add(PathShape::line(arc_points(center, radius, from_deg, to_deg, steps), stroke));
}

/// A chrome strip: a bright line with a darker shadow below it.
pub fn chrome_line(painter: &Painter, points: Vec<Pos2>, width: f32) {
    let shadow: Vec<Pos2> = points.iter().map(|p| *p + vec2(0.0, width * 0.6)).collect();
    painter.add(PathShape::line(shadow, Stroke::new(width, CHROME_DARK)));
    painter.add(PathShape::line(points, Stroke::new(width * 0.7, CHROME_LIGHT)));
}

pub fn text(painter: &Painter, pos: Pos2, anchor: Align2, text: &str, size: f32, color: Color32) {
    painter.text(pos, anchor, text, FontId::proportional(size), color);
}

/// Monospace digits keep numbers from jittering as they change.
pub fn digits(painter: &Painter, pos: Pos2, anchor: Align2, text: &str, size: f32, color: Color32) {
    painter.text(pos, anchor, text, FontId::monospace(size), color);
}

/// Lightens a colour towards white.
pub fn lighten(color: Color32, amount: f32) -> Color32 {
    color.lerp_to_gamma(Color32::WHITE, amount)
}

pub fn point_on(center: Pos2, radius: f32, deg: f32) -> Pos2 {
    center + radius * Vec2::angled(deg.to_radians())
}
