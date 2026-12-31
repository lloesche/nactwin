//! Compositing one image onto another.

use crate::image::clip_copy;
use crate::{Image, PixelFormat, Rect};

/// How source pixels are combined with destination pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Replace the destination. XRGB sources are written opaque (alpha 0xff).
    Copy,
    /// Porter-Duff "over" on premultiplied colors with a global alpha:
    /// `dst = S + dst × (1 − Sa)` (blend factors ONE / INV_SRC_ALPHA). The source pixel is
    /// premultiplied first if its format is straight alpha, then scaled by `alpha / 255`; an
    /// XRGB source counts as alpha 255.
    Over { alpha: u8 },
}

impl Op {
    /// The operation the original plugin's blitter performs for `set_src(buffer, alpha)`
    /// (ABI doc §2.3): a negative alpha means "copy"; so does 255 for a source without alpha
    /// channel, where blending would change nothing.
    pub fn for_source(format: PixelFormat, alpha: i32) -> Op {
        if alpha < 0 || (alpha >= 255 && !format.has_alpha) {
            Op::Copy
        } else {
            Op::Over { alpha: alpha.min(255) as u8 }
        }
    }

    /// Combines one source pixel in `format` with one destination pixel.
    fn apply(self, format: PixelFormat, dst: u32, src: u32) -> u32 {
        match self {
            Op::Copy if format.has_alpha => src,
            Op::Copy => src | 0xff00_0000,
            Op::Over { alpha } => {
                let alpha = u32::from(alpha);
                let src_alpha = if format.has_alpha { src >> 24 } else { 255 };
                let premultiply = format.has_alpha && !format.premultiplied;
                let color = |shift: u32| {
                    let c = (src >> shift) & 0xff;
                    mul(if premultiply { mul(c, src_alpha) } else { c }, alpha)
                };
                let a = mul(src_alpha, alpha);
                let over = |s: u32, shift: u32| (s + mul((dst >> shift) & 0xff, 255 - a)).min(255);
                over(a, 24) << 24
                    | over(color(16), 16) << 16
                    | over(color(8), 8) << 8
                    | over(color(0), 0)
            }
        }
    }
}

/// `a × b / 255`, rounded to nearest, for `a, b` in `0..=255`.
fn mul(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

/// Composites `src_rect` of `src` onto `dst` at `(x, y)`, clipped to both images.
pub fn blit(dst: &mut Image, (x, y): (i32, i32), src: &Image, src_rect: Rect, op: Op) {
    let Some(((x, y), src_rect)) = clip_copy(&src.bounds(), &src_rect, &dst.bounds(), (x, y))
    else {
        return;
    };
    let (format, width) = (src.format(), src_rect.width() as usize);
    for row in 0..src_rect.height() {
        let src_row = src.row((src_rect.y1 + row) as usize).expect("clipped");
        let src_row = &src_row[src_rect.x1 as usize..][..width];
        let dst_row = dst.row_mut((y + row) as usize).expect("clipped");
        let dst_row = &mut dst_row[x as usize..][..width];
        match op {
            Op::Copy if format.has_alpha => dst_row.copy_from_slice(src_row),
            Op::Over { alpha: 255 } if format.has_alpha && format.premultiplied => {
                for (d, &s) in dst_row.iter_mut().zip(src_row) {
                    // Premultiplied a == 0 with non-zero RGB is additive; skip only all-zero.
                    if s == 0 {
                        continue;
                    }
                    *d = if s >= 0xff00_0000 { s } else { op.apply(format, *d, s) };
                }
            }
            Op::Over { alpha: 255 } if format.has_alpha => {
                for (d, &s) in dst_row.iter_mut().zip(src_row) {
                    if s < 0x0100_0000 {
                        continue;
                    }
                    *d = if s >= 0xff00_0000 { s } else { op.apply(format, *d, s) };
                }
            }
            _ => {
                for (d, &s) in dst_row.iter_mut().zip(src_row) {
                    *d = op.apply(format, *d, s);
                }
            }
        }
    }
}

/// Scales `src_rect` of `src` to `dst_rect` of `dst` and composites the part inside `clip`.
///
/// Sampling is nearest-neighbour at pixel centres; samples outside `src` are clamped to its
/// edge.
pub fn stretch_blit(
    dst: &mut Image,
    clip: Rect,
    dst_rect: Rect,
    src: &Image,
    src_rect: Rect,
    op: Op,
) {
    if src_rect.is_empty() || src.bounds().is_empty() {
        return;
    }
    let Some(area) = clip.intersect(&dst_rect).and_then(|r| r.intersect(&dst.bounds())) else {
        return;
    };
    // A 1:1 blit (same size, in-bounds source) is identical to `blit`:
    // `(2 * (d - d0) + 1) * len / (2 * len) == d - d0` for every `d >= d0`.
    if dst_rect.width() == src_rect.width()
        && dst_rect.height() == src_rect.height()
        && src.bounds().contains(&src_rect)
    {
        let src_area = Rect::new(
            src_rect.x1 + (area.x1 - dst_rect.x1),
            src_rect.y1 + (area.y1 - dst_rect.y1),
            area.width(),
            area.height(),
        );
        blit(dst, (area.x1, area.y1), src, src_area, op);
        return;
    }
    stretch_blit_scaled(dst, area, dst_rect, src, src_rect, op);
}

/// Nearest-neighbour scaling of `src_rect` to `dst_rect`, composited inside `area`.
fn stretch_blit_scaled(
    dst: &mut Image,
    area: Rect,
    dst_rect: Rect,
    src: &Image,
    src_rect: Rect,
    op: Op,
) {
    // Maps a destination coordinate to the nearest source coordinate along one axis.
    let sample = |d: i32, d0: i32, dlen: i32, s0: i32, slen: i32, max: usize| {
        let offset = (2 * i64::from(d - d0) + 1) * i64::from(slen) / (2 * i64::from(dlen));
        (i64::from(s0) + offset).clamp(0, max as i64 - 1) as usize
    };
    let format = src.format();
    for y in area.y1..area.y2 {
        let sy =
            sample(y, dst_rect.y1, dst_rect.height(), src_rect.y1, src_rect.height(), src.height());
        let src_row = src.row(sy).expect("clamped");
        let dst_row = dst.row_mut(y as usize).expect("clipped");
        for x in area.x1..area.x2 {
            let sx = sample(
                x,
                dst_rect.x1,
                dst_rect.width(),
                src_rect.x1,
                src_rect.width(),
                src.width(),
            );
            let d = &mut dst_row[x as usize];
            *d = op.apply(format, *d, src_row[sx]);
        }
    }
}

/// Fills `rect` of `dst` with copies of `src` repeated in both directions, aligned so that a
/// copy's top-left corner lies at `origin` (which may be outside `dst`).
pub fn tile(dst: &mut Image, rect: Rect, src: &Image, origin: (i32, i32)) {
    let Some(area) = rect.intersect(&dst.bounds()) else {
        return;
    };
    if src.bounds().is_empty() {
        return;
    }
    let (width, height, format) = (src.width() as i64, src.height() as i64, src.format());
    for y in area.y1..area.y2 {
        let sy = (i64::from(y) - i64::from(origin.1)).rem_euclid(height) as usize;
        let src_row = src.row(sy).expect("wrapped");
        let dst_row = dst.row_mut(y as usize).expect("clipped");
        for x in area.x1..area.x2 {
            let sx = (i64::from(x) - i64::from(origin.0)).rem_euclid(width) as usize;
            dst_row[x as usize] = Op::Copy.apply(format, 0, src_row[sx]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Pixels;
    use std::vec::Vec;

    const XRGB: PixelFormat = PixelFormat::XRGB;
    const ARGB: PixelFormat = PixelFormat::ARGB;
    const PREMUL: PixelFormat = PixelFormat::ARGB_PREMULTIPLIED;

    fn image(width: usize, height: usize, format: PixelFormat, pixels: &[u32]) -> Image {
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_ne_bytes()).collect();
        let mut image = Image::new(width, height, format);
        image.load((0, 0), &Pixels::new(&bytes, width, height, width * 4).unwrap(), image.bounds());
        image
    }

    fn pixels(image: &Image) -> Vec<u32> {
        (0..image.height())
            .flat_map(|y| (0..image.width()).map(move |x| (x, y)))
            .map(|(x, y)| image.pixel(x, y).unwrap())
            .collect()
    }

    /// Blends one source pixel onto one destination pixel the way `set_src(alpha)` would.
    fn blend(format: PixelFormat, alpha: i32, dst: u32, src: u32) -> u32 {
        Op::for_source(format, alpha).apply(format, dst, src)
    }

    #[test]
    fn mul_rounds_to_nearest() {
        for a in 0..=255 {
            for b in 0..=255 {
                let exact = f64::from(a * b) / 255.0;
                assert!((f64::from(mul(a, b)) - exact).abs() <= 0.5, "{a}*{b}");
            }
        }
        assert_eq!((mul(255, 255), mul(255, 0), mul(128, 255)), (255, 0, 128));
    }

    // ABI doc §2.3, row 1: a negative alpha is a plain copy, whatever the format.
    #[test]
    fn negative_alpha_copies() {
        for format in [XRGB, ARGB, PREMUL] {
            assert_eq!(Op::for_source(format, -1), Op::Copy);
        }
        assert_eq!(blend(ARGB, -1, 0xffff_ffff, 0x4010_2030), 0x4010_2030);
        assert_eq!(blend(PREMUL, -1, 0xffff_ffff, 0x0000_0000), 0x0000_0000);
        assert_eq!(blend(XRGB, -1, 0x1234_5678, 0x0010_2030), 0xff10_2030, "XRGB lands opaque");
    }

    // Row 2: alpha 255 without an alpha channel is a plain copy.
    #[test]
    fn opaque_xrgb_copies() {
        assert_eq!(Op::for_source(XRGB, 255), Op::Copy);
        assert_eq!(blend(XRGB, 255, 0xff00_00ff, 0x7f10_2030), 0xff10_2030);
    }

    // Row 3 with A and P: dst = S + dst·(1 − Sa).
    #[test]
    fn premultiplied_source_blends_over() {
        assert_eq!(Op::for_source(PREMUL, 255), Op::Over { alpha: 255 });
        // Half-transparent premultiplied red over opaque blue.
        assert_eq!(blend(PREMUL, 255, 0xff00_00ff, 0x8080_0000), 0xff80_007f);
        // Fully opaque and fully transparent sources.
        assert_eq!(blend(PREMUL, 255, 0xff12_3456, 0xff65_4321), 0xff65_4321);
        assert_eq!(blend(PREMUL, 255, 0xff12_3456, 0x0000_0000), 0xff12_3456);
    }

    // Row 3, not P: the source is premultiplied first.
    #[test]
    fn straight_source_is_premultiplied_first() {
        // Straight half-transparent white over black: 0xff × 128/255 = 128.
        assert_eq!(blend(ARGB, 255, 0xff00_0000, 0x80ff_ffff), 0xff80_8080);
        // Same pixel already premultiplied gives the same result.
        assert_eq!(blend(PREMUL, 255, 0xff00_0000, 0x8080_8080), 0xff80_8080);
    }

    // Row 3, A with alpha < 255: global alpha scales pixel alpha (Sa = Apix·alpha/255) and color.
    #[test]
    fn global_alpha_scales_pixel_alpha() {
        assert_eq!(Op::for_source(PREMUL, 128), Op::Over { alpha: 128 });
        // Opaque white at global alpha 128 over black: S = 128, Sa = 128.
        assert_eq!(blend(PREMUL, 128, 0xff00_0000, 0xffff_ffff), 0xff80_8080);
        // Half-transparent white (premultiplied 0x80) at alpha 128 over white:
        // Sa = 128·128/255 = 64, S = 64, dst·(1 − Sa) = 255·191/255 = 191 → 255.
        assert_eq!(blend(PREMUL, 128, 0xffff_ffff, 0x8080_8080), 0xffff_ffff);
        // ... and over black: 64.
        assert_eq!(blend(PREMUL, 128, 0xff00_0000, 0x8080_8080), 0xff40_4040);
    }

    // Row 3, not A: global alpha replaces pixel alpha (Sa = alpha/255).
    #[test]
    fn global_alpha_replaces_missing_pixel_alpha() {
        assert_eq!(Op::for_source(XRGB, 64), Op::Over { alpha: 64 });
        // The X byte (0x00 here) is ignored: white at alpha 64 over black → 64.
        assert_eq!(blend(XRGB, 64, 0xff00_0000, 0x00ff_ffff), 0xff40_4040);
        // Black at alpha 64 over white: 0 + 255·191/255 = 191.
        assert_eq!(blend(XRGB, 64, 0xffff_ffff, 0x0000_0000), 0xffbf_bfbf);
    }

    #[test]
    fn zero_alpha_changes_nothing() {
        for format in [XRGB, ARGB, PREMUL] {
            assert_eq!(blend(format, 0, 0xff12_3456, 0xffff_ffff), 0xff12_3456);
        }
    }

    #[test]
    fn invalid_premultiplied_colors_saturate() {
        assert_eq!(blend(PREMUL, 255, 0xffff_ffff, 0x10ff_ffff), 0xffff_ffff);
    }

    #[test]
    fn blit_clips_and_applies_op() {
        let mut dst = image(3, 2, XRGB, &[0; 6]);
        let src = image(2, 2, XRGB, &[1, 2, 3, 4]);
        blit(&mut dst, (2, -1), &src, src.bounds(), Op::Copy);
        assert_eq!(
            pixels(&dst),
            [0xff00_0000, 0xff00_0000, 0xff00_0003, 0xff00_0000, 0xff00_0000, 0xff00_0000]
        );

        let mut dst = image(2, 1, XRGB, &[0x0000_0000, 0x00ff_ffff]);
        let src = image(2, 1, PREMUL, &[0x8080_8080, 0x8000_0000]);
        blit(&mut dst, (0, 0), &src, src.bounds(), Op::for_source(PREMUL, 255));
        assert_eq!(pixels(&dst), [0xff80_8080, 0xff7f_7f7f]);
    }

    #[test]
    fn blit_copies_a_sub_rect() {
        let mut dst = image(2, 2, ARGB, &[0; 4]);
        let src = image(3, 3, ARGB, &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
        blit(&mut dst, (0, 0), &src, Rect::new(1, 1, 2, 2), Op::Copy);
        assert_eq!(pixels(&dst), [5, 6, 8, 9]);
    }

    /// Scales `src_rect` of `src` onto the whole of `dst`.
    fn stretch_onto(dst: &mut Image, src: &Image, src_rect: Rect, op: Op) {
        let all = dst.bounds();
        stretch_blit(dst, all, all, src, src_rect, op);
    }

    #[test]
    fn stretch_doubles_and_halves() {
        let src = image(2, 2, ARGB, &[1, 2, 3, 4]);
        let mut big = image(4, 4, ARGB, &[0; 16]);
        stretch_onto(&mut big, &src, src.bounds(), Op::Copy);
        assert_eq!(pixels(&big), [1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4]);

        let mut small = image(1, 1, ARGB, &[0]);
        stretch_onto(&mut small, &big, Rect::new(2, 0, 2, 2), Op::Copy);
        assert_eq!(pixels(&small), [2]);
    }

    #[test]
    fn stretch_writes_only_the_clip() {
        let src = image(1, 1, ARGB, &[7]);
        let mut dst = image(3, 3, ARGB, &[0; 9]);
        let clip = Rect::new(1, 1, 5, 5);
        stretch_blit(&mut dst, clip, Rect::new(-3, -3, 6, 6), &src, src.bounds(), Op::Copy);
        assert_eq!(pixels(&dst), [0, 0, 0, 0, 7, 7, 0, 7, 7]);
    }

    #[test]
    fn stretch_clamps_samples_and_ignores_empty_rects() {
        let src = image(2, 1, ARGB, &[1, 2]);
        let mut dst = image(4, 1, ARGB, &[0; 4]);
        stretch_onto(&mut dst, &src, Rect::new(1, 0, 4, 1), Op::Copy);
        assert_eq!(pixels(&dst), [2, 2, 2, 2]);
        stretch_blit(
            &mut dst,
            Rect::new(0, 0, 4, 1),
            Rect::new(0, 0, 0, 1),
            &src,
            src.bounds(),
            Op::Copy,
        );
        stretch_onto(&mut dst, &src, Rect::new(0, 0, 0, 1), Op::Copy);
        assert_eq!(pixels(&dst), [2, 2, 2, 2]);
    }

    #[test]
    fn stretch_blends() {
        let src = image(1, 1, XRGB, &[0x00ff_ffff]);
        let mut dst = image(2, 1, XRGB, &[0, 0]);
        stretch_onto(&mut dst, &src, src.bounds(), Op::for_source(XRGB, 64));
        assert_eq!(pixels(&dst), [0xff40_4040, 0xff40_4040]);
    }

    #[test]
    fn tile_repeats_from_an_origin() {
        let src = image(2, 2, ARGB, &[1, 2, 3, 4]);
        let mut dst = image(5, 3, ARGB, &[0; 15]);
        tile(&mut dst, Rect::new(0, 0, 4, 3), &src, (-1, 1));
        assert_eq!(pixels(&dst), [4, 3, 4, 3, 0, 2, 1, 2, 1, 0, 4, 3, 4, 3, 0]);
    }

    #[test]
    fn tile_writes_xrgb_opaque() {
        let src = image(1, 1, XRGB, &[0x0012_3456]);
        let mut dst = image(2, 1, ARGB, &[0, 0]);
        tile(&mut dst, Rect::new(1, 0, 1, 1), &src, (0, 0));
        assert_eq!(pixels(&dst), [0, 0xff12_3456]);
    }

    #[test]
    fn blit_fast_paths_match_op_apply_for_all_formats_alphas_and_edges() {
        let edge_dsts: [u32; 8] = [
            0x0000_0000,
            0x0012_3456,
            0x01ff_8040,
            0x7f80_4020,
            0x8000_ff7f,
            0xfe01_0203,
            0xff00_0000,
            0xffff_ffff,
        ];
        let edge_colors: [u32; 6] =
            [0x00_0000, 0x01_0101, 0x7f_80ff, 0x80_4020, 0xfe_fdfc, 0xff_ffff];

        // Every format x all 256 pixel alphas x edge colors and edge destinations.
        let mut src_edges = Vec::with_capacity(256 * edge_colors.len());
        let mut dst_edges = Vec::with_capacity(256 * edge_colors.len());
        for a in 0u32..=255 {
            for (i, &rgb) in edge_colors.iter().enumerate() {
                src_edges.push((a << 24) | rgb);
                dst_edges.push(edge_dsts[(a as usize + i + 1) % edge_dsts.len()]);
            }
        }

        // Plus deterministic pseudo-random rows covering arbitrary combinations.
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_u32 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng as u32
        };
        let src_rand: Vec<u32> = (0..512).map(|_| next_u32()).collect();
        let dst_rand: Vec<u32> = (0..512).map(|_| next_u32()).collect();

        let ops: Vec<Op> =
            core::iter::once(Op::Copy).chain((0u8..=255).map(|alpha| Op::Over { alpha })).collect();

        for format in [XRGB, ARGB, PREMUL] {
            let src_img = image(src_edges.len(), 1, format, &src_edges);
            let rand_src_img = image(src_rand.len(), 1, format, &src_rand);

            // Check every op (Copy + all 256 Over alphas) against edge pixels & random rows.
            for &op in &ops {
                let mut dst_img = image(dst_edges.len(), 1, ARGB, &dst_edges);
                blit(&mut dst_img, (0, 0), &src_img, src_img.bounds(), op);
                let got = pixels(&dst_img);
                for (i, (&g, (&d, &s))) in
                    got.iter().zip(dst_edges.iter().zip(&src_edges)).enumerate()
                {
                    let expected = op.apply(format, d, s);
                    assert_eq!(g, expected, "{format:?} {op:?} edge[{i}] d={d:#010x} s={s:#010x}");
                }

                if matches!(op, Op::Copy | Op::Over { alpha: 0 | 1 | 128 | 254 | 255 }) {
                    let mut dst_r = image(dst_rand.len(), 1, ARGB, &dst_rand);
                    blit(&mut dst_r, (0, 0), &rand_src_img, rand_src_img.bounds(), op);
                    let got_r = pixels(&dst_r);
                    for (i, (&g, (&d, &s))) in
                        got_r.iter().zip(dst_rand.iter().zip(&src_rand)).enumerate()
                    {
                        let expected = op.apply(format, d, s);
                        assert_eq!(
                            g, expected,
                            "{format:?} {op:?} rand[{i}] d={d:#010x} s={s:#010x}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn stretch_blit_one_to_one_matches_reference() {
        let mut rng = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng as u32
        };
        let src_px: Vec<u32> = (0..6 * 5)
            .map(|i| match i % 5 {
                0 => 0x0000_0000,
                1 => 0xff00_0000 | (next() & 0x00ff_ffff),
                2 => 0x0012_3456,
                _ => next(),
            })
            .collect();
        let dst_px: Vec<u32> = (0..8 * 7).map(|_| next()).collect();

        let cases = [
            // Full 1:1 with translation (like winston's 800x425 at y=55).
            (Rect::new(0, 0, 8, 7), Rect::new(1, 2, 6, 5), Rect::new(0, 0, 6, 5)),
            // Sub-rect with clip tighter than dst_rect.
            (Rect::new(2, 2, 3, 2), Rect::new(1, 1, 4, 3), Rect::new(1, 1, 4, 3)),
            // Distinct non-zero src_rect, dst_rect, and clip origins simultaneously.
            (Rect::new(3, 2, 3, 2), Rect::new(1, 1, 4, 3), Rect::new(2, 1, 4, 3)),
            // Negative dst_rect origin clipped to dst bounds.
            (Rect::new(0, 0, 8, 7), Rect::new(-2, -1, 6, 5), Rect::new(0, 0, 6, 5)),
            // Single-axis 1:1 (same width, different height) must stay on the scaled path.
            (Rect::new(0, 0, 8, 7), Rect::new(0, 0, 6, 4), Rect::new(0, 0, 6, 5)),
            // Out-of-bounds src_rect: must still clamp like the scaled path, not clip like blit.
            (Rect::new(0, 0, 8, 7), Rect::new(0, 0, 6, 5), Rect::new(-1, 1, 6, 5)),
            (Rect::new(0, 0, 8, 7), Rect::new(0, 0, 6, 5), Rect::new(2, 2, 6, 5)),
        ];
        let ops =
            [Op::Copy, Op::Over { alpha: 0 }, Op::Over { alpha: 128 }, Op::Over { alpha: 255 }];

        for format in [XRGB, ARGB, PREMUL] {
            let src = image(6, 5, format, &src_px);
            for (clip, dst_rect, src_rect) in cases {
                for op in ops {
                    let mut got = image(8, 7, ARGB, &dst_px);
                    let mut exp = image(8, 7, ARGB, &dst_px);
                    stretch_blit(&mut got, clip, dst_rect, &src, src_rect, op);
                    if let Some(area) =
                        clip.intersect(&dst_rect).and_then(|r| r.intersect(&exp.bounds()))
                    {
                        stretch_blit_scaled(&mut exp, area, dst_rect, &src, src_rect, op);
                    }
                    assert_eq!(
                        pixels(&got),
                        pixels(&exp),
                        "{format:?} {op:?} clip={clip:?} dst={dst_rect:?} src={src_rect:?}"
                    );
                }
            }
        }
    }
}
