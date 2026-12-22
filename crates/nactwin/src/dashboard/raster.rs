//! Rasterising the artwork: shapes become anti-aliased pixels with tiny-skia, and the pixels
//! become textures the frame draws as plain images.
//!
//! The cockpit is drawn as a stack of sprites, each a group of layers rendered once at the
//! window's pixel scale into an image just large enough for it. A frame then costs a handful of
//! textured rectangles. When the window's size changes, the sprites drawn so far are stretched
//! for a moment and rendered afresh once the size has settled.

use std::borrow::Borrow;
use std::collections::HashMap;

use eframe::egui::{
    Color32, ColorImage, Context, Painter, Pos2, Rect, TextureHandle, TextureOptions, Vec2, pos2,
};
use tiny_skia::{
    FillRule as SkiaRule, GradientStop, LineCap, LineJoin, LinearGradient, Pixmap, Point,
    RadialGradient, Shader, SpreadMode, StrokeDash, Transform,
};

use super::art::geometry::{Affine, Path, Segment};
use super::art::{Cap, Color, FillRule, GradientShape, Join, Paint, Shape};
use super::fit::Fit;

/// How long the window's size must stay put before the sprites are rendered at the new size.
const SETTLE_SECS: f64 = 0.15;

/// Pixels of shapes, and where they go on the canvas.
#[derive(Debug)]
pub struct Raster {
    pub pixmap: Pixmap,
    /// The image's area, in scene units.
    pub area: Rect,
}

impl Raster {
    /// Tests a mask rendered at one pixel per scene unit.
    pub(super) fn covers(&self, point: Pos2) -> bool {
        let local = point - self.area.min;
        self.area.contains(point)
            && self.pixmap.pixel(local.x as u32, local.y as u32).is_some_and(|p| p.alpha() > 0)
    }
}

/// Renders `shapes` (in scene units) at `scale` pixels per unit into an image covering just
/// them, inside the canvas `canvas`. `None` if nothing of them is on the canvas.
pub fn render<S: Borrow<Shape>>(
    shapes: impl IntoIterator<Item = S> + Clone,
    canvas: Rect,
    scale: f32,
) -> Option<Raster> {
    let bounds =
        shapes.clone().into_iter().fold(Rect::NOTHING, |b, s| b.union(s.borrow().bounds()));
    let bounds = bounds.intersect(canvas);
    if !bounds.is_positive() {
        return None;
    }
    // Whole pixels, so the image lands on the pixel grid.
    let min = (bounds.min.to_vec2() * scale).floor();
    let max = (bounds.max.to_vec2() * scale).ceil();
    let size = max - min;
    let mut pixmap = Pixmap::new(size.x as u32, size.y as u32)?;
    let transform = Transform::from_row(scale, 0.0, 0.0, scale, -min.x, -min.y);
    for shape in shapes {
        draw(&mut pixmap, shape.borrow(), transform);
    }
    let area = Rect::from_min_max((min / scale).to_pos2(), (max / scale).to_pos2());
    Some(Raster { pixmap, area })
}

fn draw(pixmap: &mut Pixmap, shape: &Shape, transform: Transform) {
    let Some(path) = skia_path(&shape.path) else { return };
    if let Some(fill) = &shape.fill {
        let rule = match shape.rule {
            FillRule::NonZero => SkiaRule::Winding,
            FillRule::EvenOdd => SkiaRule::EvenOdd,
        };
        pixmap.fill_path(&path, &skia_paint(fill), rule, transform, None);
    }
    if let Some(stroke) = &shape.stroke {
        let style = tiny_skia::Stroke {
            width: stroke.width,
            miter_limit: 4.0,
            line_cap: match stroke.cap {
                Cap::Butt => LineCap::Butt,
                Cap::Round => LineCap::Round,
                Cap::Square => LineCap::Square,
            },
            line_join: match stroke.join {
                Join::Miter => LineJoin::Miter,
                Join::Round => LineJoin::Round,
                Join::Bevel => LineJoin::Bevel,
            },
            dash: stroke.dash.clone().and_then(|dash| StrokeDash::new(dash, 0.0)),
        };
        pixmap.stroke_path(&path, &skia_paint(&stroke.paint), &style, transform, None);
    }
}

fn skia_path(path: &Path) -> Option<tiny_skia::Path> {
    let mut builder = tiny_skia::PathBuilder::new();
    for segment in &path.segments {
        match *segment {
            Segment::MoveTo(p) => builder.move_to(p.x, p.y),
            Segment::LineTo(p) => builder.line_to(p.x, p.y),
            Segment::QuadTo(c, p) => builder.quad_to(c.x, c.y, p.x, p.y),
            Segment::CubicTo(c1, c2, p) => builder.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y),
            Segment::Close => builder.close(),
        }
    }
    builder.finish()
}

fn skia_paint(paint: &Paint) -> tiny_skia::Paint<'static> {
    let shader = match paint {
        Paint::Solid(color) => Shader::SolidColor(skia_color(*color)),
        Paint::Gradient(gradient) => {
            let stops: Vec<GradientStop> = gradient
                .stops
                .iter()
                .map(|&(offset, color)| GradientStop::new(offset, skia_color(color)))
                .collect();
            // A gradient of zero extent shows its last colour, as in SVG.
            let last =
                gradient.stops.last().map_or(tiny_skia::Color::TRANSPARENT, |s| skia_color(s.1));
            let transform = skia_transform(&gradient.transform);
            let shader = match gradient.shape {
                GradientShape::Linear { from, to } => {
                    LinearGradient::new(point(from), point(to), stops, SpreadMode::Pad, transform)
                }
                GradientShape::Radial { center, radius } => RadialGradient::new(
                    point(center),
                    point(center),
                    radius,
                    stops,
                    SpreadMode::Pad,
                    transform,
                ),
            };
            shader.unwrap_or(Shader::SolidColor(last))
        }
    };
    tiny_skia::Paint { shader, anti_alias: true, ..Default::default() }
}

fn skia_color(color: Color) -> tiny_skia::Color {
    let [r, g, b] = color.rgb;
    let mut skia = tiny_skia::Color::from_rgba8(r, g, b, 255);
    skia.set_alpha(color.alpha.clamp(0.0, 1.0));
    skia
}

fn point(p: Pos2) -> Point {
    Point::from_xy(p.x, p.y)
}

fn skia_transform(m: &Affine) -> Transform {
    Transform::from_row(m.a, m.b, m.c, m.d, m.e, m.f)
}

/// A rendered group of layers, on the GPU.
pub(super) struct Sprite {
    pub(super) texture: TextureHandle,
    pub(super) area: Rect,
}

/// The sprites at one pixel scale, rendered as they are first drawn.
pub struct Sprites<K> {
    /// Pixels per scene unit the sprites were rendered at.
    scale: f32,
    sprites: HashMap<K, Option<Sprite>>,
    /// The window's new scale while it settles, and since when the window has had it.
    pending: Option<(f32, f64)>,
}

impl<K> Default for Sprites<K> {
    fn default() -> Self {
        Sprites { scale: 0.0, sprites: HashMap::new(), pending: None }
    }
}

impl<K: Clone + Eq + std::hash::Hash + std::fmt::Debug> Sprites<K> {
    /// Call at the start of a frame: keeps the sprites while the window's size is changing, and
    /// lets them go once it has settled at a new one.
    pub fn begin(&mut self, ctx: &Context, fit: &Fit) {
        self.settle(fit.pixels_per_unit(), ctx.input(|i| i.time));
        if self.pending.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(SETTLE_SECS));
        }
    }

    /// Follows the window's `scale` at time `now`: a new scale is taken on once the window has
    /// kept it for a while (right away while there is nothing to stretch), which drops the
    /// sprites to be rendered afresh.
    fn settle(&mut self, scale: f32, now: f64) {
        if scale == self.scale {
            self.pending = None;
            return;
        }
        let since = match self.pending {
            Some((pending, since)) if pending == scale => since,
            _ => now,
        };
        if self.sprites.is_empty() || now - since >= SETTLE_SECS {
            self.sprites.clear();
            self.scale = scale;
            self.pending = None;
        } else {
            self.pending = Some((scale, since));
        }
    }

    /// Drops cached sprites whose keys fail `keep`, leaving unaffected sprites (such as static
    /// cockpit plates and control poses) uploaded on the GPU.
    pub fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        self.sprites.retain(|key, _| keep(key));
    }

    #[cfg(test)]
    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.sprites.keys()
    }

    #[cfg(test)]
    pub(crate) fn texture_id(&self, key: &K) -> Option<eframe::egui::TextureId> {
        self.sprites.get(key)?.as_ref().map(|sprite| sprite.texture.id())
    }

    /// Draws the sprite `key`, rendering it from `shapes` (scene units) the first time.
    pub fn draw<S: Borrow<Shape>>(
        &mut self,
        painter: &Painter,
        fit: &Fit,
        key: K,
        shapes: impl FnOnce() -> Vec<S>,
    ) {
        self.draw_offset(painter, fit, key, Vec2::ZERO, shapes);
    }

    /// Draws the sprite `key` translated by `offset` (in scene units), rendering it from `shapes`
    /// the first time. Clipping and opacity are taken from `painter`.
    pub fn draw_offset<S: Borrow<Shape>>(
        &mut self,
        painter: &Painter,
        fit: &Fit,
        key: K,
        offset: Vec2,
        shapes: impl FnOnce() -> Vec<S>,
    ) {
        let canvas = Rect::from_min_size(Pos2::ZERO, fit.canvas());
        self.draw_in_canvas(painter, fit, key, offset, canvas, shapes);
    }

    /// Draws a moving strip sprite whose source shapes extend into negative scene coordinates,
    /// preserving negative coordinates until after `offset` is applied (the caller clips `painter`).
    pub fn draw_strip<S: Borrow<Shape>>(
        &mut self,
        painter: &Painter,
        fit: &Fit,
        key: K,
        offset: Vec2,
        shapes: impl FnOnce() -> Vec<S>,
    ) {
        self.draw_in_canvas(painter, fit, key, offset, Rect::EVERYTHING, shapes);
    }

    fn draw_in_canvas<S: Borrow<Shape>>(
        &mut self,
        painter: &Painter,
        fit: &Fit,
        key: K,
        offset: Vec2,
        canvas: Rect,
        shapes: impl FnOnce() -> Vec<S>,
    ) {
        if let Some(sprite) = self.sprite(painter, key, canvas, shapes) {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            let dest = fit.rect(sprite.area.translate(offset));
            painter.image(sprite.texture.id(), dest, uv, Color32::WHITE);
        }
    }

    /// Rotate the cached quad, keeping the texture independent of the angle.
    pub fn draw_rotated<S: Borrow<Shape>>(
        &mut self,
        painter: &Painter,
        fit: &Fit,
        key: K,
        pivot: Pos2,
        rotation: eframe::egui::emath::Rot2,
        shapes: impl FnOnce() -> Vec<S>,
    ) {
        if let Some(sprite) = self.sprite(painter, key, Rect::EVERYTHING, shapes) {
            let mut mesh = eframe::egui::Mesh::with_texture(sprite.texture.id());
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            mesh.add_rect_with_uv(fit.rect(sprite.area), uv, Color32::WHITE);
            mesh.rotate(rotation, fit.pos(pivot));
            painter.add(mesh);
        }
    }

    pub(super) fn sprite<S: Borrow<Shape>>(
        &mut self,
        painter: &Painter,
        key: K,
        canvas: Rect,
        shapes: impl FnOnce() -> Vec<S>,
    ) -> Option<&Sprite> {
        let scale = self.scale;
        self.sprites
            .entry(key.clone())
            .or_insert_with(|| {
                let started = std::time::Instant::now();
                let list = shapes();
                let raster = render(list.iter().map(Borrow::borrow), canvas, scale)?;
                log::debug!("rendered {key:?} at {scale:.3} px/unit in {:?}", started.elapsed());
                let size = [raster.pixmap.width() as usize, raster.pixmap.height() as usize];
                let image = ColorImage::from_rgba_premultiplied(size, raster.pixmap.data());
                let texture = painter.ctx().load_texture(
                    format!("cockpit {key:?}"),
                    image,
                    TextureOptions::LINEAR,
                );
                Some(Sprite { texture, area: raster.area })
            })
            .as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::Stroke;
    use eframe::egui::vec2;

    fn square(fill: Option<Paint>, stroke: Option<Stroke>) -> Shape {
        let p = |x, y| pos2(x, y);
        Shape {
            path: Path {
                segments: vec![
                    Segment::MoveTo(p(10.0, 10.0)),
                    Segment::LineTo(p(20.0, 10.0)),
                    Segment::LineTo(p(20.0, 20.0)),
                    Segment::LineTo(p(10.0, 20.0)),
                    Segment::Close,
                ],
            },
            rule: FillRule::NonZero,
            fill,
            stroke,
        }
    }

    fn pixel(raster: &Raster, x: u32, y: u32) -> [u8; 4] {
        let c = raster.pixmap.pixel(x, y).unwrap();
        [c.red(), c.green(), c.blue(), c.alpha()]
    }

    #[test]
    fn shapes_render_into_an_image_just_their_size() {
        let red = Paint::Solid(Color { rgb: [255, 0, 0], alpha: 1.0 });
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0));
        let raster = render(&[square(Some(red), None)], canvas, 2.0).unwrap();
        assert_eq!(raster.area, Rect::from_min_max(pos2(10.0, 10.0), pos2(20.0, 20.0)));
        assert_eq!((raster.pixmap.width(), raster.pixmap.height()), (20, 20));
        assert_eq!(pixel(&raster, 10, 10), [255, 0, 0, 255]);
    }

    #[test]
    fn strokes_and_gradients() {
        let half_blue = Paint::Solid(Color { rgb: [0, 0, 255], alpha: 0.5 });
        let stroke =
            Stroke { paint: half_blue, width: 2.0, cap: Cap::Butt, join: Join::Miter, dash: None };
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0));
        let raster = render(&[square(None, Some(stroke))], canvas, 1.0).unwrap();
        // The stroke straddles the edge at x = 10; the inside stays empty.
        let edge = pixel(&raster, 10 - raster.area.min.x as u32, 15 - raster.area.min.y as u32);
        assert_eq!(edge[3], 128);
        assert_eq!(
            pixel(&raster, 15 - raster.area.min.x as u32, 15 - raster.area.min.y as u32)[3],
            0
        );

        let black = Color { rgb: [0, 0, 0], alpha: 1.0 };
        let white = Color { rgb: [255, 255, 255], alpha: 1.0 };
        let gradient = Paint::Gradient(crate::dashboard::art::Gradient {
            shape: GradientShape::Linear { from: pos2(0.0, 0.0), to: pos2(1.0, 0.0) },
            stops: vec![(0.0, black), (1.0, white)],
            // The unit gradient stretched over the square, as the artwork's matrices do.
            transform: Affine::from_array([10.0, 0.0, 0.0, 10.0, 10.0, 10.0]),
        });
        let raster = render(&[square(Some(gradient), None)], canvas, 1.0).unwrap();
        let [left, middle, right] = [0, 5, 9].map(|x| pixel(&raster, x, 5)[0]);
        assert!(
            left < 20 && (110..150).contains(&middle) && right > 230,
            "{left} {middle} {right}"
        );
    }

    #[test]
    fn sprites_follow_a_new_size_once_it_has_settled() {
        let mut sprites = Sprites::<u8>::default();
        sprites.settle(1.0, 0.0);
        assert_eq!(sprites.scale, 1.0, "nothing to stretch yet");
        sprites.sprites.insert(0, None);
        // A continuous resize: the scale keeps changing, the sprites stay.
        for (k, now) in [0.1, 0.2, 0.3, 0.4].into_iter().enumerate() {
            sprites.settle(1.0 + k as f32 * 0.1 + 0.1, now);
            assert_eq!(sprites.scale, 1.0, "at {now}");
            assert!(!sprites.sprites.is_empty());
        }
        // Held still, the last size is taken on after the settling time.
        sprites.settle(1.4, 0.5);
        assert_eq!(sprites.scale, 1.0);
        sprites.settle(1.4, 0.4 + SETTLE_SECS);
        assert_eq!(sprites.scale, 1.4);
        assert!(sprites.sprites.is_empty() && sprites.pending.is_none());
    }

    #[test]
    fn nothing_off_the_canvas() {
        let red = Paint::Solid(Color { rgb: [255, 0, 0], alpha: 1.0 });
        let canvas = Rect::from_min_size(pos2(50.0, 50.0), vec2(10.0, 10.0));
        assert!(render(&[square(Some(red), None)], canvas, 1.0).is_none());
    }

    #[test]
    fn everything_canvas_preserves_negative_strip_coordinates() {
        let red = Paint::Solid(Color { rgb: [255, 0, 0], alpha: 1.0 });
        let p = |x, y| pos2(x, y);
        let negative_square = Shape {
            path: Path {
                segments: vec![
                    Segment::MoveTo(p(10.0, -40.0)),
                    Segment::LineTo(p(20.0, -40.0)),
                    Segment::LineTo(p(20.0, -30.0)),
                    Segment::LineTo(p(10.0, -30.0)),
                    Segment::Close,
                ],
            },
            rule: FillRule::NonZero,
            fill: Some(red),
            stroke: None,
        };
        let scene = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0));
        assert!(render(std::slice::from_ref(&negative_square), scene, 1.0).is_none());
        let raster = render(&[negative_square], Rect::EVERYTHING, 1.0).unwrap();
        assert_eq!(raster.area, Rect::from_min_max(pos2(10.0, -40.0), pos2(20.0, -30.0)));
        assert_eq!(pixel(&raster, 5, 5), [255, 0, 0, 255]);
    }

    #[test]
    fn sprites_retain_drops_only_filtered_keys_and_preserves_scale() {
        let mut sprites = Sprites::<u8>::default();
        sprites.settle(1.5, 0.0);
        for key in [0u8, 1, 2, 3] {
            sprites.sprites.insert(key, None);
        }
        sprites.retain(|&k| k < 2);
        assert_eq!(sprites.scale, 1.5);
        assert!(sprites.sprites.contains_key(&0));
        assert!(sprites.sprites.contains_key(&1));
        assert!(!sprites.sprites.contains_key(&2));
        assert!(!sprites.sprites.contains_key(&3));
    }
}
