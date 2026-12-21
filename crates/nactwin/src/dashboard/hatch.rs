//! Repeatable 45° diagonal tile hatching for the 12-inch instrument cluster.
//!
//! Reads the single-cell stroked hatch geometry directly from `cluster-motion.json`'s `left-hatch`
//! (`137.8375 × 48` at `(1148.65, 132)`) and `tile-hatch` (`133⅓ × 48` at `(1700, 132)`), caches
//! each themed cell sprite once per pixel scale, and stamps it once per visible static or moving
//! tile clipped to that tile's pixel-snapped edges.

use std::borrow::Cow;
use std::sync::LazyLock;

use eframe::egui::{Painter, Pos2, Rect, Vec2};

use super::SpriteKey;
use super::art::geometry::Affine;
use super::art::{Artwork, Shape, artwork};
use super::fit::Fit;
use super::raster::Sprites;
use super::theme::ClusterPalette;
use super::upper::UpperContext;

/// Tolerance (in scene units) when validating tile and sweep cell dimensions against the hatch
/// artwork (`dark-texture` adds a 0.01-unit SVG overlap on each tile).
const CELL_SIZE_TOLERANCE: f32 = 0.05;

/// Static tiled cluster layers that receive per-tile 45° hatching from `left-hatch` / `tile-hatch`.
/// (`Personal-background` carries its own built-in `personal-hatch` and is excluded.)
const STATIC_HATCHED_LAYERS: [(&str, HatchCell); 4] = [
    ("left-tiles", HatchCell::Left),
    ("assist-texture", HatchCell::Right),
    ("dark-texture", HatchCell::Right),
    ("anzeigen-tiles", HatchCell::Right),
];

/// Which single-cell hatch pattern applies to a tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::dashboard) enum HatchCell {
    /// Left-pane gauge tile cell (`left-hatch`, `137.8375 × 48` from `(1148.65, 132)`).
    Left,
    /// Right-pane tile cell (`tile-hatch`, `133⅓ × 48` from `(1700, 132)`).
    Right,
}

impl HatchCell {
    const ALL: [Self; 2] = [Self::Left, Self::Right];

    const fn layer_id(self) -> &'static str {
        match self {
            Self::Left => "left-hatch",
            Self::Right => "tile-hatch",
        }
    }
}

struct StaticTiles {
    layer_id: &'static str,
    cell: HatchCell,
    tiles: Vec<Rect>,
}

struct HatchGeometry {
    origins: [Pos2; 2],
    static_layers: [StaticTiles; STATIC_HATCHED_LAYERS.len()],
}

fn raw_cell_bounds(art: &Artwork, cell: HatchCell) -> Rect {
    art.layer(cell.layer_id())
        .iter()
        .fold(Rect::NOTHING, |bounds, shape| bounds.union(shape.path.bounds()))
}

fn geometry() -> &'static HatchGeometry {
    static GEOMETRY: LazyLock<HatchGeometry> = LazyLock::new(|| {
        let art = artwork();
        let origins =
            [raw_cell_bounds(art, HatchCell::Left).min, raw_cell_bounds(art, HatchCell::Right).min];
        let static_layers = STATIC_HATCHED_LAYERS.map(|(layer_id, cell)| StaticTiles {
            layer_id,
            cell,
            tiles: art.layer(layer_id).iter().map(|shape| shape.path.bounds()).collect(),
        });
        HatchGeometry { origins, static_layers }
    });
    &GEOMETRY
}

/// Validates at startup that `left-hatch` and `tile-hatch` exist as stroked single-cell patterns
/// matching the cluster timing grid and every static tiled layer's tile rectangles.
pub(in crate::dashboard) fn check(art: &Artwork) -> Result<(), String> {
    let timing = &art.motion_timing;
    let mut cell_sizes = [Vec2::ZERO; 2];
    for cell in HatchCell::ALL {
        let id = cell.layer_id();
        let shapes = art.layer(id);
        if shapes.is_empty() {
            return Err(format!("cluster-motion.json: missing or empty hatch layer {id}"));
        }
        if !shapes.iter().all(|s| s.stroke.is_some()) {
            return Err(format!("cluster-motion.json: hatch layer {id} must be stroked"));
        }
        let bounds = raw_cell_bounds(art, cell);
        let expected_w = match cell {
            HatchCell::Left => timing.left_sweep_width(),
            HatchCell::Right => timing.brick_width(),
        };
        let expected_h = timing.brick_height();
        if !bounds.is_positive()
            || (bounds.width() - expected_w).abs() > CELL_SIZE_TOLERANCE
            || (bounds.height() - expected_h).abs() > CELL_SIZE_TOLERANCE
        {
            return Err(format!(
                "cluster-motion.json: {id} cell {:?} does not match expected {expected_w:.4}×{expected_h:.4}",
                bounds.size()
            ));
        }
        cell_sizes[cell as usize] = bounds.size();
    }
    for (layer_id, cell) in STATIC_HATCHED_LAYERS {
        let shapes = art.layer(layer_id);
        if shapes.is_empty() {
            return Err(format!("cluster-motion.json: missing or empty tiled layer {layer_id}"));
        }
        let cell_size = cell_sizes[cell as usize];
        for (idx, shape) in shapes.iter().enumerate() {
            let tile = shape.path.bounds();
            if (tile.width() - cell_size.x).abs() > CELL_SIZE_TOLERANCE
                || (tile.height() - cell_size.y).abs() > CELL_SIZE_TOLERANCE
            {
                return Err(format!(
                    "cluster-motion.json: {layer_id}[{idx}] size {:?} diverges from {} {:?}",
                    tile.size(),
                    cell.layer_id(),
                    cell_size
                ));
            }
        }
    }
    Ok(())
}

/// Stamps `cell`'s cached hatch sprite over a moving `Paint::Brick` rectangle `brick_rect`.
pub(in crate::dashboard) fn draw_brick(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    cell: HatchCell,
    brick_rect: Rect,
) {
    let origin = geometry().origins[cell as usize];
    draw_tile_at(painter, fit, sprites, ctx, cell, origin, brick_rect);
}

/// Stamps the matching hatch cell once per visible tile if `layer_id` is a static tiled layer
/// (`left-tiles`, `assist-texture`, `dark-texture`, `anzeigen-tiles`). No-op for other layers.
pub(in crate::dashboard) fn draw_static_layer(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    layer_id: &str,
    offset: Vec2,
) {
    let geom = geometry();
    let Some(entry) = geom.static_layers.iter().find(|entry| entry.layer_id == layer_id) else {
        return;
    };
    let origin = geom.origins[entry.cell as usize];
    for &tile in &entry.tiles {
        draw_tile_at(painter, fit, sprites, ctx, entry.cell, origin, tile.translate(offset));
    }
}

/// Returns themed hatch shapes translated onto every visible tile of static tiled layer `layer_id`
/// (empty for non-tiled layers), for compositing directly into a single cached sprite such as
/// `Paint::LayeredRecipe { backdrop: "assist-texture", .. }`.
pub(in crate::dashboard) fn static_layer_shapes(
    art: &Artwork,
    palette: &ClusterPalette,
    layer_id: &str,
) -> Vec<Shape> {
    let geom = geometry();
    let Some(entry) = geom.static_layers.iter().find(|entry| entry.layer_id == layer_id) else {
        return Vec::new();
    };
    let hatch_id = entry.cell.layer_id();
    let origin = geom.origins[entry.cell as usize];
    let cell_shapes: Vec<Cow<'_, Shape>> = art
        .layer(hatch_id)
        .iter()
        .enumerate()
        .map(|(idx, shape)| palette.recolor_shape(hatch_id, idx, shape))
        .collect();
    let mut out = Vec::with_capacity(entry.tiles.len() * cell_shapes.len());
    for &tile in &entry.tiles {
        let delta = tile.min - origin;
        let shift = Affine::from_array([1.0, 0.0, 0.0, 1.0, delta.x, delta.y]);
        for base in &cell_shapes {
            out.push(Shape {
                path: base.path.transformed(&shift),
                rule: base.rule,
                fill: base.fill.clone(),
                stroke: base.stroke.clone(),
            });
        }
    }
    out
}

fn draw_tile_at(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    cell: HatchCell,
    origin: Pos2,
    tile_rect: Rect,
) {
    let clip = painter.clip_rect().intersect(fit.snap_rect(tile_rect));
    if !clip.is_positive() {
        return;
    }
    let id = cell.layer_id();
    let clipped = painter.with_clip_rect(clip);
    sprites.draw_offset(&clipped, fit, SpriteKey::Layer(id), tile_rect.min - origin, || {
        ctx.art
            .layer(id)
            .iter()
            .enumerate()
            .map(|(idx, shape)| ctx.palette.recolor_shape(id, idx, shape))
            .collect()
    });
}

#[cfg(test)]
mod tests {
    use eframe::egui::{self, Pos2, RawInput, pos2, vec2};
    use nac_vuc::can::Vehicle as CarState;

    use super::*;
    use crate::dashboard::cluster::ClusterSlots;
    use crate::dashboard::theme::ClusterPalette;

    #[test]
    fn embedded_hatch_cells_and_tiled_layers_pass_validation() {
        let art = artwork();
        check(art).expect("embedded hatch artwork must match grid and tiled layers");

        let left = raw_cell_bounds(art, HatchCell::Left);
        assert!((left.min.x - 1148.65).abs() < 1e-2);
        assert!((left.min.y - 132.0).abs() < 1e-2);
        assert!((left.width() - 137.8375).abs() < 1e-2);
        assert!((left.height() - 48.0).abs() < 1e-2);

        let right = raw_cell_bounds(art, HatchCell::Right);
        assert!((right.min.x - 1700.0).abs() < 1e-2);
        assert!((right.min.y - 132.0).abs() < 1e-2);
        assert!((right.width() - (800.0 / 6.0)).abs() < 1e-2);
        assert!((right.height() - 48.0).abs() < 1e-2);

        let geom = geometry();
        assert_eq!(geom.origins, [left.min, right.min]);
        let static_ids: Vec<&str> = geom.static_layers.iter().map(|s| s.layer_id).collect();
        assert_eq!(static_ids, ["left-tiles", "assist-texture", "dark-texture", "anzeigen-tiles"]);
    }

    #[test]
    fn draw_static_layer_stamps_one_clipped_cached_sprite_per_visible_tile() {
        let art = artwork();
        let slots = ClusterSlots::from_artwork(art);
        let vehicle = CarState::default();
        let palette = ClusterPalette::builtin(&art.brick_colors);
        let frame = UpperContext {
            art,
            slots: &slots,
            vehicle: &vehicle,
            cluster: None,
            palette: &palette,
            map: None,
            acc_distance: Default::default(),
            regulation: None,
        };
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let mut sprites = Sprites::default();

        let owned_id = String::from("assist-texture");
        let out = crate::ui::test_frame(
            &ctx,
            RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                sprites.begin(&ctx, &fit);
                draw_static_layer(
                    ui.painter(),
                    &fit,
                    &mut sprites,
                    &frame,
                    "pane-night",
                    Vec2::ZERO,
                );
                draw_static_layer(
                    ui.painter(),
                    &fit,
                    &mut sprites,
                    &frame,
                    owned_id.as_str(),
                    Vec2::ZERO,
                );
            },
        );
        // Non-tiled `pane-night` emits nothing; `assist-texture` caches one `tile-hatch` sprite
        // and stamps it once per visible sparse tile (13), clipped to each tile's snapped edges.
        assert_eq!(sprites.keys().count(), 1);
        assert!(sprites.keys().any(|k| *k == SpriteKey::Layer("tile-hatch")));
        assert_eq!(out.shapes.len(), art.layer("assist-texture").len());
        for (clipped, shape) in out.shapes.iter().zip(art.layer("assist-texture")) {
            assert_eq!(clipped.clip_rect, fit.snap_rect(shape.path.bounds()));
        }
    }

    #[test]
    fn draw_brick_selects_cell_sprite_and_clips_against_outer_pane_edge() {
        let art = artwork();
        let slots = ClusterSlots::from_artwork(art);
        let vehicle = CarState::default();
        let palette = ClusterPalette::builtin(&art.brick_colors);
        let frame = UpperContext {
            art,
            slots: &slots,
            vehicle: &vehicle,
            cluster: None,
            palette: &palette,
            map: None,
            acc_distance: Default::default(),
            regulation: None,
        };
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let fit = Fit::cockpit(screen, 1.0);
        let mut sprites = Sprites::default();
        let timing = &art.motion_timing;
        let pane = timing.pane;

        // Left sweep brick fully inside body + right moving brick straddling the right pane edge.
        let left_brick = Rect::from_min_size(
            pos2(1200.0, 180.0),
            vec2(timing.left_sweep_width(), timing.brick_height()),
        );
        let straddling_brick = Rect::from_min_size(
            pos2(pane.max.x - 40.0, 228.0),
            vec2(timing.brick_width(), timing.brick_height()),
        );
        let off_pane_brick = Rect::from_min_size(
            pos2(pane.max.x + 10.0, 228.0),
            vec2(timing.brick_width(), timing.brick_height()),
        );

        let out = crate::ui::test_frame(
            &ctx,
            RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                sprites.begin(&ctx, &fit);
                draw_brick(ui.painter(), &fit, &mut sprites, &frame, HatchCell::Left, left_brick);
                let pane_painter = ui.painter().with_clip_rect(fit.rect(pane));
                draw_brick(
                    &pane_painter,
                    &fit,
                    &mut sprites,
                    &frame,
                    HatchCell::Right,
                    straddling_brick,
                );
                draw_brick(
                    &pane_painter,
                    &fit,
                    &mut sprites,
                    &frame,
                    HatchCell::Right,
                    off_pane_brick,
                );
            },
        );
        assert!(sprites.keys().any(|k| *k == SpriteKey::Layer("left-hatch")));
        assert!(sprites.keys().any(|k| *k == SpriteKey::Layer("tile-hatch")));
        assert_eq!(out.shapes.len(), 2, "off-pane brick must emit nothing");
        assert_eq!(out.shapes[0].clip_rect, fit.snap_rect(left_brick));
        assert_eq!(
            out.shapes[1].clip_rect,
            fit.rect(pane).intersect(fit.snap_rect(straddling_brick))
        );
    }

    #[test]
    fn static_layer_shapes_places_one_hatch_per_visible_tile_for_composited_recipes() {
        let art = artwork();
        let palette = ClusterPalette::builtin(&art.brick_colors);
        assert!(static_layer_shapes(art, &palette, "pane-night").is_empty());

        let shapes = static_layer_shapes(art, &palette, "assist-texture");
        let tiles = art.layer("assist-texture");
        assert_eq!(shapes.len(), tiles.len());
        for (hatched, tile) in shapes.iter().zip(tiles) {
            let hb = hatched.path.bounds();
            let tb = tile.path.bounds();
            assert!((hb.min.x - tb.min.x).abs() < 0.05 && (hb.min.y - tb.min.y).abs() < 0.05);
            assert!(
                (hb.width() - tb.width()).abs() < 0.05 && (hb.height() - tb.height()).abs() < 0.05
            );
        }
    }
}
