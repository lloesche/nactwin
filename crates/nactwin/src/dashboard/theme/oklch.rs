//! Pure OKLCH perceptual colour-space conversions with hue-preserving sRGB gamut clipping.

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// Converts 8-bit sRGB into OKLCH `(L in 0..=1, C >= 0, H in 0..360 deg)`.
pub(crate) fn rgb_to_oklch([r, g, b]: [u8; 3]) -> (f32, f32, f32) {
    let rl = srgb_to_linear(f32::from(r) / 255.0);
    let gl = srgb_to_linear(f32::from(g) / 255.0);
    let bl = srgb_to_linear(f32::from(b) / 255.0);

    let l = (0.412_221_46 * rl + 0.536_332_55 * gl + 0.051_445_995 * bl).cbrt();
    let m = (0.211_903_5 * rl + 0.680_699_5 * gl + 0.107_396_96 * bl).cbrt();
    let s = (0.088_302_46 * rl + 0.281_718_85 * gl + 0.629_978_7 * bl).cbrt();

    let ok_l = 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s;
    let ok_a = 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s;
    let ok_b = 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s;

    let c = ok_a.hypot(ok_b);
    let h = ok_b.atan2(ok_a).to_degrees().rem_euclid(360.0);
    (ok_l, c, h)
}

fn oklch_to_linear_rgb(ok_l: f32, c: f32, h_deg: f32) -> (f32, f32, f32) {
    let hr = h_deg.to_radians();
    let ok_a = c * hr.cos();
    let ok_b = c * hr.sin();

    let l_ = ok_l + 0.396_337_78 * ok_a + 0.215_803_76 * ok_b;
    let m_ = ok_l - 0.105_561_35 * ok_a - 0.063_854_17 * ok_b;
    let s_ = ok_l - 0.089_484_18 * ok_a - 1.291_485_5 * ok_b;

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    let r = 4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_93 * s;
    let g = -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s;
    let b = -0.004_196_086 * l - 0.703_418_6 * m + 1.707_614_7 * s;
    (r, g, b)
}

fn in_srgb_gamut(r: f32, g: f32, b: f32) -> bool {
    const EPS: f32 = 1e-5;
    (-EPS..=1.0 + EPS).contains(&r)
        && (-EPS..=1.0 + EPS).contains(&g)
        && (-EPS..=1.0 + EPS).contains(&b)
}

/// Converts OKLCH to 8-bit sRGB, gamut-clipping along constant `(L, H)` via binary search on
/// chroma so saturated inputs never twist in hue.
pub(crate) fn oklch_to_rgb(ok_l: f32, c: f32, h_deg: f32) -> [u8; 3] {
    let ok_l = ok_l.clamp(0.0, 1.0);
    let c = c.max(0.0);
    let (mut r, mut g, mut b) = oklch_to_linear_rgb(ok_l, c, h_deg);
    if !in_srgb_gamut(r, g, b) {
        let (mut lo, mut hi) = (0.0f32, c);
        for _ in 0..18 {
            let mid = 0.5 * (lo + hi);
            let (mr, mg, mb) = oklch_to_linear_rgb(ok_l, mid, h_deg);
            if in_srgb_gamut(mr, mg, mb) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (r, g, b) = oklch_to_linear_rgb(ok_l, lo, h_deg);
    }
    [
        (linear_to_srgb(r) * 255.0).round() as u8,
        (linear_to_srgb(g) * 255.0).round() as u8,
        (linear_to_srgb(b) * 255.0).round() as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oklch_round_trips_arbitrary_srgb_colours() {
        for rgb in [
            [0, 0, 0],
            [255, 255, 255],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [128, 40, 200],
            [216, 48, 152],
            [40, 180, 110],
        ] {
            let (l, c, h) = rgb_to_oklch(rgb);
            let back = oklch_to_rgb(l, c, h);
            for ch in 0..3 {
                assert!(
                    (i16::from(rgb[ch]) - i16::from(back[ch])).abs() <= 1,
                    "{rgb:?} -> ({l:.3},{c:.3},{h:.1}) -> {back:?}"
                );
            }
        }
    }
}
