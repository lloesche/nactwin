//! Adaptive Cruise Control (ACC) following-distance rendering for the instrument cluster.
//!
//! Renders `MotionRecipe::AssistAcc` (*Fahrhilfen* full-pane overlay) and `MotionRecipe::SplitAcc`
//! (4 s right-half split callout) with inactive upper bands dimmed, perspective-shifted white
//! flank wedges, and localized `Abstandsregelung` + `Nah` / `Normal` / `Weit` lettering. Also
//! shares band-dimming and wedge-shifting helpers with the *Personal* `DrivingAids` widget.

use std::borrow::Cow;

use eframe::egui::{Painter, Rect, Vec2, pos2};

use super::labels::{Labels, Lettering, labels};
use crate::dashboard::SpriteKey;
use crate::dashboard::art::{MotionRecipe, Paint as ArtPaint, Shape};
use crate::dashboard::fit::Fit;
use crate::dashboard::motion::AccDistance;
use crate::dashboard::raster::Sprites;
use crate::dashboard::upper::{UpperContext, push_backdrop};

/// Which baked German text layers an ACC overlay replaces with runtime cluster lettering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::dashboard) enum AccOverlayText {
    /// Keep both baked German outlines (`AssistAcc` at `Normal`).
    Baked,
    /// Replace only the baked title (`SplitAcc` at `Normal` in German).
    ReplaceTitle,
    /// Replace only the baked gap word (`AssistAcc` at `Near`/`Far` in German).
    ReplaceGap,
    /// Replace both title and gap (non-German, or `SplitAcc` at `Near`/`Far`).
    ReplaceBoth,
}

impl AccOverlayText {
    fn for_overlay(spec: &AccLayers, localized: bool, distance: AccDistance) -> Self {
        match (spec.replace_german_title || localized, localized || distance != AccDistance::Normal)
        {
            (false, false) => Self::Baked,
            (true, false) => Self::ReplaceTitle,
            (false, true) => Self::ReplaceGap,
            (true, true) => Self::ReplaceBoth,
        }
    }

    const fn replaces_title(self) -> bool {
        matches!(self, Self::ReplaceTitle | Self::ReplaceBoth)
    }

    const fn replaces_gap(self) -> bool {
        matches!(self, Self::ReplaceGap | Self::ReplaceBoth)
    }
}

/// Dimming multiplier for inactive ACC distance bands (above the selected following gap).
pub(super) const ACC_INACTIVE_BAND_ALPHA: f32 = 0.42;

/// Layer-ID descriptor shared across full-pane `AssistAcc` and right-half `SplitAcc` recipes.
struct AccLayers {
    bands: [&'static str; 3],
    wedges: &'static str,
    title: &'static str,
    gap: &'static str,
    /// `split-title` carries `"Regler in Pausestellung"` in the SVG, so even German replaces it.
    replace_german_title: bool,
}

const ASSIST_LAYERS: AccLayers = AccLayers {
    bands: ["assist-band-1", "assist-band-2", "assist-band-3"],
    wedges: "assist-wedges",
    title: "assist-title",
    gap: "assist-gap",
    replace_german_title: false,
};

const SPLIT_LAYERS: AccLayers = AccLayers {
    bands: ["split-band-1", "split-band-2", "split-band-3"],
    wedges: "split-wedges",
    title: "split-title",
    gap: "split-gap",
    replace_german_title: true,
};

/// Returns the 1-based band index (`1..=3`, far → near) for an `assist-band-*` / `split-band-*`
/// layer ID.
pub(super) fn acc_band_index(id: &str) -> Option<u8> {
    match id {
        "assist-band-1" | "split-band-1" => Some(1),
        "assist-band-2" | "split-band-2" => Some(2),
        "assist-band-3" | "split-band-3" => Some(3),
        _ => None,
    }
}

/// Computes `(center_x, dx, dy)` for shifting authored `Normal`-position ACC wedges along the
/// perspective lane edges to match `distance` (`Far` = band 1, `Normal` = band 2, `Near` = band 3).
pub(super) fn acc_wedge_shift(band_bounds: [Rect; 3], distance: AccDistance) -> (f32, f32, f32) {
    let b2 = band_bounds[1];
    let target = match distance {
        AccDistance::Far => band_bounds[0],
        AccDistance::Normal => return (b2.center().x, 0.0, 0.0),
        AccDistance::Near => band_bounds[2],
    };
    let dy = target.min.y - b2.min.y;
    let dx = (target.width() - b2.width()) * 0.5;
    (b2.center().x, dx, dy)
}

/// Shifts a wedge-pair shape's left points by `(-dx, dy)` and right points by `(+dx, dy)` around
/// `center_x` so both white wedges track the road's perspective edges.
pub(super) fn shift_acc_wedges(shape: &Shape, center_x: f32, dx: f32, dy: f32) -> Shape {
    let mut out = shape.clone();
    out.path = shape.path.map_points(|p| {
        let sx = if p.x < center_x { -dx } else { dx };
        pos2(p.x + sx, p.y + dy)
    });
    out
}

/// Scales a shape's fill and stroke opacities by `alpha` (for dimming inactive ACC bands).
fn scale_shape_alpha(shape: &Shape, alpha: f32) -> Shape {
    let mut out = shape.clone();
    let scale_paint = |paint: &mut ArtPaint| match paint {
        ArtPaint::Solid(c) => c.alpha *= alpha,
        ArtPaint::Gradient(g) => {
            for (_, stop) in &mut g.stops {
                stop.alpha *= alpha;
            }
        }
    };
    if let Some(fill) = &mut out.fill {
        scale_paint(fill);
    }
    if let Some(stroke) = &mut out.stroke {
        scale_paint(&mut stroke.paint);
    }
    out
}

/// Draws `MotionRecipe::AssistAcc` or `MotionRecipe::SplitAcc` using `ctx.acc_distance`.
pub(in crate::dashboard) fn draw_acc_overlay(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    backdrop: Option<&'static str>,
    recipe: MotionRecipe,
) {
    let spec = match recipe {
        MotionRecipe::SplitAcc => &SPLIT_LAYERS,
        _ => &ASSIST_LAYERS,
    };
    let distance = ctx.acc_distance;
    let localized = labels(ctx.vehicle.language);
    let text = AccOverlayText::for_overlay(spec, localized.is_some(), distance);
    let key = SpriteKey::AccOverlay { backdrop, recipe, distance, text };
    sprites.draw(painter, fit, key, || {
        let (center_x, dx, dy) =
            acc_wedge_shift(spec.bands.map(|id| ctx.art.layer_bounds(id)), distance);
        let mut shapes: Vec<Cow<'_, Shape>> = Vec::new();
        if let Some(bg) = backdrop {
            push_backdrop(ctx, bg, &mut shapes);
        }
        for id in ctx.art.recipe(recipe) {
            let id = id.as_str();
            if (text.replaces_title() && id == spec.title)
                || (text.replaces_gap() && id == spec.gap)
            {
                continue;
            }
            let inactive_band = acc_band_index(id).is_some_and(|b| !distance.band_active(b));
            let is_wedges = id == spec.wedges;
            for (idx, shape) in ctx.art.layer(id).iter().enumerate() {
                let recolored = ctx.palette.recolor_shape(id, idx, shape);
                if inactive_band {
                    shapes.push(Cow::Owned(scale_shape_alpha(&recolored, ACC_INACTIVE_BAND_ALPHA)));
                } else if is_wedges && (dx != 0.0 || dy != 0.0) {
                    shapes.push(Cow::Owned(shift_acc_wedges(&recolored, center_x, dx, dy)));
                } else {
                    shapes.push(recolored);
                }
            }
        }
        shapes
    });

    if text.replaces_title() {
        Lettering::centered(Labels::acc_title(ctx.vehicle.language), 29.0).draw(
            painter,
            fit,
            ctx.text_bounds(spec.title),
            Vec2::ZERO,
        );
    }
    if text.replaces_gap() {
        Lettering::centered(Labels::acc_distance(ctx.vehicle.language, distance), 40.0).draw(
            painter,
            fit,
            ctx.text_bounds(spec.gap),
            Vec2::ZERO,
        );
    }
}
