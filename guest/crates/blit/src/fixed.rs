//! 24.8 fixed-point values (`wl_fixed_t`, value × 256) and the roundings to whole pixels that
//! the original plugin's `draw_view` applies to view geometry (ABI doc §3.3).

/// A 24.8 fixed-point number.
pub type Fixed = i32;

/// Converts whole pixels to fixed point.
pub const fn from_int(v: i32) -> Fixed {
    v * 256
}

/// Rounds toward zero (C integer division).
pub const fn trunc(v: Fixed) -> i32 {
    v / 256
}

/// Rounds toward negative infinity.
pub const fn floor(v: Fixed) -> i32 {
    v >> 8
}

/// Rounds toward positive infinity.
pub const fn ceil(v: Fixed) -> i32 {
    ((v as i64 + 255) >> 8) as i32
}

/// Rounds to the nearest integer, halves up.
pub const fn round(v: Fixed) -> i32 {
    ((v as i64 + 128) >> 8) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reference: the roundings as the original plugin computes them (ABI doc §3.3), step by step.
    fn viv_floor(v: i32) -> i32 {
        let v = if v < 1 { v - 0xff } else { v };
        (if v < 0 { v + 0xff } else { v }) >> 8
    }

    fn viv_ceil(v: i32) -> i32 {
        let v = if v > 0 { v + 0xff } else { v };
        (if v < 0 { v + 0xff } else { v }) >> 8
    }

    fn viv_round(v: i32) -> i32 {
        let v = if v < 1 { v - 0x7f } else { v + 0x80 };
        (if v < 0 { v + 0xff } else { v }) >> 8
    }

    fn viv_trunc(v: i32) -> i32 {
        (if v < 0 { v + 0xff } else { v }) >> 8
    }

    #[test]
    fn matches_the_original_plugin() {
        for v in -2048..=2048 {
            assert_eq!(floor(v), viv_floor(v), "floor({v})");
            assert_eq!(ceil(v), viv_ceil(v), "ceil({v})");
            assert_eq!(round(v), viv_round(v), "round({v})");
            assert_eq!(trunc(v), viv_trunc(v), "trunc({v})");
        }
    }

    #[test]
    fn examples() {
        assert_eq!(from_int(-3), -768);
        let (one_and_a_half, minus_half) = (from_int(1) + 128, -128);
        assert_eq!((trunc(one_and_a_half), floor(one_and_a_half)), (1, 1));
        assert_eq!((ceil(one_and_a_half), round(one_and_a_half)), (2, 2));
        assert_eq!((trunc(minus_half), floor(minus_half)), (0, -1));
        assert_eq!((ceil(minus_half), round(minus_half)), (0, 0));
        assert_eq!((ceil(i32::MAX), round(i32::MAX)), (1 << 23, 1 << 23));
    }
}
