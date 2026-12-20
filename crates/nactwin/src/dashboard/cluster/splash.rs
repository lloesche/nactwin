//! Pure-vector Citroën welcome emblem for the 12-inch cluster's pre-start splash.
//!
//! Draws the double-chevron badge (sculpted silver-white curves rasterised once into the shared
//! sprite cache) and the red-orange `CITROËN` wordmark in the bundled `Cluster260-Regular.ttf`
//! face, centred on the cluster body (`cx = 1824.3`) in `2688 × 1512` scene coordinates.

use eframe::egui::{Color32, Painter, pos2};

use super::super::art::geometry::{Affine, Path, Segment};
use super::super::art::{
    Cap, Color, FillRule, Gradient, GradientShape, Join, Paint, Shape, Stroke,
};
use super::super::cluster_fonts::ClusterText;
use super::super::fit::Fit;

/// Horizontal centre of the 12-inch cluster display (`(1148.6 + 2500.0) / 2`).
const LOGO_CENTER_X: f32 = 1824.3;
/// Vertical apex of the upper chevron in scene coordinates.
const UPPER_CHEVRON_TOP_Y: f32 = 250.0;
/// Vertical pitch between the upper and lower chevrons in scene coordinates.
const CHEVRON_STEP_Y: f32 = 52.0;
/// Vertical centre and height of the `CITROËN` wordmark below the chevrons.
const WORDMARK_CENTER_Y: f32 = 418.0;
const WORDMARK_FONT_SIZE: f32 = 34.0;
/// Citroën red-orange wordmark colour lifted from the cluster splash.
const WORDMARK_COLOR: Color32 = Color32::from_rgb(0xf2, 0x42, 0x2c);

/// Builds the anti-aliased vector shapes for the two stacked silver-white double chevrons.
pub(in crate::dashboard) fn chevron_shapes() -> Vec<Shape> {
    let mut shapes = Vec::with_capacity(4);
    for idx in 0..2 {
        let top_y = UPPER_CHEVRON_TOP_Y + CHEVRON_STEP_Y * idx as f32;
        push_chevron(LOGO_CENTER_X, top_y, &mut shapes);
    }
    shapes
}

/// Draws the red-orange `CITROËN` wordmark centred below the double chevrons.
pub(in crate::dashboard) fn draw_wordmark(painter: &Painter, fit: &Fit) {
    let text = ClusterText::new(painter, fit);
    text.draw_centered_figures(
        pos2(LOGO_CENTER_X, WORDMARK_CENTER_Y),
        WORDMARK_FONT_SIZE,
        WORDMARK_COLOR,
        "CITROËN",
    );
}

/// Appends one rounded, bevel-shaded Citroën chevron anchored at `(cx, top_y)`.
fn push_chevron(cx: f32, top_y: f32, out: &mut Vec<Shape>) {
    let p = |dx: f32, dy: f32| pos2(cx + dx, top_y + dy);

    // Outer silhouette: rounded top apex, broad sweeping arms, slightly rounded outer tips,
    // and clean arched inner underside.
    let body = Path {
        segments: vec![
            Segment::MoveTo(p(0.0, 0.0)),
            Segment::CubicTo(p(14.0, 0.0), p(56.0, 32.0), p(76.0, 62.0)),
            Segment::CubicTo(p(80.0, 68.0), p(77.0, 77.0), p(70.0, 81.0)),
            Segment::CubicTo(p(66.0, 83.0), p(61.0, 81.0), p(56.0, 76.0)),
            Segment::CubicTo(p(38.0, 56.0), p(14.0, 36.0), p(0.0, 34.0)),
            Segment::CubicTo(p(-14.0, 36.0), p(-38.0, 56.0), p(-56.0, 76.0)),
            Segment::CubicTo(p(-61.0, 81.0), p(-66.0, 83.0), p(-70.0, 81.0)),
            Segment::CubicTo(p(-77.0, 77.0), p(-80.0, 68.0), p(-76.0, 62.0)),
            Segment::CubicTo(p(-56.0, 32.0), p(-14.0, 0.0), p(0.0, 0.0)),
            Segment::Close,
        ],
    };

    // Metallic top-to-bottom fill: luminous white crown softening to silver-blue lower facets.
    let body_grad = Paint::Gradient(Gradient {
        shape: GradientShape::Linear { from: p(0.0, 0.0), to: p(0.0, 82.0) },
        stops: vec![
            (0.0, Color { rgb: [255, 255, 255], alpha: 1.0 }),
            (0.45, Color { rgb: [242, 247, 255], alpha: 1.0 }),
            (1.0, Color { rgb: [194, 209, 232], alpha: 1.0 }),
        ],
        transform: Affine::IDENTITY,
    });

    // Upper specular facet along the crown for the 3D chrome bevel seen on the real cluster.
    let highlight = Path {
        segments: vec![
            Segment::MoveTo(p(0.0, 2.0)),
            Segment::CubicTo(p(13.0, 2.0), p(51.0, 31.0), p(70.0, 60.0)),
            Segment::CubicTo(p(66.0, 64.0), p(61.0, 63.0), p(56.0, 58.0)),
            Segment::CubicTo(p(38.0, 38.0), p(14.0, 20.0), p(0.0, 18.0)),
            Segment::CubicTo(p(-14.0, 20.0), p(-38.0, 38.0), p(-56.0, 58.0)),
            Segment::CubicTo(p(-61.0, 63.0), p(-66.0, 64.0), p(-70.0, 60.0)),
            Segment::CubicTo(p(-51.0, 31.0), p(-13.0, 2.0), p(0.0, 2.0)),
            Segment::Close,
        ],
    };

    let rim = Stroke {
        paint: Paint::Solid(Color { rgb: [255, 255, 255], alpha: 0.7 }),
        width: 1.4,
        cap: Cap::Round,
        join: Join::Round,
        dash: None,
    };

    out.push(Shape {
        path: body,
        rule: FillRule::NonZero,
        fill: Some(body_grad),
        stroke: Some(rim),
    });
    out.push(Shape {
        path: highlight,
        rule: FillRule::NonZero,
        fill: Some(Paint::Solid(Color { rgb: [255, 255, 255], alpha: 0.85 })),
        stroke: None,
    });
}

/// Bounding box of the double chevrons in scene coordinates (used by tests).
#[cfg(test)]
fn chevron_bounds() -> eframe::egui::Rect {
    chevron_shapes()
        .iter()
        .fold(eframe::egui::Rect::NOTHING, |acc, shape| acc.union(shape.bounds()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::raster::render;
    use eframe::egui::{Pos2, Rect, vec2};

    #[test]
    fn chevrons_are_centred_symmetric_and_rasterise_cleanly() {
        let bounds = chevron_bounds();
        assert!((bounds.center().x - LOGO_CENTER_X).abs() < 0.5, "not centred: {bounds:?}");
        assert!(bounds.min.y >= 240.0 && bounds.max.y <= 395.0, "unexpected Y: {bounds:?}");
        assert!(bounds.width() > 140.0 && bounds.width() < 180.0, "unexpected width: {bounds:?}");

        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(2688.0, 1512.0));
        let raster = render(chevron_shapes(), canvas, 0.5).expect("chevrons must rasterise");
        assert!(raster.pixmap.width() > 60 && raster.pixmap.height() > 50);
    }
}
