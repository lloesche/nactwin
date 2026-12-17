//! Drawing helpers shared by the cockpit's parts: gradients, rings and arcs built from meshes, and
//! lettering. Angles are in degrees, clockwise from 3 o'clock (screen coordinates, y down).

use eframe::egui::{
    Align2, Color32, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, Vec2, epaint::PathShape,
    vec2,
};

use super::theme;

/// Segments per full circle for meshes and arcs.
const CIRCLE_SEGMENTS: usize = 96;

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

/// A polygon whose colour fades from `top` to `bottom`: any simple polygon (its outline does not
/// cross itself), convex or not, in either winding.
pub fn gradient_polygon(painter: &Painter, points: &[Pos2], top: Color32, bottom: Color32) {
    let (min_y, max_y) =
        points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.y), hi.max(p.y)));
    let span = (max_y - min_y).max(1.0);
    let mut mesh = Mesh::default();
    for p in points {
        mesh.colored_vertex(*p, top.lerp_to_gamma(bottom, (p.y - min_y) / span));
    }
    for [a, b, c] in triangulate(points) {
        mesh.add_triangle(a, b, c);
    }
    painter.add(Shape::mesh(mesh));
}

/// A polygon in one colour (any shape [`gradient_polygon`] can fill).
pub fn fill_polygon(painter: &Painter, points: &[Pos2], color: Color32) {
    gradient_polygon(painter, points, color, color);
}

/// Twice the signed area of a polygon: positive if it winds clockwise on screen (y down).
fn signed_area2(points: &[Pos2]) -> f32 {
    let n = points.len();
    (0..n)
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % n]);
            a.x * b.y - b.x * a.y
        })
        .sum()
}

/// Triangles that fill a simple polygon, as indices into `points`, by ear clipping: each step
/// cuts off a corner that turns the polygon's way and holds no other corner.
fn triangulate(points: &[Pos2]) -> Vec<[u32; 3]> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    let winding = signed_area2(points).signum();
    // Positive when a → b → c turns the polygon's way.
    let turn = |a: Pos2, b: Pos2, c: Pos2| {
        let (u, v) = (b - a, c - a);
        (u.x * v.y - u.y * v.x) * winding
    };
    let mut corners: Vec<usize> = (0..n).collect();
    let mut triangles = Vec::with_capacity(n - 2);
    let (mut i, mut misses) = (0, 0);
    while corners.len() > 3 {
        let m = corners.len();
        i %= m;
        let (ia, ib, ic) = (corners[(i + m - 1) % m], corners[i], corners[(i + 1) % m]);
        let (a, b, c) = (points[ia], points[ib], points[ic]);
        let holds_another = || {
            corners.iter().any(|&k| {
                let p = points[k];
                ![ia, ib, ic].contains(&k)
                    && turn(a, b, p) > 0.0
                    && turn(b, c, p) > 0.0
                    && turn(c, a, p) > 0.0
            })
        };
        // A flat corner (the outline runs straight on, or doubles back on itself, or repeats a
        // point: no turn beyond rounding) encloses nothing and goes without a triangle.
        let flat = turn(a, b, c).abs() <= f32::EPSILON * (b - a).length() * (c - b).length();
        if flat || (turn(a, b, c) > 0.0 && !holds_another()) {
            if !flat {
                triangles.push([ia, ib, ic].map(|k| k as u32));
            }
            corners.remove(i);
            misses = 0;
        } else if misses > m {
            // A full round without an ear: the outline crosses itself. Drop the corner without a
            // triangle rather than paint outside the shape.
            corners.remove(i);
            misses = 0;
        } else {
            i += 1;
            misses += 1;
        }
    }
    triangles.push([corners[0], corners[1], corners[2]].map(|k| k as u32));
    triangles
}

/// A band between two lines of matching points, `inner[k]` across from `outer[k]`, coloured
/// point by point by `shade(k)` (inner side, outer side): a curved ring of any shape.
pub fn band(
    painter: &Painter,
    inner: &[Pos2],
    outer: &[Pos2],
    shade: impl Fn(usize) -> (Color32, Color32),
) {
    assert_eq!(inner.len(), outer.len(), "matching points");
    let mut mesh = Mesh::default();
    for (k, (i, o)) in inner.iter().zip(outer).enumerate() {
        let (ci, co) = shade(k);
        mesh.colored_vertex(*i, ci);
        mesh.colored_vertex(*o, co);
    }
    for k in 0..inner.len().saturating_sub(1) as u32 {
        let i = 2 * k;
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i + 1, i + 2, i + 3);
    }
    painter.add(Shape::mesh(mesh));
}

/// A polygon with its corners rounded off by `radius` (at most half of each adjacent edge).
pub fn rounded_polygon(points: &[Pos2], radius: f32) -> Vec<Pos2> {
    let n = points.len();
    let mut rounded = Vec::with_capacity(n * (CORNER_STEPS + 1));
    for i in 0..n {
        let (prev, corner, next) = (points[(i + n - 1) % n], points[i], points[(i + 1) % n]);
        rounded.extend(fillet(prev, corner, next, radius, CORNER_STEPS));
    }
    rounded.dedup_by(|a, b| a.distance(*b) < 1e-3);
    rounded
}

/// Segments in a small rounded corner (a key's or a pod's); large sweeps use [`FILLET_STEPS`].
pub const CORNER_STEPS: usize = 6;
/// Segments in a large fillet, such as the console's bends.
pub const FILLET_STEPS: usize = 12;

/// The rounded corner at `corner` between the edges towards `prev` and `next`: a curve from
/// `radius` before the corner to `radius` after it (at most half of either edge).
pub fn fillet(prev: Pos2, corner: Pos2, next: Pos2, radius: f32, steps: usize) -> Vec<Pos2> {
    let toward = |to: Pos2| {
        let edge = to - corner;
        corner + edge.normalized() * radius.min(edge.length() / 2.0)
    };
    bezier(toward(prev), corner, toward(next), steps)
}

/// The points moved by `offset`: a shadow's outline.
pub fn translated(points: &[Pos2], offset: Vec2) -> Vec<Pos2> {
    points.iter().map(|p| *p + offset).collect()
}

/// The outline of a closed polygon.
pub fn outline(painter: &Painter, points: &[Pos2], stroke: Stroke) {
    painter.add(PathShape::closed_line(points.to_vec(), stroke));
}

/// A rounded rectangle as a polygon (any radius, unlike egui's 8-bit corner radii), clockwise
/// from the bottom-right corner.
pub fn rounded_rect_points(rect: Rect, radius: f32) -> Vec<Pos2> {
    let r = radius.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let corners = [
        (rect.right_bottom() - vec2(r, r), 0.0),
        (rect.left_bottom() + vec2(r, -r), 90.0),
        (rect.left_top() + vec2(r, r), 180.0),
        (rect.right_top() + vec2(-r, r), 270.0),
    ];
    let mut points: Vec<Pos2> = corners
        .iter()
        .flat_map(|&(center, start)| arc_points(center, r, start, start + 90.0, 8))
        .collect();
    // With the radius at half the height or width, neighbouring corners share their end points;
    // repeated points would make an outline's joins spike.
    points.dedup_by(|a, b| a.distance(*b) < 1e-3);
    points
}

/// Points along a circular arc.
pub fn arc_points(
    center: Pos2,
    radius: f32,
    from_deg: f32,
    to_deg: f32,
    steps: usize,
) -> Vec<Pos2> {
    (0..=steps)
        .map(|i| point_on(center, radius, from_deg + (to_deg - from_deg) * i as f32 / steps as f32))
        .collect()
}

/// Points along a quadratic Bézier curve from `a` to `b`, pulled towards `control`: a fillet
/// between two straight edges that meet at `control`.
pub fn bezier(a: Pos2, control: Pos2, b: Pos2, steps: usize) -> Vec<Pos2> {
    (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            (a.to_vec2() * u * u + control.to_vec2() * 2.0 * u * t + b.to_vec2() * t * t).to_pos2()
        })
        .collect()
}

/// A ring between two radii whose colour follows the angle, e.g. a chrome bezel catching light.
pub fn ring(
    painter: &Painter,
    center: Pos2,
    inner: f32,
    outer: f32,
    shade: impl Fn(f32) -> Color32,
) {
    elliptic_ring(painter, center, vec2(inner, inner), vec2(outer, outer), (0.0, 360.0), shade);
}

/// A piece of an elliptic ring between the radii (x, y) `inner` and `outer`, over the angles
/// `from` to `to`, whose colour follows the angle.
pub fn elliptic_ring(
    painter: &Painter,
    center: Pos2,
    inner: Vec2,
    outer: Vec2,
    (from, to): (f32, f32),
    shade: impl Fn(f32) -> Color32,
) {
    let steps = ((to - from).abs() / 360.0 * CIRCLE_SEGMENTS as f32).ceil().max(1.0) as usize;
    let degrees: Vec<f32> =
        (0..=steps).map(|k| from + (to - from) * k as f32 / steps as f32).collect();
    let line = |radii| degrees.iter().map(|&deg| ellipse_point(center, radii, deg)).collect();
    let (inner, outer): (Vec<Pos2>, Vec<Pos2>) = (line(inner), line(outer));
    band(painter, &inner, &outer, |k| (shade(degrees[k]), shade(degrees[k])));
}

/// A disc fading from `middle` at its centre to `rim` at its edge, shifted by `offset` (a
/// fraction of the radius) so a domed or dished cap catches light off-centre.
pub fn disc(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    middle: Color32,
    rim: Color32,
    offset: Vec2,
) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center + offset * radius, middle);
    for k in 0..=CIRCLE_SEGMENTS {
        let deg = k as f32 * 360.0 / CIRCLE_SEGMENTS as f32;
        mesh.colored_vertex(point_on(center, radius, deg), rim);
    }
    for k in 1..=CIRCLE_SEGMENTS as u32 {
        mesh.add_triangle(0, k, k + 1);
    }
    painter.add(Shape::mesh(mesh));
}

/// The shade of polished metal around a ring lit from above: bright at the top and, reflected,
/// at the bottom, darker at the sides. `deg` as for [`ring`].
pub fn chrome_at(deg: f32, dark: Color32, light: Color32) -> Color32 {
    // Highlights at about 11 and 5 o'clock (240° and 60°).
    let t = 0.5 + 0.5 * (2.0 * (deg - 240.0)).to_radians().cos();
    dark.lerp_to_gamma(light, t.powf(0.7))
}

/// A bright chrome ring, as on the START/STOP button and the knob.
pub fn chrome_ring(painter: &Painter, center: Pos2, inner: f32, outer: f32) {
    ring(painter, center, inner, outer, |deg| {
        chrome_at(deg, theme::CHROME_DARK, theme::CHROME_LIGHT)
    });
}

/// A polished strip along `points`: a darker body with a bright core.
pub fn chrome_strip(painter: &Painter, points: Vec<Pos2>, width: f32) {
    painter.add(PathShape::line(points.clone(), Stroke::new(width, theme::CHROME_DARK)));
    painter.add(PathShape::line(points, Stroke::new(width * 0.62, theme::CHROME_LIGHT)));
}

pub fn text(painter: &Painter, pos: Pos2, anchor: Align2, text: &str, size: f32, color: Color32) {
    painter.text(pos, anchor, text, FontId::proportional(size), color);
}

/// Heavier lettering than the light default font: the text drawn three times, a hair apart.
pub fn bold_text(
    painter: &Painter,
    pos: Pos2,
    anchor: Align2,
    text: &str,
    size: f32,
    color: Color32,
) {
    let weight = size * 0.035;
    for dx in [-weight, 0.0, weight] {
        painter.text(pos + vec2(dx, 0.0), anchor, text, FontId::proportional(size), color);
    }
}

/// Monospace digits keep numbers from jittering as they change.
pub fn digits(painter: &Painter, pos: Pos2, anchor: Align2, text: &str, size: f32, color: Color32) {
    painter.text(pos, anchor, text, FontId::monospace(size), color);
}

/// Lightens a colour towards white.
pub fn lighten(color: Color32, amount: f32) -> Color32 {
    color.lerp_to_gamma(Color32::WHITE, amount)
}

/// The point at the parametric angle `deg` on the ellipse with the radii (x, y) `radii`.
pub fn ellipse_point(center: Pos2, radii: Vec2, deg: f32) -> Pos2 {
    center + Vec2::angled(deg.to_radians()) * radii
}

pub fn point_on(center: Pos2, radius: f32, deg: f32) -> Pos2 {
    center + radius * Vec2::angled(deg.to_radians())
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    #[test]
    fn rounded_rect_stays_inside() {
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(100.0, 40.0));
        let points = rounded_rect_points(rect, 30.0);
        assert!(points.iter().all(|p| rect.expand(1e-3).contains(*p)));
        // The radius is capped at half the height: the left and right ends are half circles.
        assert!(points.iter().any(|p| (p.x - 10.0).abs() < 1e-3 && (p.y - 40.0).abs() < 1e-3));
    }

    #[test]
    fn curves_pass_through_their_ends() {
        let (a, c, b) = (pos2(0.0, 10.0), pos2(0.0, 0.0), pos2(10.0, 0.0));
        let fillet = bezier(a, c, b, 8);
        assert_eq!((fillet[0], fillet[8]), (a, b));
        let square = [pos2(0.0, 0.0), pos2(10.0, 0.0), pos2(10.0, 10.0), pos2(0.0, 10.0)];
        let rounded = rounded_polygon(&square, 3.0);
        // Each corner is cut off, starting and ending 3 from it along its edges.
        assert!(rounded.contains(&pos2(3.0, 0.0)) && rounded.contains(&pos2(0.0, 3.0)));
        assert!(!rounded.contains(&pos2(0.0, 0.0)));
    }

    /// The triangles of a polygon cover exactly its area, also where its centroid cannot see
    /// the whole outline.
    #[test]
    fn triangulation_covers_concave_shapes() {
        let hook = [(0.0, 0.0), (30.0, 0.0), (30.0, 30.0), (0.0, 30.0), (0.0, 20.0)];
        let hook: Vec<Pos2> = hook
            .iter()
            .chain(&[(20.0, 20.0), (20.0, 10.0), (0.0, 10.0)])
            .map(|&(x, y)| pos2(x, y))
            .collect();
        for points in [hook.clone(), hook.iter().rev().copied().collect()] {
            let triangles = triangulate(&points);
            assert_eq!(triangles.len(), points.len() - 2);
            let covered = covered(&points, &triangles);
            assert!((covered - signed_area2(&points).abs()).abs() < 1e-3, "{covered}");
        }
    }

    /// Corners that enclose nothing (straight on, a repeated point) go without a triangle, and
    /// the rest still covers the shape.
    #[test]
    fn triangulation_skips_flat_corners() {
        // A square with a point midway along its first edge and one corner given twice.
        let square = [(5.0, 0.0), (10.0, 0.0), (10.0, 10.0), (10.0, 10.0), (0.0, 10.0), (0.0, 0.0)];
        let points: Vec<Pos2> = square.iter().map(|&(x, y)| pos2(x, y)).collect();
        let triangles = triangulate(&points);
        assert_eq!(triangles.len(), 2, "{triangles:?}");
        assert!((covered(&points, &triangles) - 200.0).abs() < 1e-3);
    }

    /// An outline that doubles back on itself (a spike along an edge) fills only the shape.
    #[test]
    fn triangulation_ignores_spikes() {
        let spiked = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (4.0, 10.0), (8.0, 10.0), (0.0, 10.0)];
        let points: Vec<Pos2> = spiked.iter().map(|&(x, y)| pos2(x, y)).collect();
        assert!((covered(&points, &triangulate(&points)) - 200.0).abs() < 1e-3);
    }

    /// Twice the area the triangles cover.
    fn covered(points: &[Pos2], triangles: &[[u32; 3]]) -> f32 {
        triangles.iter().map(|t| signed_area2(&t.map(|k| points[k as usize])).abs()).sum()
    }

    #[test]
    fn chrome_is_brightest_at_the_highlights() {
        let (dark, light) = (Color32::BLACK, Color32::WHITE);
        assert_eq!(chrome_at(240.0, dark, light), light);
        assert_eq!(chrome_at(60.0, dark, light), light);
        assert_eq!(chrome_at(150.0, dark, light), dark);
    }
}
