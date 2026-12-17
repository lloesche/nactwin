//! Pixels read back from OpenGL, turned into Wayland's memory layout.

/// Turns an RGBA image as `glReadPixels(GL_RGBA, GL_UNSIGNED_BYTE)` returns it (rows bottom to
/// top, bytes R, G, B, A, rows packed) into `wl_shm`'s ARGB8888 (rows top to bottom, native
/// little-endian `0xAARRGGBB`, i.e. bytes B, G, R, A), in place.
///
/// # Panics
/// If `pixels` is shorter than `width × height × 4` bytes.
pub fn gl_rgba_to_argb(pixels: &mut [u8], width: usize, height: usize) {
    let stride = width * 4;
    let pixels = &mut pixels[..stride * height];
    let (mut top, mut bottom) = (0, height);
    while top + 1 < bottom {
        bottom -= 1;
        let (upper, lower) = pixels.split_at_mut(bottom * stride);
        let upper = &mut upper[top * stride..][..stride];
        let lower = &mut lower[..stride];
        upper.swap_with_slice(lower);
        swap_red_blue(upper);
        swap_red_blue(lower);
        top += 1;
    }
    if top < bottom {
        swap_red_blue(&mut pixels[top * stride..][..stride]);
    }
}

fn swap_red_blue(row: &mut [u8]) {
    for pixel in row.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    /// A `width × height` GL image whose pixel (x, y), counted from the bottom row, is
    /// R = x, G = y, B = 100 + x, A = 200.
    fn gl_image(width: usize, height: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for y in 0..height {
            for x in 0..width {
                bytes.extend([x as u8, y as u8, 100 + x as u8, 200]);
            }
        }
        bytes
    }

    fn argb(bytes: &[u8], width: usize, x: usize, y: usize) -> u32 {
        let at = (y * width + x) * 4;
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn flips_rows_and_reorders_channels() {
        for (width, height) in [(3, 4), (2, 5), (1, 1), (4, 0)] {
            let mut bytes = gl_image(width, height);
            gl_rgba_to_argb(&mut bytes, width, height);
            for y in 0..height {
                for x in 0..width {
                    let gl_row = (height - 1 - y) as u32;
                    let want = 200 << 24 | (x as u32) << 16 | gl_row << 8 | (100 + x as u32);
                    assert_eq!(argb(&bytes, width, x, y), want, "{width}×{height} at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn leaves_bytes_past_the_image_alone() {
        let mut bytes = gl_image(2, 2);
        bytes.extend([9, 9]);
        gl_rgba_to_argb(&mut bytes, 2, 2);
        assert_eq!(&bytes[16..], [9, 9]);
    }
}
