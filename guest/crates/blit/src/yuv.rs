//! YUV video frames turned into RGB.
//!
//! Colours follow ITU-R BT.601 with video ("limited") range, Y in 16–235 and U, V in 16–240,
//! as cameras and video decoders deliver them, in the integer form of the standard's
//! equations (8 fraction bits).

/// The bytes of a packed 4:2:2 image in UYVY order, `width × height` pixels: each two pixels
/// of a row share one U and one V, as bytes U, Y₀, V, Y₁. A row ends with a whole pair (an odd
/// width's last pixel takes one). `None` if that many bytes can't be counted.
pub fn uyvy_len(width: usize, height: usize) -> Option<usize> {
    uyvy_stride(width)?.checked_mul(height)
}

fn uyvy_stride(width: usize) -> Option<usize> {
    width.div_ceil(2).checked_mul(4)
}

/// Turns a UYVY image (see [`uyvy_len`]) into RGBA bytes (R, G, B, A, alpha opaque), rows in
/// the same order and packed: what `glTexImage2D(GL_RGBA, GL_UNSIGNED_BYTE)` takes.
///
/// # Panics
/// If `uyvy` is shorter than [`uyvy_len`] or `rgba` than `width × height × 4` bytes (which
/// sizes too large to count are).
pub fn uyvy_to_rgba(uyvy: &[u8], rgba: &mut [u8], width: usize, height: usize) {
    let too_large = "an image larger than memory";
    let stride = uyvy_stride(width).expect(too_large);
    let row_bytes = width.checked_mul(4).expect(too_large);
    let uyvy = &uyvy[..uyvy_len(width, height).expect(too_large)];
    let rgba = &mut rgba[..row_bytes.checked_mul(height).expect(too_large)];
    if row_bytes == 0 {
        return;
    }
    for (source, target) in uyvy.chunks_exact(stride).zip(rgba.chunks_exact_mut(row_bytes)) {
        let pairs = source.as_chunks::<4>().0;
        for (&[u, y0, v, y1], pixels) in pairs.iter().zip(target.chunks_mut(8)) {
            let chroma = Chroma::new(u, v);
            let (first, second) = pixels.split_at_mut(4);
            first.copy_from_slice(&chroma.rgba(y0));
            if !second.is_empty() {
                second.copy_from_slice(&chroma.rgba(y1));
            }
        }
    }
}

/// The colour two pixels share, as its contributions to R, G and B (scaled by 256).
struct Chroma {
    red: i32,
    green: i32,
    blue: i32,
}

impl Chroma {
    fn new(u: u8, v: u8) -> Self {
        let (u, v) = (i32::from(u) - 128, i32::from(v) - 128);
        Chroma { red: 409 * v, green: -100 * u - 208 * v, blue: 516 * u }
    }

    fn rgba(&self, y: u8) -> [u8; 4] {
        let luma = 298 * (i32::from(y) - 16) + 128;
        let channel = |chroma: i32| ((luma + chroma) >> 8).clamp(0, 255) as u8;
        [channel(self.red), channel(self.green), channel(self.blue), 255]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn convert(uyvy: &[u8], width: usize, height: usize) -> alloc::vec::Vec<u8> {
        let mut rgba = vec![0xEE; width * height * 4];
        uyvy_to_rgba(uyvy, &mut rgba, width, height);
        rgba
    }

    #[test]
    fn video_range_greys_span_black_to_white() {
        assert_eq!(convert(&[128, 16, 128, 235], 2, 1), [0, 0, 0, 255, 255, 255, 255, 255]);
        assert_eq!(convert(&[128, 126, 128, 126], 2, 1)[..4], [128, 128, 128, 255]);
    }

    #[test]
    fn primaries_come_out_saturated() {
        // BT.601 video-range red, green and blue.
        assert_eq!(convert(&[90, 81, 240, 81], 2, 1)[..4], [255, 0, 0, 255]);
        assert_eq!(convert(&[54, 145, 34, 145], 2, 1)[..4], [0, 255, 1, 255]);
        assert_eq!(convert(&[240, 41, 110, 41], 2, 1)[..4], [0, 0, 255, 255]);
    }

    #[test]
    fn a_pair_shares_its_chroma_and_rows_stay_in_order() {
        let uyvy = [128, 16, 128, 235, 128, 235, 128, 16];
        let rgba = convert(&uyvy, 2, 2);
        assert_eq!(rgba[..8], [0, 0, 0, 255, 255, 255, 255, 255]);
        assert_eq!(rgba[8..], [255, 255, 255, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn an_odd_width_ends_rows_with_a_whole_pair() {
        assert_eq!(uyvy_len(3, 2), Some(16));
        assert_eq!(uyvy_len(usize::MAX, 2), None);
        let uyvy = [128, 16, 128, 16, 128, 235, 128, 99, 128, 235, 128, 235, 128, 16, 128, 99];
        let rgba = convert(&uyvy, 3, 2);
        assert_eq!(rgba.len(), 24);
        assert_eq!(rgba[8..12], [255, 255, 255, 255]);
        assert_eq!(rgba[20..24], [0, 0, 0, 255]);
    }

    #[test]
    fn leaves_bytes_past_the_image_alone() {
        let mut rgba = vec![9; 12];
        uyvy_to_rgba(&[128, 16, 128, 16], &mut rgba, 2, 1);
        assert_eq!(rgba[8..], [9, 9, 9, 9]);
    }
}
