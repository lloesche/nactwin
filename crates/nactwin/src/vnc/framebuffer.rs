//! The client's copy of the guest's framebuffer, updated rectangle by rectangle.

use super::protocol::{PixelFormat, Rect, RectContent};

/// An area of the framebuffer, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Area {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Area { x, y, width, height }
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn union(self, other: Area) -> Area {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Area::new(x, y, right - x, bottom - y)
    }

    pub fn intersects(&self, other: &Area) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

/// RGBA pixels of the remote screen plus the area changed since the last [`take_damage`].
///
/// [`take_damage`]: Framebuffer::take_damage
#[derive(Clone, Debug, Default)]
pub struct Framebuffer {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    damage: Option<Area>,
}

impl Framebuffer {
    pub fn new(width: u16, height: u16) -> Self {
        let mut fb = Framebuffer::default();
        fb.resize(width, height);
        fb
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Clears to black at a new size; everything counts as changed.
    pub fn resize(&mut self, width: u16, height: u16) {
        self.width = u32::from(width);
        self.height = u32::from(height);
        self.rgba = [0, 0, 0, 255].repeat(self.width as usize * self.height as usize);
        self.damage = Some(self.full());
    }

    pub fn full(&self) -> Area {
        Area::new(0, 0, self.width, self.height)
    }

    /// The area changed since the previous call, if any.
    pub fn take_damage(&mut self) -> Option<Area> {
        self.damage.take()
    }

    /// Applies one rectangle of an update. Rectangles reaching outside the framebuffer are
    /// clipped (a well-behaved server never sends them).
    pub fn apply(&mut self, rect: &Rect, pf: &PixelFormat) {
        let area = Area::new(
            u32::from(rect.x),
            u32::from(rect.y),
            u32::from(rect.width),
            u32::from(rect.height),
        );
        match &rect.content {
            RectContent::Raw(pixels) => self.put_raw(area, pixels, pf),
            RectContent::CopyRect { src_x, src_y } => {
                self.copy(u32::from(*src_x), u32::from(*src_y), area)
            }
            RectContent::DesktopSize => {
                self.resize(rect.width, rect.height);
                return;
            }
        }
        self.mark(area);
    }

    fn mark(&mut self, area: Area) {
        let area = self.clip(area);
        if !area.is_empty() {
            self.damage = Some(self.damage.map_or(area, |d| d.union(area)));
        }
    }

    fn clip(&self, a: Area) -> Area {
        let width = a.width.min(self.width.saturating_sub(a.x));
        let height = a.height.min(self.height.saturating_sub(a.y));
        Area::new(a.x, a.y, width, height)
    }

    fn put_raw(&mut self, area: Area, pixels: &[u8], pf: &PixelFormat) {
        let bpp = pf.bytes_per_pixel();
        let visible = self.clip(area);
        for row in 0..visible.height {
            let src_row = &pixels[(row * area.width) as usize * bpp..];
            let dst = self.offset(area.x, area.y + row);
            for col in 0..visible.width as usize {
                let rgba = pf.decode(&src_row[col * bpp..(col + 1) * bpp]);
                self.rgba[dst + col * 4..dst + col * 4 + 4].copy_from_slice(&rgba);
            }
        }
    }

    fn copy(&mut self, src_x: u32, src_y: u32, dst: Area) {
        let src = self.clip(Area::new(src_x, src_y, dst.width, dst.height));
        let dst = self.clip(Area::new(dst.x, dst.y, src.width, src.height));
        let row_bytes = dst.width as usize * 4;
        // Source and destination may overlap: copy the rows in an order that reads each source
        // row before it is overwritten.
        let rows: Box<dyn Iterator<Item = u32>> =
            if dst.y > src.y { Box::new((0..dst.height).rev()) } else { Box::new(0..dst.height) };
        for row in rows {
            let from = self.offset(src.x, src.y + row);
            let to = self.offset(dst.x, dst.y + row);
            self.rgba.copy_within(from..from + row_bytes, to);
        }
    }

    fn offset(&self, x: u32, y: u32) -> usize {
        (y as usize * self.width as usize + x as usize) * 4
    }

    /// The RGBA pixels of an area (clipped to the framebuffer), row by row.
    pub fn region(&self, area: Area) -> (Area, Vec<u8>) {
        let area = self.clip(area);
        let mut out = Vec::with_capacity(area.width as usize * area.height as usize * 4);
        for row in 0..area.height {
            let start = self.offset(area.x, area.y + row);
            out.extend_from_slice(&self.rgba[start..start + area.width as usize * 4]);
        }
        (area, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(x: u16, y: u16, w: u16, h: u16, bgrx: &[[u8; 4]]) -> Rect {
        Rect { x, y, width: w, height: h, content: RectContent::Raw(bgrx.concat()) }
    }

    fn pixel(fb: &Framebuffer, x: u32, y: u32) -> [u8; 4] {
        fb.region(Area::new(x, y, 1, 1)).1.try_into().unwrap()
    }

    #[test]
    fn raw_rectangles_land_in_place() {
        let pf = PixelFormat::BGRX;
        let mut fb = Framebuffer::new(4, 3);
        assert_eq!(fb.take_damage(), Some(Area::new(0, 0, 4, 3)));

        fb.apply(&raw(1, 1, 2, 1, &[[1, 2, 3, 0], [4, 5, 6, 0]]), &pf);

        assert_eq!(pixel(&fb, 1, 1), [3, 2, 1, 255]);
        assert_eq!(pixel(&fb, 2, 1), [6, 5, 4, 255]);
        assert_eq!(pixel(&fb, 0, 1), [0, 0, 0, 255]);
        assert_eq!(fb.take_damage(), Some(Area::new(1, 1, 2, 1)));
        assert_eq!(fb.take_damage(), None);
    }

    #[test]
    fn damage_accumulates_and_clips() {
        let pf = PixelFormat::BGRX;
        let mut fb = Framebuffer::new(4, 4);
        fb.take_damage();
        fb.apply(&raw(0, 0, 1, 1, &[[0; 4]]), &pf);
        fb.apply(&raw(3, 2, 2, 1, &[[9, 9, 9, 0], [7, 7, 7, 0]]), &pf);
        assert_eq!(fb.take_damage(), Some(Area::new(0, 0, 4, 3)));
        assert_eq!(pixel(&fb, 3, 2), [9, 9, 9, 255]);
    }

    #[test]
    fn copy_rect_handles_overlap() {
        let pf = PixelFormat::BGRX;
        let mut fb = Framebuffer::new(1, 4);
        let column = [[1, 0, 0, 0], [2, 0, 0, 0], [3, 0, 0, 0], [4, 0, 0, 0]];
        fb.apply(&raw(0, 0, 1, 4, &column), &pf);

        // Scroll down by one: rows 0..3 move to 1..4.
        let copy = Rect {
            x: 0,
            y: 1,
            width: 1,
            height: 3,
            content: RectContent::CopyRect { src_x: 0, src_y: 0 },
        };
        fb.apply(&copy, &pf);

        let blue: Vec<u8> = (0..4).map(|y| pixel(&fb, 0, y)[2]).collect();
        assert_eq!(blue, [1, 1, 2, 3]);

        // And back up.
        let copy = Rect { y: 0, content: RectContent::CopyRect { src_x: 0, src_y: 1 }, ..copy };
        fb.apply(&copy, &pf);
        let blue: Vec<u8> = (0..4).map(|y| pixel(&fb, 0, y)[2]).collect();
        assert_eq!(blue, [1, 2, 3, 3]);
    }

    #[test]
    fn desktop_size_resizes() {
        let mut fb = Framebuffer::new(4, 4);
        fb.take_damage();
        let resize =
            Rect { x: 0, y: 0, width: 1600, height: 480, content: RectContent::DesktopSize };
        fb.apply(&resize, &PixelFormat::BGRX);
        assert_eq!((fb.width(), fb.height()), (1600, 480));
        assert_eq!(fb.take_damage(), Some(Area::new(0, 0, 1600, 480)));
    }

    #[test]
    fn areas() {
        let a = Area::new(0, 0, 800, 480);
        let b = Area::new(800, 0, 800, 480);
        assert!(!a.intersects(&b));
        assert!(a.intersects(&Area::new(799, 479, 2, 2)));
        assert_eq!(a.union(b), Area::new(0, 0, 1600, 480));
        assert_eq!(Area::new(5, 5, 0, 0).union(b), b);
    }
}
