//! Splitting QEMU's combined 1600×480 display dump into the touchscreen (left) and cluster
//! (right) PNGs and measuring whether each screen has painted pixels.

use std::io::Cursor;

use crate::machine::DISPLAY_SIZE;

/// Maximum accepted PNG dimension on either axis, preventing memory exhaustion on malformed input.
const MAX_DIMENSION: u32 = 4096;
/// Maximum decoded framebuffer size in bytes (4096 * 4096 * 4 = 64 MiB).
const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;
/// Minimum percentage (`0.0..=100.0`) of non-black touchscreen pixels required to treat the HMI
/// as rendered rather than dark or showing only an early boot splash / status bar.
///
/// Observed on the emulated unit: the early touchscreen boot splash / status bar lights under ~5%
/// of the 800×480 framebuffer (and the welcome logo alone ~11%), whereas the rendered HMI screens
/// paint over 80%. Requiring 25% rejects both dark screens and boot splashes while leaving wide
/// headroom for dark-themed HMI menus.
pub const MIN_HMI_LIT_PERCENT: f64 = 25.0;

/// Pixel metrics for one 800×480 display output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenMetrics {
    pub width: u32,
    pub height: u32,
    pub non_black_pixels: u64,
    pub total_pixels: u64,
}

impl ScreenMetrics {
    /// Fraction of pixels that are not pure black (`0.0..=100.0`).
    pub fn lit_percent(self) -> f64 {
        if self.total_pixels == 0 {
            0.0
        } else {
            ((self.non_black_pixels as f64 / self.total_pixels as f64) * 100.0).clamp(0.0, 100.0)
        }
    }

    /// Whether any pixel on the screen is non-black.
    pub fn is_painted(self) -> bool {
        self.non_black_pixels > 0
    }

    /// Whether the touchscreen passes the [`MIN_HMI_LIT_PERCENT`] threshold for a rendered HMI.
    pub fn is_hmi_lit(self) -> bool {
        self.lit_percent() >= MIN_HMI_LIT_PERCENT
    }
}

/// Result of splitting a combined display PNG into left (touchscreen) and right (cluster) halves.
#[derive(Debug, Clone)]
pub struct SplitDisplay {
    pub touchscreen_png: Vec<u8>,
    pub touchscreen: ScreenMetrics,
    pub cluster_png: Option<Vec<u8>>,
    pub cluster: Option<ScreenMetrics>,
}

/// Decoded RGB framebuffer.
struct DecodedRgb {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

/// Decodes a QEMU screendump PNG, splits a side-by-side dual-screen frame (width at least
/// [`DISPLAY_SIZE`]'s width and even) into touchscreen and cluster RGB PNGs, and returns pixel
/// metrics for each output.
///
/// If the frame is narrower than the dual-screen layout (e.g. a fallback framebuffer), the whole
/// frame is returned as the touchscreen output and `cluster_png` is `None`.
pub fn split_display_png(png_bytes: &[u8]) -> Result<SplitDisplay, String> {
    let DecodedRgb { width, height, rgb } = decode_rgb(png_bytes)?;
    if is_dual_screen(width) {
        let half = width / 2;
        let (left_rgb, left_metrics) = crop_rgb(&rgb, width, 0, half, height);
        let (right_rgb, right_metrics) = crop_rgb(&rgb, width, half, half, height);
        let touchscreen_png = encode_rgb_png(&left_rgb, half, height)?;
        let cluster_png = encode_rgb_png(&right_rgb, half, height)?;
        Ok(SplitDisplay {
            touchscreen_png,
            touchscreen: left_metrics,
            cluster_png: Some(cluster_png),
            cluster: Some(right_metrics),
        })
    } else {
        let metrics = measure_region(&rgb, width, 0, width, height);
        let touchscreen_png = encode_rgb_png(&rgb, width, height)?;
        Ok(SplitDisplay { touchscreen_png, touchscreen: metrics, cluster_png: None, cluster: None })
    }
}

/// Decodes a QEMU screendump PNG and measures the touchscreen region without re-encoding any PNG.
pub fn measure_touchscreen_png(png_bytes: &[u8]) -> Result<ScreenMetrics, String> {
    let DecodedRgb { width, height, rgb } = decode_rgb(png_bytes)?;
    let touch_width = if is_dual_screen(width) { width / 2 } else { width };
    Ok(measure_region(&rgb, width, 0, touch_width, height))
}

fn is_dual_screen(width: u32) -> bool {
    width >= DISPLAY_SIZE.0 && width.is_multiple_of(2)
}

fn decode_rgb(png_bytes: &[u8]) -> Result<DecodedRgb, String> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_limits(png::Limits { bytes: MAX_DECODED_BYTES });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|err| format!("decoding PNG header: {err}"))?;
    let info = reader.info();
    if info.width == 0 || info.height == 0 {
        return Err("PNG has zero dimensions".into());
    }
    if info.width > MAX_DIMENSION || info.height > MAX_DIMENSION {
        return Err(format!("PNG dimensions {}x{} exceed limit", info.width, info.height));
    }
    let buf_size =
        reader.output_buffer_size().ok_or_else(|| "PNG buffer size overflow".to_owned())?;
    if buf_size > MAX_DECODED_BYTES {
        return Err(format!("decoded PNG size {buf_size} exceeds limit"));
    }
    let mut raw = vec![0u8; buf_size];
    let frame = reader.next_frame(&mut raw).map_err(|err| format!("decoding PNG pixels: {err}"))?;
    let pixels = &raw[..frame.buffer_size()];
    let rgb = to_rgb(pixels, frame.color_type, frame.width, frame.height)?;
    Ok(DecodedRgb { width: frame.width, height: frame.height, rgb })
}

/// Converts decoded 8-bit PNG pixel data into tightly packed 3-byte RGB.
fn to_rgb(
    pixels: &[u8],
    color_type: png::ColorType,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "pixel count overflow".to_owned())?;
    let expected = |bpp: usize| -> Result<&[u8], String> {
        let len = count.checked_mul(bpp).ok_or_else(|| "pixel byte overflow".to_owned())?;
        pixels
            .get(..len)
            .ok_or_else(|| format!("truncated PNG pixel buffer ({} < {len})", pixels.len()))
    };

    let mut rgb = Vec::with_capacity(count * 3);
    match color_type {
        png::ColorType::Rgb => rgb.extend_from_slice(expected(3)?),
        png::ColorType::Rgba => {
            for px in expected(4)?.as_chunks::<4>().0 {
                rgb.extend_from_slice(&px[..3]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in expected(1)? {
                rgb.extend_from_slice(&[g, g, g]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in expected(2)?.as_chunks::<2>().0 {
                rgb.extend_from_slice(&[px[0], px[0], px[0]]);
            }
        }
        other => return Err(format!("unsupported PNG colour type {other:?}")),
    }
    Ok(rgb)
}

/// Scans rectangle `[x_offset..x_offset + crop_w, 0..height]` in an RGB buffer of width `full_w`,
/// counting non-black pixels and optionally copying the cropped rows into `out`.
fn scan_region(
    rgb: &[u8],
    full_w: u32,
    x_offset: u32,
    crop_w: u32,
    height: u32,
    mut out: Option<&mut Vec<u8>>,
) -> ScreenMetrics {
    let full_stride = full_w as usize * 3;
    let crop_stride = crop_w as usize * 3;
    let x_byte = x_offset as usize * 3;
    let mut non_black: u64 = 0;

    for row in 0..height as usize {
        let start = row * full_stride + x_byte;
        let slice = &rgb[start..start + crop_stride];
        if let Some(buf) = out.as_deref_mut() {
            buf.extend_from_slice(slice);
        }
        for px in slice.as_chunks::<3>().0 {
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                non_black += 1;
            }
        }
    }
    let total_pixels = u64::from(crop_w) * u64::from(height);
    ScreenMetrics { width: crop_w, height, non_black_pixels: non_black, total_pixels }
}

/// Measures non-black pixels in rectangle `[x_offset..x_offset + crop_w, 0..height]` without
/// copying pixel data.
fn measure_region(
    rgb: &[u8],
    full_w: u32,
    x_offset: u32,
    crop_w: u32,
    height: u32,
) -> ScreenMetrics {
    scan_region(rgb, full_w, x_offset, crop_w, height, None)
}

/// Crops rectangle `[x_offset..x_offset + crop_w, 0..height]` from an RGB buffer of width `full_w`
/// and counts non-black pixels.
fn crop_rgb(
    rgb: &[u8],
    full_w: u32,
    x_offset: u32,
    crop_w: u32,
    height: u32,
) -> (Vec<u8>, ScreenMetrics) {
    let mut out = Vec::with_capacity(crop_w as usize * 3 * height as usize);
    let metrics = scan_region(rgb, full_w, x_offset, crop_w, height, Some(&mut out));
    (out, metrics)
}

/// Encodes tightly packed RGB bytes as a compressed PNG.
fn encode_rgb_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer =
            encoder.write_header().map_err(|err| format!("writing PNG header: {err}"))?;
        writer.write_image_data(rgb).map_err(|err| format!("writing PNG data: {err}"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_measures_dual_screen_png_without_reencoding_for_probes() {
        let width = DISPLAY_SIZE.0;
        let height = 4u32;
        let mut rgb = vec![0u8; (width * height * 3) as usize];
        for row in 0..height as usize {
            for col in 0..(width / 2) as usize {
                let idx = (row * width as usize + col) * 3;
                rgb[idx] = 20;
                rgb[idx + 1] = 120;
                rgb[idx + 2] = 200;
            }
        }
        let combined = encode_rgb_png(&rgb, width, height).unwrap();
        let split = split_display_png(&combined).unwrap();
        assert_eq!(split.touchscreen.width, width / 2);
        assert_eq!(split.touchscreen.height, 4);
        assert!(split.touchscreen.is_painted());
        assert_eq!(split.touchscreen.non_black_pixels, u64::from(width / 2) * 4);
        let cluster = split.cluster.unwrap();
        assert_eq!(cluster.width, width / 2);
        assert!(!cluster.is_painted());
        assert!(split.cluster_png.is_some());

        let measured = measure_touchscreen_png(&combined).unwrap();
        assert_eq!(measured, split.touchscreen);
    }

    #[test]
    fn rejects_corrupt_or_truncated_png_bytes() {
        assert!(split_display_png(b"").is_err());
        assert!(split_display_png(b"not a png at all").is_err());
        let valid = encode_rgb_png(&[0u8; 12], 2, 2).unwrap();
        assert!(split_display_png(&valid[..valid.len() / 2]).is_err());
    }
}
