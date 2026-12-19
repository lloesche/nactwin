//! The scene in the window: the canvas fitted uniformly into the space available, centred,
//! and the way back from the window to the scene for the pointer.

use eframe::egui::{Pos2, Rect, Vec2};

/// Where the scene is in the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    /// The canvas's top left corner, in points, on the pixel grid.
    origin: Pos2,
    /// Points per scene unit.
    scale: f32,
    pixels_per_point: f32,
    canvas: Vec2,
}

impl Fit {
    /// The largest fit of a `canvas` (scene units) into `available` (points), centred.
    pub fn new(available: Rect, canvas: Vec2, pixels_per_point: f32) -> Self {
        let scale = (available.width() / canvas.x).min(available.height() / canvas.y);
        let origin = available.center() - canvas * scale / 2.0;
        // On a whole pixel, so the scene's pre-rendered images map pixel to pixel.
        let origin = (origin.to_vec2() * pixels_per_point).round() / pixels_per_point;
        Fit { origin: origin.to_pos2(), scale, pixels_per_point, canvas }
    }

    /// The cockpit's scene fitted into `available`.
    pub fn cockpit(available: Rect, pixels_per_point: f32) -> Self {
        Fit::new(available, super::art::artwork().size, pixels_per_point)
    }

    pub fn canvas(&self) -> Vec2 {
        self.canvas
    }

    /// Points per scene unit.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Physical pixels per scene unit.
    pub fn pixels_per_unit(&self) -> f32 {
        self.scale * self.pixels_per_point
    }

    /// The whole canvas in the window.
    pub fn bounds(&self) -> Rect {
        Rect::from_min_size(self.origin, self.canvas * self.scale)
    }

    pub fn pos(&self, scene: Pos2) -> Pos2 {
        self.origin + scene.to_vec2() * self.scale
    }

    pub fn rect(&self, scene: Rect) -> Rect {
        Rect::from_min_max(self.pos(scene.min), self.pos(scene.max))
    }

    /// Maps `scene` into window points with both opposite edges snapped to the physical pixel grid,
    /// so neighbouring solid rectangles (such as mosaic bricks) meet without anti-aliased seams.
    pub fn snap_rect(&self, scene: Rect) -> Rect {
        let win = self.rect(scene);
        let p = self.pixels_per_point;
        let snap = |v: f32| (v * p).round() / p;
        Rect::from_min_max(
            Pos2::new(snap(win.min.x), snap(win.min.y)),
            Pos2::new(snap(win.max.x), snap(win.max.y)),
        )
    }

    /// The scene point under a window point.
    pub fn scene(&self, window: Pos2) -> Pos2 {
        ((window - self.origin) / self.scale).to_pos2()
    }
}

/// The pixel of a `size` output shown in `screen` (scene units) at the scene point `p`; `None`
/// outside the screen. The screen is half open: its right and bottom edges belong to the
/// next pixel beyond it.
pub fn output_pixel(screen: Rect, size: Vec2, p: Pos2) -> Option<(u16, u16)> {
    let rel = (p - screen.min) / screen.size() * size;
    let inside = (0.0..size.x).contains(&rel.x) && (0.0..size.y).contains(&rel.y);
    inside.then(|| (rel.x.floor() as u16, rel.y.floor() as u16))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    const CANVAS: Vec2 = vec2(2688.0, 1512.0);

    #[test]
    fn the_scene_fits_centred_with_bars() {
        // Wider than 16:9: bars left and right.
        let fit = Fit::new(Rect::from_min_size(Pos2::ZERO, vec2(2000.0, 756.0)), CANVAS, 1.0);
        assert_eq!(fit.scale(), 0.5);
        assert_eq!(fit.bounds(), Rect::from_min_size(pos2(328.0, 0.0), vec2(1344.0, 756.0)));
        // Taller: bars above and below; the origin lands on a whole pixel.
        let fit = Fit::new(Rect::from_min_size(Pos2::ZERO, vec2(1344.0, 1001.0)), CANVAS, 2.0);
        assert_eq!(fit.pos(Pos2::ZERO), pos2(0.0, 122.5));
        assert_eq!(fit.pixels_per_unit(), 1.0);
    }

    #[test]
    fn window_points_map_back_to_the_scene() {
        let fit =
            Fit::new(Rect::from_min_size(pos2(10.0, 20.0), vec2(1600.0, 900.0)), CANVAS, 1.25);
        for p in [pos2(0.0, 0.0), pos2(1816.0, 1164.0), pos2(2688.0, 1512.0)] {
            assert!((fit.scene(fit.pos(p)) - p).length() < 1e-2, "{p:?}");
        }
    }

    #[test]
    fn touches_map_to_output_pixels() {
        let screen = Rect::from_min_size(pos2(1416.0, 924.0), vec2(800.0, 480.0));
        let size = vec2(800.0, 480.0);
        assert_eq!(output_pixel(screen, size, pos2(1816.0, 1164.0)), Some((400, 240)));
        assert_eq!(output_pixel(screen, size, pos2(1416.0, 924.0)), Some((0, 0)));
        assert_eq!(output_pixel(screen, size, pos2(2215.9, 1403.9)), Some((799, 479)));
        assert_eq!(output_pixel(screen, size, pos2(2216.0, 1000.0)), None, "right edge");
        assert_eq!(output_pixel(screen, size, pos2(1500.0, 1404.0)), None, "bottom edge");
        assert_eq!(output_pixel(screen, size, pos2(1415.9, 1000.0)), None);
        // An output of another size is scaled to the screen.
        let half = vec2(400.0, 240.0);
        assert_eq!(output_pixel(screen, half, pos2(1816.0, 1164.0)), Some((200, 120)));
    }

    #[test]
    fn snapped_neighbouring_rects_share_exact_pixel_edges() {
        let fit = Fit::new(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), CANVAS, 1.25);
        let w = 800.0 / 6.0;
        let left = fit.snap_rect(Rect::from_min_size(pos2(1700.0, 132.0), vec2(w, 48.0)));
        let right = fit.snap_rect(Rect::from_min_size(pos2(1700.0 + w, 132.0), vec2(w, 48.0)));
        assert_eq!(left.max.x, right.min.x);
        assert_eq!(left.min.y, right.min.y);
        assert_eq!(left.max.y, right.max.y);
    }
}
