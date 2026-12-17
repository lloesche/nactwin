//! The wheel's shapes, traced from a straight-on photo of it, 1200 pixels square with the rim
//! 1071 pixels across: points are photo pixels from the wheel's centre, x right and y down (the
//! wheel's units). The hub and the pods stand nearer the camera than the rim, so the photo
//! shows them shifted sideways by up to 10 pixels; the tables take that back out, as the wheel
//! is symmetric. They hold the left side; the right side mirrors them.

use eframe::egui::{Rect, pos2};

/// A traced outline: points in wheel units.
pub(super) type Outline = &'static [(f32, f32)];

/// The rim's outer and inner edge: radii every `RIM_STEP` degrees over its left half, from
/// 6 o'clock (90°) round to 12 o'clock (270°), angles clockwise from 3 o'clock. The wheel is a
/// rounded square more than a circle: widest towards its lower corners. Its inner edge shows
/// only along the openings above and below the hub; elsewhere the spokes cover it.
const RIM_STEP: f32 = 10.0;
/// A half-rim table: one radius every `RIM_STEP` degrees over 180°, both ends included.
pub(super) type RimTable = [f32; (180.0 / RIM_STEP) as usize + 1];
pub(super) const RIM_OUTER: RimTable = [
    502.8, 508.3, 523.6, 539.1, 546.1, 546.8, 543.8, 541.4, 538.4, 534.5, 529.6, 524.8, 520.3,
    515.9, 511.1, 508.6, 506.5, 504.6, 503.5,
];
pub(super) const RIM_INNER: RimTable = [
    406.5, 411.8, 423.2, 432.0, 438.0, 441.0, 440.0, 436.0, 430.0, 427.0, 428.0, 432.0, 422.0,
    403.0, 410.0, 411.0, 409.5, 408.0, 407.5,
];
/// Where the rim's edges show and are stitched along the inside: the openings above and below
/// the hub (angles, left half and right half together).
pub(super) const RIM_OPEN: [(f32, f32); 2] = [(205.0, 335.0), (66.0, 114.0)];
/// The joints between the rim's sections (left side): the angle where each meets the inner
/// edge, and where it meets the outer edge. They run aslant, not straight out from the centre.
pub(super) const RIM_JOINTS: [(f32, f32); 2] = [(225.0, 217.0), (114.0, 111.5)];

/// The leather side spoke between the rim, the hub and the opening above it. Where it runs
/// under the rim, the hub or a pod, the outline is free; elsewhere it follows the opening's
/// edge.
pub(super) const UPPER_SPOKE: Outline = &[
    (-395.0, -165.0),
    (-387.0, -151.0),
    (-379.0, -146.0),
    (-363.0, -143.0),
    (-340.0, -146.0),
    (-332.0, -146.0),
    (-322.0, -140.0),
    (-210.0, -120.0),
    (-160.0, -100.0),
    (-160.0, 60.0),
    (-240.0, 52.0),
    (-355.0, 55.0),
    (-364.0, 60.0),
    (-370.0, 57.0),
    (-387.0, 57.0),
    (-416.0, 50.0),
    (-430.0, 51.0),
    (-445.0, 40.0),
    (-500.0, 25.0),
    (-490.0, -80.0),
    (-461.0, -170.0),
    (-423.0, -200.0),
];
/// The leather below the side gap, from the rim round to the opening under the hub; free under
/// the rim, the hub and the satin trim.
pub(super) const LOWER_SPOKE: Outline = &[
    (-430.0, 51.0),
    (-429.0, 74.0),
    (-424.0, 116.0),
    (-410.0, 162.0),
    (-398.0, 197.0),
    (-390.0, 214.0),
    (-379.0, 234.0),
    (-363.0, 258.0),
    (-356.0, 266.0),
    (-349.0, 272.0),
    (-341.0, 276.0),
    (-331.0, 280.0),
    (-297.0, 282.0),
    (-271.0, 282.0),
    (-252.0, 271.0),
    (-160.0, 284.0),
    (-115.0, 288.0),
    (-169.0, 320.0),
    (-176.0, 326.0),
    (-176.0, 337.0),
    (-186.0, 346.0),
    (-198.0, 356.0),
    (-200.0, 365.0),
    (-194.0, 379.0),
    (-175.0, 392.0),
    (-160.0, 396.0),
    (-135.0, 400.0),
    (-114.0, 404.0),
    (-56.0, 406.0),
    (0.0, 406.0),
    (0.0, 450.0),
    (-201.0, 450.0),
    (-380.0, 330.0),
    (-470.0, 160.0),
    (-495.0, 40.0),
];

/// The satin trim: the whole piece from the upper pod down along the rim and round under the
/// hub, its inside edge on the side gap; and its bright face, the outer part of it.
pub(super) const SATIN: Outline = &[
    (-505.0, 27.0),
    (-508.0, 50.0),
    (-503.0, 86.0),
    (-492.0, 139.0),
    (-478.0, 182.0),
    (-467.0, 210.0),
    (-455.0, 236.0),
    (-433.0, 274.0),
    (-417.0, 299.0),
    (-400.0, 313.0),
    (-386.0, 319.0),
    (-366.0, 324.0),
    (-272.0, 332.0),
    (-219.0, 334.0),
    (-211.0, 331.0),
    (-183.0, 315.0),
    (-139.0, 288.0),
    (-160.0, 284.0),
    (-251.0, 270.0),
    (-271.0, 282.0),
    (-297.0, 282.0),
    (-331.0, 280.0),
    (-341.0, 276.0),
    (-349.0, 272.0),
    (-356.0, 266.0),
    (-363.0, 258.0),
    (-379.0, 234.0),
    (-390.0, 214.0),
    (-398.0, 197.0),
    (-410.0, 162.0),
    (-424.0, 116.0),
    (-429.0, 74.0),
    (-430.0, 51.0),
    (-459.0, 28.0),
];
pub(super) const SATIN_FACE: Outline = &[
    (-505.0, 27.0),
    (-508.0, 50.0),
    (-503.0, 86.0),
    (-492.0, 139.0),
    (-478.0, 182.0),
    (-467.0, 210.0),
    (-455.0, 236.0),
    (-433.0, 274.0),
    (-417.0, 299.0),
    (-400.0, 313.0),
    (-386.0, 319.0),
    (-366.0, 324.0),
    (-272.0, 332.0),
    (-219.0, 334.0),
    (-211.0, 331.0),
    (-183.0, 315.0),
    (-139.0, 288.0),
    (-162.0, 287.0),
    (-169.0, 296.0),
    (-194.0, 310.0),
    (-211.0, 319.0),
    (-227.0, 322.0),
    (-258.0, 319.0),
    (-288.0, 317.0),
    (-309.0, 313.0),
    (-325.0, 312.0),
    (-342.0, 310.0),
    (-356.0, 306.0),
    (-366.0, 301.0),
    (-383.0, 283.0),
    (-392.0, 268.0),
    (-406.0, 245.0),
    (-414.0, 230.0),
    (-430.0, 195.0),
    (-440.0, 162.0),
    (-454.0, 114.0),
    (-460.0, 75.0),
    (-462.0, 33.0),
    (-468.0, 29.0),
    (-481.0, 27.0),
];

/// The airbag cover's left half, from the top of its centre line round to the bottom (mirrored
/// for the right half): a straight top that rises to a sharp corner beside each upper pod, the
/// flank that bends in between the pods, and a flat bottom.
pub(super) const HUB: Outline = &[
    (0.0, -187.0),
    (-58.0, -186.0),
    (-112.0, -182.0),
    (-163.0, -174.0),
    (-176.0, -172.0),
    (-185.0, -167.0),
    (-194.0, -150.0),
    (-206.0, -125.0),
    (-217.0, -100.0),
    (-224.0, -80.0),
    (-230.0, -60.0),
    (-234.0, -40.0),
    (-240.0, -10.0),
    (-242.0, 10.0),
    (-243.0, 28.0),
    (-240.0, 40.0),
    (-231.0, 50.0),
    (-227.0, 60.0),
    (-223.0, 80.0),
    (-214.0, 120.0),
    (-203.0, 160.0),
    (-193.0, 200.0),
    (-186.0, 220.0),
    (-178.0, 250.0),
    (-170.0, 270.0),
    (-162.0, 280.0),
    (-150.0, 288.0),
    (-115.0, 291.0),
    (0.0, 292.0),
];
/// The neutral emblem's centre and radii, and where the cover's lettering sits.
pub(super) const EMBLEM: (f32, f32) = (0.0, -28.0);
pub(super) const EMBLEM_RADII: (f32, f32) = (60.0, 26.0);
pub(super) const AIRBAG_LABEL: (f32, f32) = (0.0, 193.0);

/// The pods' housings: the upper one a wedge from the rim's inside up to a point beside the
/// hub's corner, the lower one a slanted panel along the side gap. Their right edges run under
/// the hub.
pub(super) const UPPER_HOUSING: Outline = &[
    (-322.0, -140.0),
    (-306.0, -145.0),
    (-274.0, -154.0),
    (-210.0, -168.0),
    (-175.0, -175.0),
    (-160.0, -165.0),
    (-225.0, 28.0),
    (-242.0, 32.0),
    (-350.0, 27.0),
    (-433.0, 21.0),
    (-431.0, 10.0),
    (-424.0, -13.0),
    (-415.0, -33.0),
    (-405.0, -53.0),
    (-394.0, -75.0),
    (-383.0, -93.0),
    (-370.0, -110.0),
    (-353.0, -125.0),
    (-337.0, -135.0),
];
pub(super) const LOWER_HOUSING: Outline = &[
    (-352.0, 47.0),
    (-190.0, 42.0),
    (-150.0, 282.0),
    (-170.0, 288.0),
    (-251.0, 271.0),
    (-283.0, 237.0),
    (-293.0, 224.0),
    (-299.0, 215.0),
    (-313.0, 182.0),
    (-327.0, 142.0),
    (-345.0, 84.0),
    (-355.0, 66.0),
];

/// A key: its face's outline, the area that reacts to the pointer, where its symbol sits.
pub(super) struct KeyShape {
    pub(super) outline: Outline,
    pub(super) hit: Rect,
    pub(super) symbol: (f32, f32),
}

/// The rocker along the upper pod's outer edge: one face for two keys, `+` at its upper end and
/// `−` at its lower end, curving round the roller's recess.
pub(super) const ROCKER: Outline = &[
    (-278.0, -130.0),
    (-314.0, -119.0),
    (-334.0, -107.0),
    (-347.0, -92.0),
    (-360.0, -68.0),
    (-378.0, -20.0),
    (-379.0, -3.0),
    (-376.0, 4.0),
    (-370.0, 9.0),
    (-350.0, 15.0),
    (-323.0, 19.0),
    (-311.0, -27.0),
    (-322.0, -34.0),
    (-321.0, -50.0),
    (-312.0, -71.0),
    (-306.0, -78.0),
    (-294.0, -83.0),
];
pub(super) const ROCKER_HITS: [Rect; 2] = [
    Rect::from_min_max(pos2(-324.0, -108.0), pos2(-296.0, -86.0)),
    Rect::from_min_max(pos2(-366.0, -40.0), pos2(-328.0, 8.0)),
];
pub(super) const ROCKER_SYMBOLS: [(f32, f32); 2] = [(-317.0, -94.0), (-344.0, -15.0)];

/// The other keys: on the upper pod the one above the roller (beside the rocker's `+`) and the
/// one below it; on the lower pod the one above its roller and the one below, both reaching
/// down the pod's slanted outer edge.
pub(super) const KEYS: [KeyShape; 4] = [
    KeyShape {
        outline: &[
            (-211.0, -144.0),
            (-273.0, -131.0),
            (-290.0, -84.0),
            (-234.0, -96.0),
            (-228.0, -103.0),
        ],
        hit: Rect::from_min_max(pos2(-272.0, -126.0), pos2(-232.0, -100.0)),
        symbol: (-249.0, -115.0),
    },
    KeyShape {
        outline: &[
            (-307.0, -26.0),
            (-258.0, -21.0),
            (-251.0, -12.0),
            (-255.0, 27.0),
            (-318.0, 20.0),
        ],
        hit: Rect::from_min_max(pos2(-306.0, -18.0), pos2(-259.0, 20.0)),
        symbol: (-280.0, 0.0),
    },
    KeyShape {
        outline: &[
            (-350.0, 49.0),
            (-323.0, 48.0),
            (-259.0, 53.0),
            (-248.0, 57.0),
            (-240.0, 66.0),
            (-233.0, 88.0),
            (-235.0, 98.0),
            (-286.0, 98.0),
            (-298.0, 101.0),
            (-304.0, 106.0),
            (-307.0, 112.0),
            (-307.0, 132.0),
            (-325.0, 129.0),
        ],
        hit: Rect::from_min_max(pos2(-330.0, 58.0), pos2(-250.0, 92.0)),
        symbol: (-292.0, 73.0),
    },
    KeyShape {
        outline: &[
            (-322.0, 137.0),
            (-303.0, 138.0),
            (-296.0, 156.0),
            (-289.0, 164.0),
            (-280.0, 168.0),
            (-226.0, 176.0),
            (-217.0, 180.0),
            (-211.0, 188.0),
            (-202.0, 212.0),
            (-202.0, 221.0),
            (-207.0, 224.0),
            (-218.0, 224.0),
            (-276.0, 217.0),
            (-292.0, 211.0),
            (-302.0, 195.0),
        ],
        hit: Rect::from_min_max(pos2(-290.0, 184.0), pos2(-216.0, 208.0)),
        symbol: (-253.0, 195.0),
    },
];
/// The bright strips set into the gaps on either side of the rocker's inner edge.
pub(super) const STRIPS: [[(f32, f32); 2]; 2] =
    [[(-276.0, -127.0), (-288.0, -93.0)], [(-308.0, -18.0), (-316.0, 10.0)]];

/// The thumb rollers, upper and lower: the recess, and the roller in it (also what reacts to
/// the pointer).
pub(super) const ROLLERS: [(Rect, Rect); 2] = [
    (
        Rect::from_min_max(pos2(-301.0, -66.0), pos2(-253.0, -33.0)),
        Rect::from_min_max(pos2(-297.0, -62.0), pos2(-258.0, -37.0)),
    ),
    (
        Rect::from_min_max(pos2(-277.0, 118.0), pos2(-231.0, 151.0)),
        Rect::from_min_max(pos2(-273.0, 121.0), pos2(-235.0, 147.0)),
    ),
];

/// The print beside the left upper pod's roller (the speed selector: LIMIT one way, CRUISE the
/// other, `0 -` and `-` the marks at either end of its travel) and below the left lower one:
/// text and centre. The right pods carry none.
pub(super) const LEFT_PRINT: &[(&str, (f32, f32))] = &[
    ("LIMIT", (-274.0, -72.0)),
    ("CRUISE", (-283.0, -31.0)),
    ("0 -", (-306.0, -52.0)),
    ("-", (-252.0, -48.0)),
    ("MODE", (-253.0, 156.0)),
];

/// The radius at `deg` (any angle) from a half-rim table, a smooth curve through its entries.
pub(super) fn rim_radius(table: &RimTable, deg: f32) -> f32 {
    // The right half mirrors the left: x → −x takes `deg` to 180° − `deg`.
    let deg = deg.rem_euclid(360.0);
    let left = if (90.0..=270.0).contains(&deg) { deg } else { (180.0 - deg).rem_euclid(360.0) };
    let n = table.len() as isize;
    let t = (left - 90.0) / RIM_STEP;
    let i = (t.floor() as isize).clamp(0, n - 2);
    let s = t - i as f32;
    // Past either end the table continues mirrored, as the rim does across 6 and 12 o'clock.
    let at = |k: isize| table[k.abs().min(2 * (n - 1) - k) as usize];
    let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
    // A uniform Catmull-Rom spline.
    0.5 * (2.0 * p1
        + (p2 - p0) * s
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * s * s
        + (3.0 * p1 - p0 - 3.0 * p2 + p3) * s * s * s)
}

/// How finely the rim is drawn: the angle between its points.
const RIM_SAMPLING: f32 = 2.0;

/// Angles every `RIM_SAMPLING` degrees from `from` to `to`, both included: a smooth stretch of
/// the rim.
pub(super) fn rim_degrees((from, to): (f32, f32)) -> Vec<f32> {
    let steps = ((to - from).abs() / RIM_SAMPLING).ceil().max(1.0) as usize;
    (0..=steps).map(|k| from + (to - from) * k as f32 / steps as f32).collect()
}

/// A point at `radius` and `deg` from the wheel's centre, in wheel units.
pub(super) fn polar(radius: f32, deg: f32) -> (f32, f32) {
    let (sin, cos) = deg.to_radians().sin_cos();
    (radius * cos, radius * sin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outlines() -> Vec<Outline> {
        let mut all =
            vec![UPPER_SPOKE, LOWER_SPOKE, SATIN, SATIN_FACE, UPPER_HOUSING, LOWER_HOUSING, ROCKER];
        all.extend(KEYS.iter().map(|k| k.outline));
        all
    }

    fn crosses(a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)) -> bool {
        let side = |p: (f32, f32), q: (f32, f32), r: (f32, f32)| {
            (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0)
        };
        side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
    }

    /// Whether `p` lies inside the outline (even-odd rule).
    fn inside(outline: &[(f32, f32)], p: (f32, f32)) -> bool {
        let n = outline.len();
        (0..n).fold(false, |inside, i| {
            let (a, b) = (outline[i], outline[(i + 1) % n]);
            if (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + (p.1 - a.1) / (b.1 - a.1) * (b.0 - a.0) {
                !inside
            } else {
                inside
            }
        })
    }

    /// The traced outlines are simple polygons (their edges never cross), so they fill as
    /// drawn.
    #[test]
    fn traced_outlines_do_not_cross_themselves() {
        let mut hub = HUB.to_vec();
        hub.extend(HUB[1..HUB.len() - 1].iter().rev().map(|&(x, y)| (-x, y)));
        let mut all: Vec<&[(f32, f32)]> = outlines();
        all.push(&hub);
        for outline in all {
            let n = outline.len();
            let edge = |i: usize| (outline[i], outline[(i + 1) % n]);
            for i in 0..n {
                for j in i + 2..n {
                    if (j + 1) % n == i {
                        continue;
                    }
                    let ((a, b), (c, d)) = (edge(i), edge(j));
                    assert!(!crosses(a, b, c, d), "{a:?}-{b:?} crosses {c:?}-{d:?}");
                }
            }
        }
    }

    /// The rim's tables meet themselves smoothly across 6 and 12 o'clock, and the curve passes
    /// through every entry.
    #[test]
    fn rim_curve_runs_through_its_table() {
        for (k, &r) in RIM_OUTER.iter().enumerate() {
            let deg = 90.0 + k as f32 * RIM_STEP;
            assert!((rim_radius(&RIM_OUTER, deg) - r).abs() < 1e-3);
            assert!((rim_radius(&RIM_OUTER, 180.0 - deg) - r).abs() < 1e-3, "mirrored");
        }
        let (a, b) = (rim_radius(&RIM_INNER, 269.0), rim_radius(&RIM_INNER, 271.0));
        assert!((a - b).abs() < 1e-3);
    }

    /// Every hit area lies on its key's face, and no two of a side overlap.
    #[test]
    fn hit_areas_sit_on_their_keys() {
        let mut keys: Vec<(Outline, Rect)> = KEYS.iter().map(|k| (k.outline, k.hit)).collect();
        keys.extend(ROCKER_HITS.iter().map(|&hit| (ROCKER, hit)));
        for (outline, hit) in &keys {
            for corner in [hit.left_top(), hit.right_top(), hit.left_bottom(), hit.right_bottom()] {
                assert!(inside(outline, (corner.x, corner.y)), "{corner:?} off {outline:?}");
            }
        }
        let mut hits: Vec<Rect> = keys.iter().map(|&(_, hit)| hit).collect();
        hits.extend(ROLLERS.iter().map(|&(_, roller)| roller));
        for (i, a) in hits.iter().enumerate() {
            for b in &hits[i + 1..] {
                assert!(!a.intersects(*b), "{a:?} overlaps {b:?}");
            }
        }
    }
}
