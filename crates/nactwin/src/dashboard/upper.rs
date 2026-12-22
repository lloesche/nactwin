//! Thin upper-panel display-list executor.
//!
//! Draws the ordered [`Op`] list produced by [`super::motion::ClusterMotion`] into an `egui`
//! [`Painter`] using the shared sprite cache, pixel-snapped brick rectangles, the LVDS2 video
//! texture, and the cluster's grouped live readings. Contains zero animation or state-machine
//! branching.

use std::borrow::Cow;

use eframe::egui::{Color32, Painter, Rect, Vec2, pos2};
use nac_cluster::Cluster;
use nac_vuc::can::Vehicle as CarState;

use super::art::{Artwork, MotionRecipe, Shape};
use super::cluster::labels::{self, Lettering, labels};
use super::cluster::{self, ClusterSlots};
use super::fit::Fit;
use super::hatch;
use super::motion::compose::SPEED_SCALE_MARKS;
use super::motion::{AccDistance, Op, Paint, ReadingGroup};
use super::raster::Sprites;
use super::theme::ClusterPalette;
use super::{ClusterVideo, STALE_TINT, SpriteKey};
use crate::bsi::RegulationDisplay;

/// Borrowed frame context needed to execute an upper-panel display list.
pub(super) struct UpperContext<'a> {
    pub art: &'static Artwork,
    pub slots: &'a ClusterSlots,
    pub vehicle: &'a CarState,
    pub cluster: Option<&'a Cluster>,
    pub palette: &'a ClusterPalette,
    pub map: Option<&'a ClusterVideo>,
    pub acc_distance: AccDistance,
    pub regulation: Option<RegulationDisplay>,
}

impl UpperContext<'_> {
    fn lettering(&self, id: &str) -> Option<Lettering> {
        labels(self.vehicle.language)?.lettering(id)
    }

    pub(super) fn text_bounds(&self, id: &str) -> Rect {
        self.art.motion_fields.get(id).map_or_else(|| self.art.layer_bounds(id), |f| f.ink_box)
    }
}

/// Appends a recoloured backdrop layer and its hatched overlay into `shapes`.
pub(super) fn push_backdrop<'a>(
    ctx: &UpperContext<'a>,
    bg: &'static str,
    shapes: &mut Vec<Cow<'a, Shape>>,
) {
    shapes.extend(
        ctx.art
            .layer(bg)
            .iter()
            .enumerate()
            .map(|(idx, shape)| ctx.palette.recolor_shape(bg, idx, shape)),
    );
    shapes.extend(hatch::static_layer_shapes(ctx.art, ctx.palette, bg).into_iter().map(Cow::Owned));
}

/// Executes every display-list operation in `ops` back to front.
pub(super) fn draw(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    ops: &[Op],
) {
    for op in ops {
        if op.opacity <= 0.0 {
            continue;
        }
        let mut target = match op.clip {
            Some(clip) => painter.with_clip_rect(painter.clip_rect().intersect(fit.rect(clip))),
            None => painter.clone(),
        };
        if op.opacity < 1.0 {
            target.multiply_opacity(op.opacity);
        }

        match op.paint {
            Paint::Layer(id) => {
                draw_layer(&target, fit, sprites, ctx, id, Vec2::ZERO);
            }
            Paint::LayerSlice { id, start, end } => {
                sprites.draw(&target, fit, SpriteKey::LayerSlice(id, start, end), || {
                    ctx.art
                        .layer(id)
                        .get(start..end)
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(offset, shape)| ctx.palette.recolor_shape(id, start + offset, shape))
                        .collect()
                });
            }
            Paint::TranslatedLayer { id, offset } => {
                draw_layer(&target, fit, sprites, ctx, id, offset);
            }
            Paint::Group(ids) => {
                if ids == SPEED_SCALE_MARKS && ctx.vehicle.driving.is_some() {
                    // Live speed strip replaces `speed-ticks`; draw fixed `speed-pointer` first.
                    draw_layer(&target, fit, sprites, ctx, "speed-pointer", Vec2::ZERO);
                } else {
                    sprites.draw(&target, fit, SpriteKey::Group(ids), || {
                        ids.iter()
                            .flat_map(|&id| {
                                ctx.art.layer(id).iter().enumerate().map(move |(idx, shape)| {
                                    ctx.palette.recolor_shape(id, idx, shape)
                                })
                            })
                            .collect()
                    });
                }
            }
            Paint::Recipe(recipe) => {
                draw_recipe(&target, fit, sprites, ctx, None, recipe);
            }
            Paint::LayeredRecipe { backdrop, recipe } => {
                draw_recipe(&target, fit, sprites, ctx, Some(backdrop), recipe);
            }
            Paint::AccOverlay { backdrop, recipe } => {
                cluster::draw_acc_overlay(&target, fit, sprites, ctx, backdrop, recipe);
            }
            Paint::Brick { color, rect, cell } => {
                target.rect_filled(fit.snap_rect(rect), 0.0, ctx.palette.bricks[color.index()]);
                hatch::draw_brick(&target, fit, sprites, ctx, cell, rect);
            }
            Paint::HeaderBrick { shade, rect } => {
                target.rect_filled(fit.snap_rect(rect), 0.0, ctx.palette.header_brick(shade));
            }
            Paint::Anzeigen => {
                cluster::draw_anzeigen(&target, fit, sprites, ctx);
            }
            Paint::Fuel => {
                cluster::draw_fuel(&target, fit, sprites, ctx);
            }
            Paint::PersonalWidget { widget, rect } => {
                cluster::draw_personal_widget(&target, fit, sprites, ctx, widget, rect);
            }
            Paint::Feed { rect } => {
                if let Some(feed) = ctx.map
                    && let Some((u_max, v_max)) = feed.mode.video_uv_bounds()
                {
                    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(u_max, v_max));
                    let tint = if feed.live { Color32::WHITE } else { STALE_TINT };
                    target.image(feed.texture.id(), fit.rect(rect), uv, tint);
                }
            }
            Paint::Guidance { rect } => {
                cluster::draw_guidance(&target, fit, rect, ctx.cluster, ctx.palette);
            }
            Paint::NavigationWaiting => {
                labels::draw_navigation_waiting(
                    &target,
                    fit,
                    ctx.art.navigation,
                    ctx.vehicle.language,
                );
            }
            Paint::Regulation => {
                cluster::draw_regulation(&target, fit, sprites, ctx);
            }
            Paint::SpeedLimit => {
                if let Some(limit) = ctx.cluster.and_then(|c| c.nav.displayed_speed_limit()) {
                    cluster::draw_speed_limit(&target, fit, ctx.slots, limit);
                } else if ctx.vehicle.settings.speed_advisor {
                    draw_layer(&target, fit, sprites, ctx, "cl-speed-limit", Vec2::ZERO);
                }
            }
            Paint::Readings(group) => {
                if group == ReadingGroup::Scale && ctx.vehicle.driving.is_some() {
                    cluster::draw_speed_strip(&target, fit, sprites, ctx);
                } else {
                    cluster::draw_group(&target, fit, sprites, ctx, group);
                }
            }
        }
    }
}

fn draw_recipe(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    backdrop: Option<&'static str>,
    recipe: MotionRecipe,
) {
    let ids = ctx.art.recipe(recipe);
    let translated = ids.iter().any(|id| ctx.lettering(id).is_some());
    // Baking non-text layers (and any hatched backdrop) into one sprite before painting translated
    // lettering assumes translated text layers sit above all non-text layers in the recipe.
    sprites.draw(painter, fit, SpriteKey::Recipe { backdrop, recipe, translated }, || {
        let mut shapes: Vec<Cow<'_, Shape>> = Vec::new();
        if let Some(bg) = backdrop {
            push_backdrop(ctx, bg, &mut shapes);
        }
        shapes.extend(ids.iter().filter(|id| !translated || ctx.lettering(id).is_none()).flat_map(
            |id| {
                let id = id.as_str();
                ctx.art
                    .layer(id)
                    .iter()
                    .enumerate()
                    .map(move |(idx, shape)| ctx.palette.recolor_shape(id, idx, shape))
            },
        ));
        shapes
    });
    if translated {
        for id in ids {
            if let Some(text) = ctx.lettering(id) {
                text.draw(painter, fit, ctx.text_bounds(id), Vec2::ZERO);
            }
        }
    }
}

fn draw_layer(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    id: &'static str,
    offset: Vec2,
) {
    if let Some(text) = ctx.lettering(id) {
        text.draw(painter, fit, ctx.text_bounds(id), offset);
        return;
    }
    let paths = ctx.art.layer(id);
    if !paths.is_empty() {
        sprites.draw_offset(painter, fit, SpriteKey::Layer(id), offset, || {
            paths
                .iter()
                .enumerate()
                .map(|(path_idx, shape)| ctx.palette.recolor_shape(id, path_idx, shape))
                .collect()
        });
        hatch::draw_static_layer(painter, fit, sprites, ctx, id, offset);
    }
}
