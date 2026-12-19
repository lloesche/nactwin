//! 32-bit images and transfers from and to foreign pixel memory.

use alloc::vec;
use alloc::vec::Vec;

use crate::Rect;

/// How an image's 32-bit pixels (`0xAARRGGBB`) are to be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelFormat {
    /// ARGB: the top byte is alpha. Otherwise XRGB: the top byte is ignored, pixels are opaque.
    pub has_alpha: bool,
    /// Color channels are already multiplied by alpha (Wayland's convention for clients).
    pub premultiplied: bool,
}

impl PixelFormat {
    pub const XRGB: Self = Self { has_alpha: false, premultiplied: false };
    pub const ARGB: Self = Self { has_alpha: true, premultiplied: false };
    pub const ARGB_PREMULTIPLIED: Self = Self { has_alpha: true, premultiplied: true };
}

/// An owned image of 32-bit pixels, row-major without padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pixels: Vec<u32>,
    width: usize,
    height: usize,
    format: PixelFormat,
}

impl Image {
    /// A zeroed (transparent black) image.
    pub fn new(width: usize, height: usize, format: PixelFormat) -> Self {
        Self { pixels: vec![0; width * height], width, height, format }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn format(&self) -> PixelFormat {
        self.format
    }

    /// The whole image as a rectangle at the origin.
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    /// The ARGB value at `(x, y)`; XRGB pixels read as opaque.
    pub fn pixel(&self, x: usize, y: usize) -> Option<u32> {
        let pixel = *self.row(y)?.get(x)?;
        Some(if self.format.has_alpha { pixel } else { pixel | 0xff00_0000 })
    }

    pub(crate) fn row(&self, y: usize) -> Option<&[u32]> {
        (y < self.height).then(|| &self.pixels[y * self.width..][..self.width])
    }

    pub(crate) fn row_mut(&mut self, y: usize) -> Option<&mut [u32]> {
        (y < self.height).then(|| &mut self.pixels[y * self.width..][..self.width])
    }

    /// Zeroes the part of `rect` inside the image.
    pub fn clear(&mut self, rect: Rect) {
        let Some(rect) = self.bounds().intersect(&rect) else { return };
        for y in rect.y1..rect.y2 {
            let row = self.row_mut(y as usize).expect("clipped");
            row[rect.x1 as usize..rect.x2 as usize].fill(0);
        }
    }

    /// Copies `src_rect` of `src` unchanged to `(x, y)`, clipped to both images.
    pub fn load(&mut self, (x, y): (i32, i32), src: &Pixels, src_rect: Rect) {
        let Some(((x, y), src_rect)) = clip_copy(&src.bounds(), &src_rect, &self.bounds(), (x, y))
        else {
            return;
        };
        let width = src_rect.width() as usize;
        for row in 0..src_rect.height() {
            let src_row = src.row(src_rect.y1 + row, src_rect.x1, width);
            let dst_row = self.row_mut((y + row) as usize).expect("clipped");
            let dst_row = &mut dst_row[x as usize..][..width];
            for (dst, src) in dst_row.iter_mut().zip(src_row.as_chunks::<4>().0) {
                *dst = u32::from_ne_bytes(*src);
            }
        }
    }

    /// Copies `src_rect` of this image unchanged to `(x, y)` of `dst`, clipped to both.
    pub fn store(&self, src_rect: Rect, dst: &mut PixelsMut, (x, y): (i32, i32)) {
        let Some(((x, y), src_rect)) = clip_copy(&self.bounds(), &src_rect, &dst.bounds(), (x, y))
        else {
            return;
        };
        let width = src_rect.width() as usize;
        for row in 0..src_rect.height() {
            let src_row = self.row((src_rect.y1 + row) as usize).expect("clipped");
            let src_row = &src_row[src_rect.x1 as usize..][..width];
            let dst_row = dst.row_mut(y + row, x, width);
            for (dst, src) in dst_row.as_chunks_mut::<4>().0.iter_mut().zip(src_row) {
                *dst = src.to_ne_bytes();
            }
        }
    }
}

/// 32-bit pixels in memory owned by someone else: a client's shared-memory buffer, a caller's
/// destination, the framebuffer. Rows are `stride` bytes apart and need not be aligned.
#[derive(Clone, Copy, Debug)]
pub struct Pixels<'a> {
    bytes: &'a [u8],
    width: usize,
    height: usize,
    stride: usize,
}

/// Writable [`Pixels`].
#[derive(Debug)]
pub struct PixelsMut<'a> {
    bytes: &'a mut [u8],
    width: usize,
    height: usize,
    stride: usize,
}

/// The number of bytes that `height` rows of `width` pixels, `stride` bytes apart, span;
/// `None` if the rows would overlap or the size overflows.
pub fn span(width: usize, height: usize, stride: usize) -> Option<usize> {
    let row = width.checked_mul(4)?;
    if height == 0 {
        return Some(0);
    }
    (stride >= row).then_some(())?;
    (height - 1).checked_mul(stride)?.checked_add(row)
}

impl<'a> Pixels<'a> {
    /// Views `bytes` as `height` rows of `width` pixels; `None` if `bytes` is too short.
    pub fn new(bytes: &'a [u8], width: usize, height: usize, stride: usize) -> Option<Self> {
        (span(width, height, stride)? <= bytes.len()).then_some(Self {
            bytes,
            width,
            height,
            stride,
        })
    }

    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    fn row(&self, y: i32, x: i32, width: usize) -> &[u8] {
        let start = y as usize * self.stride + x as usize * 4;
        &self.bytes[start..start + width * 4]
    }
}

impl<'a> PixelsMut<'a> {
    /// Views `bytes` as `height` rows of `width` pixels; `None` if `bytes` is too short.
    pub fn new(bytes: &'a mut [u8], width: usize, height: usize, stride: usize) -> Option<Self> {
        (span(width, height, stride)? <= bytes.len()).then_some(Self {
            bytes,
            width,
            height,
            stride,
        })
    }

    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    fn row_mut(&mut self, y: i32, x: i32, width: usize) -> &mut [u8] {
        let start = y as usize * self.stride + x as usize * 4;
        &mut self.bytes[start..start + width * 4]
    }

    /// Copies `src_rect` of `src` to `at` inside `self`, clipped to both buffers and `clip`.
    pub fn copy_from(&mut self, at: (i32, i32), src: &Pixels<'_>, src_rect: Rect, clip: Rect) {
        let Some(dst_clip) = self.bounds().intersect(&clip) else { return };
        let Some(((x, y), src_rect)) = clip_copy(&src.bounds(), &src_rect, &dst_clip, at) else {
            return;
        };
        let width = src_rect.width() as usize;
        for row in 0..src_rect.height() {
            let src_row = src.row(src_rect.y1 + row, src_rect.x1, width);
            let dst_row = self.row_mut(y + row, x, width);
            dst_row.copy_from_slice(src_row);
        }
    }

    /// Zeroes `rect` inside `self`, clipped to `self`'s bounds.
    pub fn clear(&mut self, rect: Rect) {
        let Some(rect) = self.bounds().intersect(&rect) else { return };
        let width = rect.width() as usize;
        for y in rect.y1..rect.y2 {
            self.row_mut(y, rect.x1, width).fill(0);
        }
    }
}

/// Clips a copy of `src_rect` of a source with `src_bounds` to position `at` in a destination
/// with `dst_bounds`. Returns the destination position and source rect that remain.
pub(crate) fn clip_copy(
    src_bounds: &Rect,
    src_rect: &Rect,
    dst_bounds: &Rect,
    at: (i32, i32),
) -> Option<((i32, i32), Rect)> {
    let (dx, dy) = (at.0 - src_rect.x1, at.1 - src_rect.y1);
    let dst = src_rect.intersect(src_bounds)?.translate(dx, dy).intersect(dst_bounds)?;
    Some(((dst.x1, dst.y1), dst.translate(-dx, -dy)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn bytes(pixels: &[u32]) -> Vec<u8> {
        pixels.iter().flat_map(|p| p.to_ne_bytes()).collect()
    }

    #[test]
    fn new_image_is_transparent_black() {
        let image = Image::new(3, 2, PixelFormat::ARGB);
        assert_eq!((image.width(), image.height(), image.bounds()), (3, 2, Rect::new(0, 0, 3, 2)));
        assert_eq!(image.pixel(2, 1), Some(0));
        assert_eq!(image.pixel(3, 0), None);
        assert_eq!(image.pixel(0, 2), None);
    }

    #[test]
    fn empty_images_are_harmless() {
        let mut image = Image::new(0, 3, PixelFormat::ARGB);
        assert_eq!(image.pixel(0, 0), None);
        let src = Pixels::new(&[0; 4], 1, 1, 4).unwrap();
        image.load((0, 0), &src, Rect::new(0, 0, 1, 1));
        assert_eq!(image.row(2), Some(&[][..]));
        assert_eq!(image.row(3), None);
    }

    #[test]
    fn xrgb_pixels_read_opaque() {
        let mut image = Image::new(1, 1, PixelFormat::XRGB);
        image.load(
            (0, 0),
            &Pixels::new(&bytes(&[0x0012_3456]), 1, 1, 4).unwrap(),
            Rect::new(0, 0, 1, 1),
        );
        assert_eq!(image.pixel(0, 0), Some(0xff12_3456));
        assert_eq!(image.format(), PixelFormat::XRGB);
    }

    #[test]
    fn clear_restores_black_only_inside_clipped_damage() {
        let mut image = Image::new(3, 2, PixelFormat::XRGB);
        image.pixels.fill(7);
        image.clear(Rect::new(1, -1, 3, 2));
        assert_eq!(image.pixels, [7, 0, 0, 7, 7, 7]);
        assert_eq!(image.pixel(1, 0), Some(0xff00_0000));
    }

    #[test]
    fn span_checks_layout() {
        assert_eq!(span(2, 3, 12), Some(2 * 12 + 8));
        assert_eq!(span(2, 0, 0), Some(0));
        assert_eq!(span(2, 2, 7), None, "rows would overlap");
        assert_eq!(span(usize::MAX, 1, usize::MAX), None);
        assert!(Pixels::new(&[0; 31], 2, 3, 12).is_none());
        assert!(Pixels::new(&[0; 32], 2, 3, 12).is_some());
    }

    #[test]
    fn load_copies_a_strided_unaligned_block() {
        // 3×2 source pixels with 2 bytes of row padding, starting at an odd address.
        let mut src = Vec::from([0xee]);
        for row in [[1u32, 2, 3], [4, 5, 6]] {
            src.extend(bytes(&row));
            src.extend([0xaa, 0xbb]);
        }
        let src = Pixels::new(&src[1..], 3, 2, 14).unwrap();
        let mut image = Image::new(4, 3, PixelFormat::ARGB_PREMULTIPLIED);
        image.load((2, 1), &src, Rect::new(1, 0, 2, 2));
        assert_eq!(image.pixels, [0, 0, 0, 0, 0, 0, 2, 3, 0, 0, 5, 6]);
    }

    #[test]
    fn load_clips_to_both_sides() {
        let src = bytes(&[1, 2, 3, 4]);
        let src = Pixels::new(&src, 2, 2, 8).unwrap();
        let mut image = Image::new(2, 2, PixelFormat::ARGB);
        image.load((-1, 1), &src, Rect::new(0, 0, 5, 5));
        assert_eq!(image.pixels, [0, 0, 2, 0]);
        image.load((0, 0), &src, Rect::new(-1, -1, 2, 2));
        assert_eq!(image.pixels, [0, 0, 2, 1]);
    }

    #[test]
    fn store_writes_a_block_with_stride() {
        let mut image = Image::new(3, 2, PixelFormat::XRGB);
        image.pixels.copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        let mut out = [0u8; 2 * 16];
        let mut dst = PixelsMut::new(&mut out, 4, 2, 16).unwrap();
        image.store(Rect::new(1, 0, 5, 5), &mut dst, (3, 0));
        let words: Vec<u32> =
            out.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c)).collect();
        assert_eq!(words, [0, 0, 0, 2, 0, 0, 0, 5]);
    }

    #[test]
    fn clip_copy_maps_both_ways() {
        let bounds = Rect::new(0, 0, 10, 10);
        let clipped = clip_copy(&bounds, &Rect::new(-2, 3, 5, 5), &bounds, (6, 0));
        assert_eq!(clipped, Some(((8, 0), Rect::new(0, 3, 2, 5))), "both sides clipped");
        assert_eq!(clip_copy(&bounds, &Rect::new(0, 0, 5, 5), &bounds, (10, 0)), None);
    }

    #[test]
    fn pixels_mut_copy_from_clips_and_clear_zeroes_only_requested_rect() {
        let src_bytes = bytes(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let src = Pixels::new(&src_bytes, 4, 2, 16).unwrap();
        // 6×3 destination with 4 bytes of row padding per row.
        let mut out = [0xaa_u8; 3 * 28];
        let mut dst = PixelsMut::new(&mut out, 6, 3, 28).unwrap();
        // Clip restricts writes to columns 2..4, rows 1..3; placement starts at (0, 1) so
        // columns 0..2 of src are clipped away and columns 2..4 land at dst x = 2..4.
        let clip = Rect::new(2, 1, 2, 2);
        dst.copy_from((0, 1), &src, Rect::new(0, 0, 4, 2), clip);

        let pixel = |buf: &[u8], x: usize, y: usize| {
            let off = y * 28 + x * 4;
            u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap())
        };
        assert_eq!(pixel(&out, 1, 1), 0xaaaa_aaaa, "left of clip untouched");
        assert_eq!(pixel(&out, 2, 1), 3);
        assert_eq!(pixel(&out, 3, 1), 4);
        assert_eq!(pixel(&out, 4, 1), 0xaaaa_aaaa, "right of clip untouched");
        assert_eq!(pixel(&out, 2, 2), 7);
        assert_eq!(pixel(&out, 3, 2), 8);

        let mut dst = PixelsMut::new(&mut out, 6, 3, 28).unwrap();
        dst.clear(Rect::new(2, 1, 2, 1));
        assert_eq!(pixel(&out, 2, 1), 0);
        assert_eq!(pixel(&out, 3, 1), 0);
        assert_eq!(pixel(&out, 2, 2), 7, "unmodified row preserved");
        assert_eq!(pixel(&out, 1, 1), 0xaaaa_aaaa);
    }
}
