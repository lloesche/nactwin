//! Decoded display screenshot returned by [`crate::TestUnit::wait_for_picture`].

use std::io::Cursor;

/// Maximum pixels accepted when decoding a display screenshot (guards against corrupt headers).
const MAX_PICTURE_PIXELS: u64 = 2_000_000;
/// Maximum bytes the PNG decoder may allocate for metadata and frame buffers (8 MiB).
const MAX_DECODER_BYTES: usize = 8 * 1024 * 1024;

/// A captured display frame with both its raw PNG bytes and decoded RGBA8 pixels.
///
/// Equality compares dimensions and decoded RGBA8 pixel content (ignoring PNG framing/compression
/// differences).
#[derive(Clone, Debug)]
pub struct Picture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    png: Vec<u8>,
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.rgba == other.rgba
    }
}

impl Eq for Picture {}

impl Picture {
    /// Decodes a PNG screenshot into RGBA8 pixels while retaining the original PNG bytes.
    pub fn from_png(png: Vec<u8>) -> Result<Self, String> {
        let limits = png::Limits { bytes: MAX_DECODER_BYTES };
        let mut decoder = png::Decoder::new_with_limits(Cursor::new(&png), limits);
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        decoder.set_transformations(
            png::Transformations::EXPAND
                | png::Transformations::STRIP_16
                | png::Transformations::ALPHA,
        );
        let mut reader = decoder.read_info().map_err(|e| format!("PNG header: {e}"))?;
        let info = reader.info();
        let pixel_count = u64::from(info.width) * u64::from(info.height);
        if pixel_count == 0 || pixel_count > MAX_PICTURE_PIXELS {
            return Err(format!("PNG dimensions {}x{} out of bounds", info.width, info.height));
        }

        let buf_len =
            reader.output_buffer_size().ok_or_else(|| "PNG buffer size overflow".to_owned())?;
        let mut raw = vec![0u8; buf_len];
        let out = reader.next_frame(&mut raw).map_err(|e| format!("PNG frame: {e}"))?;
        let used = out.buffer_size();
        let pixels = (out.width as usize) * (out.height as usize);

        let rgba = match out.color_type {
            png::ColorType::Rgba => {
                raw.truncate(used);
                raw
            }
            png::ColorType::GrayscaleAlpha => {
                let mut dst = Vec::with_capacity(pixels * 4);
                for px in raw[..used].as_chunks::<2>().0 {
                    dst.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
                dst
            }
            other => return Err(format!("unexpected PNG colour type {other:?}")),
        };

        if rgba.len() != pixels * 4 {
            return Err(format!("decoded {} bytes, expected {}", rgba.len(), pixels * 4));
        }
        Ok(Self { width: out.width, height: out.height, rgba, png })
    }

    /// Frame width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Frame height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Tightly packed RGBA8 pixels (`width * height * 4` bytes).
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Original encoded PNG bytes (ready to save to disk for inspection).
    pub fn png(&self) -> &[u8] {
        &self.png
    }

    /// Returns the `[r, g, b, a]` pixel at `(x, y)`, or `None` if out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some([self.rgba[idx], self.rgba[idx + 1], self.rgba[idx + 2], self.rgba[idx + 3]])
    }

    /// Returns `true` when every pixel has zero RGB channels (a completely black screen).
    pub fn is_black(&self) -> bool {
        self.rgba.as_chunks::<4>().0.iter().all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, width, height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("header");
            writer.write_image_data(rgba).expect("data");
        }
        out
    }

    #[test]
    fn picture_decodes_checks_black_pixel_and_equality() {
        let black = Picture::from_png(encode_rgba_png(2, 2, &[0, 0, 0, 255].repeat(4))).unwrap();
        assert_eq!((black.width(), black.height()), (2, 2));
        assert!(black.is_black());
        assert_eq!(black.pixel(0, 0), Some([0, 0, 0, 255]));
        assert_eq!(black.pixel(2, 0), None);

        let mut lit_pixels = [0, 0, 0, 255].repeat(4);
        lit_pixels[4..8].copy_from_slice(&[10, 20, 30, 255]);
        let lit = Picture::from_png(encode_rgba_png(2, 2, &lit_pixels)).unwrap();
        assert!(!lit.is_black());
        assert_eq!(lit.pixel(1, 0), Some([10, 20, 30, 255]));
        assert_ne!(black, lit);
        assert_eq!(lit, Picture::from_png(lit.png().to_vec()).unwrap());
    }

    #[test]
    fn picture_rejects_corrupt_png() {
        assert!(Picture::from_png(b"not a png".to_vec()).is_err());
    }
}
