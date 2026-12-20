//! Pure OKLCH perceptual colour-space conversions with hue-preserving sRGB gamut clipping.

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// Upper bound on OKLCH chroma inside the sRGB gamut (sRGB max is ~0.33 at primary blue).
const MAX_SRGB_CHROMA: f32 = 0.40;
/// Binary-search iterations for sRGB gamut clipping (`0.40 / 2^18 < 2e-6`, well below 8-bit).
const GAMUT_SEARCH_STEPS: usize = 18;
/// Tolerance around `[0, 1]` when testing whether linear sRGB lies inside the gamut.
const GAMUT_EPS: f32 = 1e-5;

/// Converts 8-bit sRGB into OKLab `(L in 0..=1, a, b)`.
fn rgb_to_oklab([r, g, b]: [u8; 3]) -> (f32, f32, f32) {
    let rl = srgb_to_linear(f32::from(r) / 255.0);
    let gl = srgb_to_linear(f32::from(g) / 255.0);
    let bl = srgb_to_linear(f32::from(b) / 255.0);

    let l = (0.412_221_46 * rl + 0.536_332_55 * gl + 0.051_445_995 * bl).cbrt();
    let m = (0.211_903_5 * rl + 0.680_699_5 * gl + 0.107_396_96 * bl).cbrt();
    let s = (0.088_302_46 * rl + 0.281_718_85 * gl + 0.629_978_7 * bl).cbrt();

    let ok_l = 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s;
    let ok_a = 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s;
    let ok_b = 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s;
    (ok_l, ok_a, ok_b)
}

/// Converts 8-bit sRGB into OKLCH `(L in 0..=1, C >= 0, H in 0..360 deg)`.
pub(crate) fn rgb_to_oklch(rgb: [u8; 3]) -> (f32, f32, f32) {
    let (ok_l, ok_a, ok_b) = rgb_to_oklab(rgb);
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
    (-GAMUT_EPS..=1.0 + GAMUT_EPS).contains(&r)
        && (-GAMUT_EPS..=1.0 + GAMUT_EPS).contains(&g)
        && (-GAMUT_EPS..=1.0 + GAMUT_EPS).contains(&b)
}

fn under_srgb_ceiling(ok_l: f32, c: f32, h_deg: f32) -> bool {
    let (r, g, b) = oklch_to_linear_rgb(ok_l, c, h_deg);
    r.max(g).max(b) <= 1.0 + GAMUT_EPS
}

/// Binary-searches the highest sRGB-in-gamut chroma in `0.0..=upper` at `(ok_l, h_deg)`.
fn clamp_srgb_chroma(ok_l: f32, upper: f32, h_deg: f32) -> f32 {
    if ok_l <= 0.0 || ok_l >= 1.0 || upper <= 0.0 {
        return 0.0;
    }
    let (mut lo, mut hi) = (0.0f32, upper);
    for _ in 0..GAMUT_SEARCH_STEPS {
        let mid = 0.5 * (lo + hi);
        let (r, g, b) = oklch_to_linear_rgb(ok_l, mid, h_deg);
        if in_srgb_gamut(r, g, b) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Returns the highest lightness in `lo_l..=hi_l` whose linear RGB channels stay under the upper
/// sRGB ceiling (`<= 1.0`) at chroma `c` and hue `h_deg`.
///
/// Testing only the upper ceiling (rather than full `[0, 1]` containment) keeps the predicate
/// monotonically decreasing with `L`, avoiding false collapses on saturated colours that start
/// below their hue's chroma cusp.
pub(crate) fn cap_lightness_for_chroma(lo_l: f32, hi_l: f32, c: f32, h_deg: f32) -> f32 {
    let hi_l = hi_l.clamp(0.0, 1.0);
    let lo_l = lo_l.clamp(0.0, hi_l);
    let c = c.clamp(0.0, MAX_SRGB_CHROMA);
    if lo_l >= hi_l || under_srgb_ceiling(hi_l, c, h_deg) {
        return hi_l;
    }
    let (mut lo, mut hi) = (lo_l, hi_l);
    for _ in 0..GAMUT_SEARCH_STEPS {
        let mid = 0.5 * (lo + hi);
        if under_srgb_ceiling(mid, c, h_deg) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Converts OKLCH to 8-bit sRGB, gamut-clipping along constant `(L, H)` via binary search on
/// chroma so saturated inputs never twist in hue.
pub(crate) fn oklch_to_rgb(ok_l: f32, c: f32, h_deg: f32) -> [u8; 3] {
    let ok_l = ok_l.clamp(0.0, 1.0);
    let c = c.max(0.0);
    let (mut r, mut g, mut b) = oklch_to_linear_rgb(ok_l, c, h_deg);
    if !in_srgb_gamut(r, g, b) {
        let clamped = clamp_srgb_chroma(ok_l, c.min(MAX_SRGB_CHROMA), h_deg);
        (r, g, b) = oklch_to_linear_rgb(ok_l, clamped, h_deg);
    }
    [
        (linear_to_srgb(r) * 255.0).round() as u8,
        (linear_to_srgb(g) * 255.0).round() as u8,
        (linear_to_srgb(b) * 255.0).round() as u8,
    ]
}

/// Euclidean perceptual distance (`ΔE`) between two sRGB colours in OKLab.
#[cfg(test)]
pub(crate) fn oklab_delta_e(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (l1, a1, b1) = rgb_to_oklab(a);
    let (l2, a2, b2) = rgb_to_oklab(b);
    ((l1 - l2).powi(2) + (a1 - a2).powi(2) + (b1 - b2).powi(2)).sqrt()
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
            assert!(oklab_delta_e(rgb, back) < 0.005);
        }
    }

    #[test]
    fn cap_lightness_for_chroma_is_exact_including_on_rising_flank_colours() {
        // Rising-flank saturated cyan-blue and amber sit below their hue's chroma cusp; capping
        // against the upper sRGB ceiling must find the true ceiling near ~0.76 instead of
        // collapsing back to `la`.
        for (name, rgb, expected_min_l) in [
            ("saturated-cyan", [0, 136, 187], 0.74),
            ("saturated-amber", [187, 102, 0], 0.74),
            ("sky-cyan", [0, 153, 204], 0.74),
        ] {
            let (la, ca, ha) = rgb_to_oklch(rgb);
            let capped = cap_lightness_for_chroma(la, 0.80, ca * 1.18, ha);
            assert!(
                capped >= expected_min_l,
                "{name}: collapsed to L={capped:.3} (la={la:.3}, expected >= {expected_min_l})"
            );
            assert!(under_srgb_ceiling(capped, ca * 1.18, ha));
            if capped < 0.80 {
                assert!(!under_srgb_ceiling((capped + 0.002).min(1.0), ca * 1.18, ha));
            }
        }
        // Vivid crimson caps cleanly near its ~0.65 sRGB ceiling rather than washing out at 0.80.
        let (la, ca, ha) = rgb_to_oklch([190, 10, 30]);
        let capped = cap_lightness_for_chroma(la, 0.80, ca * 1.18, ha);
        assert!(capped > 0.60 && capped < 0.70, "crimson cap out of range: {capped:.3}");
        assert!(under_srgb_ceiling(capped, ca * 1.18, ha));
        assert!(!under_srgb_ceiling(capped + 0.002, ca * 1.18, ha));
    }
}
