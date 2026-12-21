//! Cruise-control and speed-limiter indicator rendering for the instrument cluster.
//!
//! Replaces `cockpit.json`'s static `cl-cruise` layer in place using `cluster-regulation.json`'s
//! six recipes (`cruise`/`limit` × `selected`/`active`/`paused`) and outlined set-speed layers
//! (`set-30`..`set-180`), tinted per state (`selected`, `active`, `paused`). Keeps `cl-speed-limit`
//! completely independent.

use std::borrow::Cow;

use eframe::egui::Painter;

use crate::bsi::{RegulationDisplay, RegulationMode, RegulationStatus};
use crate::dashboard::SpriteKey;
use crate::dashboard::art::{Artwork, Paint as ArtPaint, RegulationRecipe, Shape};
use crate::dashboard::fit::Fit;
use crate::dashboard::raster::Sprites;
use crate::dashboard::upper::UpperContext;

/// Selects the `cluster-regulation.json` recipe matching a live [`RegulationDisplay`] snapshot.
const fn recipe_for(display: RegulationDisplay) -> RegulationRecipe {
    match (display.mode, display.status) {
        (RegulationMode::Cruise, RegulationStatus::Selected) => RegulationRecipe::CruiseSelected,
        (RegulationMode::Limit, RegulationStatus::Selected) => RegulationRecipe::LimitSelected,
        (RegulationMode::Cruise, RegulationStatus::Active(_)) => RegulationRecipe::CruiseActive,
        (RegulationMode::Limit, RegulationStatus::Active(_)) => RegulationRecipe::LimitActive,
        (RegulationMode::Cruise, RegulationStatus::Paused(_)) => RegulationRecipe::CruisePaused,
        (RegulationMode::Limit, RegulationStatus::Paused(_)) => RegulationRecipe::LimitPaused,
    }
}

/// Returns the solid RGB tint for set-speed numerals (`set-N`) in `status`.
const fn speed_tint(art: &Artwork, status: RegulationStatus) -> Option<[u8; 3]> {
    match status {
        RegulationStatus::Selected => None,
        RegulationStatus::Active(_) => Some(art.regulation.tints.active),
        RegulationStatus::Paused(_) => Some(art.regulation.tints.paused),
    }
}

/// Replaces solid fill and stroke RGB channels on a set-speed numeral shape while preserving alpha,
/// stroke width, caps, and joins.
fn tint_solid_shape(shape: &Shape, rgb: [u8; 3]) -> Shape {
    let mut out = shape.clone();
    if let Some(ArtPaint::Solid(color)) = &mut out.fill {
        color.rgb = rgb;
    }
    if let Some(stroke) = &mut out.stroke
        && let ArtPaint::Solid(color) = &mut stroke.paint
    {
        color.rgb = rgb;
    }
    out
}

/// Composes the shapes for one cruise/limiter [`RegulationDisplay`] state: base recipe shapes
/// followed by the tinted `set-N` numeral layer when `Active(kmh)` or `Paused(kmh)`.
fn compose_shapes(art: &Artwork, display: RegulationDisplay) -> Vec<Cow<'_, Shape>> {
    let recipe = recipe_for(display);
    let mut shapes: Vec<Cow<'_, Shape>> =
        art.regulation.recipe(recipe).iter().map(Cow::Borrowed).collect();
    if let (Some(kmh), Some(tint)) = (display.status.speed_kmh(), speed_tint(art, display.status)) {
        shapes.extend(
            art.regulation
                .speed_layer(kmh)
                .iter()
                .map(|shape| Cow::Owned(tint_solid_shape(shape, tint))),
        );
    }
    shapes
}

/// Draws the cruise-control / speed-limiter indicator at `cl-cruise`'s slot when selected,
/// retaining at most one cached regulation sprite so stepping through set speeds never leaks
/// stale GPU textures.
pub(in crate::dashboard) fn draw_regulation(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
) {
    let Some(display) = ctx.regulation else {
        sprites.retain(|k| !matches!(k, SpriteKey::Regulation(_)));
        return;
    };
    sprites.retain(|k| !matches!(k, SpriteKey::Regulation(cached) if *cached != display));
    sprites.draw(painter, fit, SpriteKey::Regulation(display), || compose_shapes(ctx.art, display));
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Pos2, Rect, vec2};

    use super::*;
    use crate::dashboard::art::artwork;
    use crate::dashboard::raster::render;

    #[test]
    fn all_six_recipes_and_boundary_set_speeds_compose_tint_and_rasterise_cleanly() {
        let art = artwork();
        assert_eq!(art.regulation.speed_range(), (30, 180));
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(2688.0, 1512.0));
        let ink_bounds = |shape: &Shape| {
            let half_stroke = shape.stroke.as_ref().map_or(0.0, |s| s.width * 0.5);
            shape.path.bounds().expand(half_stroke)
        };
        let speed_limit_bounds =
            art.layer("cl-speed-limit").iter().fold(Rect::NOTHING, |b, s| b.union(ink_bounds(s)));

        let cases = [
            RegulationDisplay { mode: RegulationMode::Cruise, status: RegulationStatus::Selected },
            RegulationDisplay { mode: RegulationMode::Limit, status: RegulationStatus::Selected },
            RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Active(40),
            },
            RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Active(90),
            },
            RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Paused(99),
            },
            RegulationDisplay { mode: RegulationMode::Limit, status: RegulationStatus::Active(30) },
            RegulationDisplay {
                mode: RegulationMode::Limit,
                status: RegulationStatus::Active(100),
            },
            RegulationDisplay {
                mode: RegulationMode::Limit,
                status: RegulationStatus::Active(130),
            },
            RegulationDisplay {
                mode: RegulationMode::Limit,
                status: RegulationStatus::Paused(180),
            },
        ];

        for display in cases {
            let shapes = compose_shapes(art, display);
            assert!(!shapes.is_empty(), "{display:?} must emit shapes");
            if let Some(expected_rgb) = speed_tint(art, display.status) {
                let last = shapes.last().unwrap();
                assert!(
                    matches!(last.fill, Some(ArtPaint::Solid(c)) if c.rgb == expected_rgb),
                    "{display:?}: set-speed fill must use state tint {expected_rgb:?}"
                );
                assert!(
                    matches!(
                        &last.stroke,
                        Some(s) if matches!(s.paint, ArtPaint::Solid(c) if c.rgb == expected_rgb)
                    ),
                    "{display:?}: set-speed stroke must use state tint {expected_rgb:?}"
                );
            }
            let bounds = shapes.iter().fold(Rect::NOTHING, |b, s| b.union(ink_bounds(s.as_ref())));
            assert!(
                bounds.max.x < speed_limit_bounds.min.x,
                "{display:?} ({bounds:?}) must stay clear of cl-speed-limit ({speed_limit_bounds:?})"
            );
            let raster = render(shapes, canvas, 1.0).expect("regulation sprite must rasterise");
            assert!(raster.pixmap.width() > 60 && raster.pixmap.height() > 25);
        }
    }
}
