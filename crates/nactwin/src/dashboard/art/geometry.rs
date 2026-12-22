//! Plane geometry for the artwork: affine maps, paths, and what can be asked of a path — its
//! bounds, and whether it contains a point.

use eframe::egui::{Pos2, Rect, Vec2, pos2};

/// An affine map `(x, y) ↦ (a·x + c·y + e, b·x + d·y + f)`, SVG's `matrix(a b c d e f)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Affine {
    pub const IDENTITY: Affine = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub const fn from_array([a, b, c, d, e, f]: [f32; 6]) -> Self {
        Affine { a, b, c, d, e, f }
    }

    /// Clockwise rotation by `clockwise_degrees` around `pivot` in scene coordinates (+Y down).
    pub fn rotation_around(pivot: Pos2, clockwise_degrees: f32) -> Self {
        let (sin, cos) = f64::from(clockwise_degrees).to_radians().sin_cos();
        let (x, y) = (f64::from(pivot.x), f64::from(pivot.y));
        Affine::from_array([
            cos as f32,
            sin as f32,
            (-sin) as f32,
            cos as f32,
            (x - cos * x + sin * y) as f32,
            (y - sin * x - cos * y) as f32,
        ])
    }

    pub fn apply(&self, p: Pos2) -> Pos2 {
        pos2(self.a * p.x + self.c * p.y + self.e, self.b * p.x + self.d * p.y + self.f)
    }

    /// This map followed by `outer`.
    pub fn then(&self, outer: &Affine) -> Affine {
        Affine {
            a: outer.a * self.a + outer.c * self.b,
            b: outer.b * self.a + outer.d * self.b,
            c: outer.a * self.c + outer.c * self.d,
            d: outer.b * self.c + outer.d * self.d,
            e: outer.a * self.e + outer.c * self.f + outer.e,
            f: outer.b * self.e + outer.d * self.f + outer.f,
        }
    }

    /// How much the map scales lengths on average: the square root of its area scale. Exact for
    /// a uniform scale, which is what places the artwork's parts.
    pub fn length_scale(&self) -> f32 {
        (self.a * self.d - self.b * self.c).abs().sqrt()
    }
}

/// One drawing command, in absolute coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Segment {
    MoveTo(Pos2),
    LineTo(Pos2),
    QuadTo(Pos2, Pos2),
    CubicTo(Pos2, Pos2, Pos2),
    Close,
}

impl Segment {
    fn map(self, f: impl Fn(Pos2) -> Pos2) -> Segment {
        match self {
            Segment::MoveTo(p) => Segment::MoveTo(f(p)),
            Segment::LineTo(p) => Segment::LineTo(f(p)),
            Segment::QuadTo(c, p) => Segment::QuadTo(f(c), f(p)),
            Segment::CubicTo(c1, c2, p) => Segment::CubicTo(f(c1), f(c2), f(p)),
            Segment::Close => Segment::Close,
        }
    }
}

/// A path: subpaths of lines and Bézier curves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path {
    pub segments: Vec<Segment>,
}

/// Lines per Bézier curve when a path is flattened for hit tests.
const CURVE_STEPS: usize = 12;

impl Path {
    pub fn map_points(&self, f: impl Fn(Pos2) -> Pos2) -> Path {
        Path { segments: self.segments.iter().map(|s| s.map(&f)).collect() }
    }

    pub fn transformed(&self, m: &Affine) -> Path {
        self.map_points(|p| m.apply(p))
    }

    /// The bounds of all its points, control points included: a box the path is sure to lie in.
    pub fn bounds(&self) -> Rect {
        let mut bounds = Rect::NOTHING;
        for segment in &self.segments {
            let points: &[Pos2] = match segment {
                Segment::MoveTo(p) | Segment::LineTo(p) => &[*p],
                Segment::QuadTo(c, p) => &[*c, *p],
                Segment::CubicTo(c1, c2, p) => &[*c1, *c2, *p],
                Segment::Close => &[],
            };
            for &p in points {
                bounds.extend_with(p);
            }
        }
        bounds
    }

    /// The path as closed polygons, its curves replaced by short lines.
    pub fn flatten(&self) -> Vec<Vec<Pos2>> {
        let mut rings: Vec<Vec<Pos2>> = Vec::new();
        let mut ring: Vec<Pos2> = Vec::new();
        for segment in &self.segments {
            let last = ring.last().copied().unwrap_or(Pos2::ZERO);
            match *segment {
                Segment::MoveTo(p) => {
                    if ring.len() > 1 {
                        rings.push(std::mem::take(&mut ring));
                    }
                    ring = vec![p];
                }
                Segment::LineTo(p) => ring.push(p),
                Segment::QuadTo(c, p) => ring.extend((1..=CURVE_STEPS).map(|k| {
                    let t = k as f32 / CURVE_STEPS as f32;
                    lerp(lerp(last, c, t), lerp(c, p, t), t)
                })),
                Segment::CubicTo(c1, c2, p) => ring.extend((1..=CURVE_STEPS).map(|k| {
                    let t = k as f32 / CURVE_STEPS as f32;
                    let (a, b, c) = (lerp(last, c1, t), lerp(c1, c2, t), lerp(c2, p, t));
                    lerp(lerp(a, b, t), lerp(b, c, t), t)
                })),
                Segment::Close => {
                    if ring.len() > 1 {
                        let start = ring[0];
                        rings.push(std::mem::take(&mut ring));
                        ring.push(start);
                    }
                }
            }
        }
        if ring.len() > 1 {
            rings.push(ring);
        }
        rings
    }
}

fn lerp(a: Pos2, b: Pos2, t: f32) -> Pos2 {
    a + (b - a) * t
}

/// A path flattened for hit tests: closed polygons, filled by the non-zero rule.
#[derive(Clone, Debug, PartialEq)]
pub struct Outline {
    rings: Vec<Vec<Pos2>>,
}

impl Outline {
    /// An already flattened contour in scene coordinates.
    pub fn polygon(points: Vec<Pos2>) -> Self {
        Self { rings: vec![points] }
    }

    pub fn new(path: &Path) -> Self {
        Outline { rings: path.flatten() }
    }

    /// Whether `p` is inside, or no farther than `tolerance` from the edge.
    pub fn contains(&self, p: Pos2, tolerance: f32) -> bool {
        self.winding(p) != 0
            || (tolerance > 0.0
                && self.edges().any(|(a, b)| distance_to_segment(p, a, b) <= tolerance))
    }

    /// Every edge, each ring closed.
    fn edges(&self) -> impl Iterator<Item = (Pos2, Pos2)> + '_ {
        self.rings
            .iter()
            .flat_map(|ring| ring.iter().zip(ring.iter().cycle().skip(1)).map(|(&a, &b)| (a, b)))
    }

    /// The winding number of the outline around `p`.
    fn winding(&self, p: Pos2) -> i32 {
        let side = |a: Pos2, b: Pos2| (b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y);
        self.edges().fold(0, |winding, (a, b)| {
            if a.y <= p.y && b.y > p.y && side(a, b) > 0.0 {
                winding + 1
            } else if a.y > p.y && b.y <= p.y && side(a, b) < 0.0 {
                winding - 1
            } else {
                winding
            }
        })
    }
}

fn distance_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab: Vec2 = b - a;
    let t =
        if ab.length_sq() > 0.0 { ((p - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
    p.distance(a + ab * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Path {
        Path {
            segments: vec![
                Segment::MoveTo(pos2(0.0, 0.0)),
                Segment::LineTo(pos2(10.0, 0.0)),
                Segment::LineTo(pos2(10.0, 10.0)),
                Segment::LineTo(pos2(0.0, 10.0)),
                Segment::Close,
            ],
        }
    }

    #[test]
    fn affine_maps_compose_like_svg_matrices() {
        let scale = Affine::from_array([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
        let shift = Affine::from_array([1.0, 0.0, 0.0, 1.0, 5.0, -1.0]);
        assert_eq!(scale.then(&shift).apply(pos2(1.0, 1.0)), pos2(7.0, 1.0));
        assert_eq!(shift.then(&scale).apply(pos2(1.0, 1.0)), pos2(12.0, 0.0));
        assert_eq!(Affine::from_array([0.98, 0.0, 0.0, 0.98, -40.0, 0.0]).length_scale(), 0.98);
        let rotate = Affine::from_array([0.0, 1.0, -1.0, 0.0, 0.0, 0.0]);
        assert_eq!(rotate.apply(pos2(1.0, 0.0)), pos2(0.0, 1.0));
        let pivot = pos2(10.0, 20.0);
        let cw90 = Affine::rotation_around(pivot, 90.0);
        assert!(cw90.apply(pivot).distance(pivot) < 1e-5);
        assert!(cw90.apply(pos2(15.0, 20.0)).distance(pos2(10.0, 25.0)) < 1e-5);
        assert!(cw90.apply(pos2(10.0, 15.0)).distance(pos2(15.0, 20.0)) < 1e-5);
    }

    #[test]
    fn outlines_contain_their_inside_and_a_margin() {
        let outline = Outline::new(&square());
        assert!(outline.contains(pos2(5.0, 5.0), 0.0));
        assert!(!outline.contains(pos2(11.0, 5.0), 0.0));
        assert!(outline.contains(pos2(11.0, 5.0), 1.5));
        assert!(!outline.contains(pos2(-5.0, 5.0), 1.5));
    }

    #[test]
    fn curves_are_followed() {
        // A half disc: the quadratic's control point pulls the edge out to y = 10.
        let path = Path {
            segments: vec![
                Segment::MoveTo(pos2(0.0, 0.0)),
                Segment::QuadTo(pos2(10.0, 20.0), pos2(20.0, 0.0)),
                Segment::Close,
            ],
        };
        let outline = Outline::new(&path);
        assert!(outline.contains(pos2(10.0, 9.0), 0.0));
        assert!(!outline.contains(pos2(10.0, 11.0), 0.0));
        assert_eq!(path.bounds().max.y, 20.0, "bounds include control points");
        let moved = path.transformed(&Affine::from_array([1.0, 0.0, 0.0, 1.0, 100.0, 0.0]));
        assert!(Outline::new(&moved).contains(pos2(110.0, 5.0), 0.0));
    }
}
