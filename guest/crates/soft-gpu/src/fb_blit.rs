//! Pure cluster-pane geometry helpers for presenting Vivante fbdev-EGL frames into the right half
//! `(800, 0, 800, 480)` of `/dev/fb0` (1600×480 XRGB8888), built directly on [`blit`].

use blit::{Pixels, PixelsMut, Rect};

/// The Linux framebuffer index `libWindowManagerLib.so` requests for the secondary cluster output.
pub const CLUSTER_FB_INDEX: i32 = 2;
/// Cluster LVDS2 pane inside the combined 1600×480 virtio-gpu framebuffer.
pub const CLUSTER_PANE: Rect = Rect::new(800, 0, 800, 480);

/// Normalises `fbCreateWindow(display, x, y, width, height)` arguments against [`CLUSTER_PANE`].
/// Zero width or height adopts the remaining display extent, matching Vivante's fbdev-EGL
/// convention. Returned coordinates are in cluster-display space (`(0, 0)` = top-left of LVDS2).
pub fn resolve_window_rect(x: i32, y: i32, width: i32, height: i32) -> Option<Rect> {
    let width = if width == 0 { CLUSTER_PANE.width().saturating_sub(x.max(0)) } else { width };
    let height = if height == 0 { CLUSTER_PANE.height().saturating_sub(y.max(0)) } else { height };
    let rect = Rect::new(x, y, width, height);
    (!rect.is_empty()).then_some(rect)
}

/// Blits an ARGB8888/XRGB8888 source buffer of `rect`'s dimensions into `dst`, placed at
/// `rect`'s origin inside [`CLUSTER_PANE`] and clipped so LVDS1 is never touched.
pub fn blit_to_cluster_pane(dst: &mut PixelsMut<'_>, rect: Rect, src: &Pixels<'_>) {
    let at = (CLUSTER_PANE.x1.saturating_add(rect.x1), CLUSTER_PANE.y1.saturating_add(rect.y1));
    dst.copy_from(at, src, Rect::new(0, 0, rect.width(), rect.height()), CLUSTER_PANE);
}

/// Zeroes `rect` (in cluster coordinates) inside `dst`, clipped to [`CLUSTER_PANE`].
pub fn clear_cluster_pane(dst: &mut PixelsMut<'_>, rect: Rect) {
    let translated = Rect {
        x1: rect.x1.saturating_add(CLUSTER_PANE.x1),
        y1: rect.y1.saturating_add(CLUSTER_PANE.y1),
        x2: rect.x2.saturating_add(CLUSTER_PANE.x1),
        y2: rect.y2.saturating_add(CLUSTER_PANE.y1),
    };
    if let Some(clipped) = translated.intersect(&CLUSTER_PANE) {
        dst.clear(clipped);
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    #[test]
    fn resolves_zero_dimensions_to_remaining_cluster_extent() {
        assert_eq!(CLUSTER_FB_INDEX, 2);
        let full = resolve_window_rect(0, 0, 0, 0).unwrap();
        assert_eq!(full, Rect::new(0, 0, 800, 480));
        assert_eq!(resolve_window_rect(100, 40, 0, 0), Some(Rect::new(100, 40, 700, 440)));
        assert_eq!(resolve_window_rect(0, 0, -1, 480), None);
        assert_eq!(resolve_window_rect(800, 0, 0, 480), None);
    }

    #[test]
    fn blits_only_into_cluster_pane_and_clears_back_to_black() {
        let stride = 1600 * 4;
        let mut fb = vec![0xaa; stride * 4];
        // Window starts at x = -2 (attempting to spill into LVDS1) and is 4×2.
        let rect = Rect::new(-2, 1, 4, 2);
        let mut src_bytes = vec![0u8; 4 * 2 * 4];
        for row in 0..2 {
            for col in 0..4 {
                let off = (row * 4 + col) * 4;
                src_bytes[off..off + 4].copy_from_slice(&[col as u8, row as u8, 0x55, 0xff]);
            }
        }
        let src = Pixels::new(&src_bytes, 4, 2, 16).unwrap();

        {
            let mut dst = PixelsMut::new(&mut fb, 1600, 4, stride).unwrap();
            blit_to_cluster_pane(&mut dst, rect, &src);
        }

        // LVDS1 pixel immediately left of the seam (x = 799) must remain untouched.
        let seam_left = stride + 799 * 4;
        assert_eq!(&fb[seam_left..seam_left + 4], &[0xaa; 4]);
        // Cluster pixels at x = 800, 801 receive source columns 2 and 3.
        let seam_right = stride + 800 * 4;
        assert_eq!(&fb[seam_right..seam_right + 4], &[2, 0, 0x55, 0xff]);
        assert_eq!(&fb[seam_right + 4..seam_right + 8], &[3, 0, 0x55, 0xff]);
        // Pixel at x = 802 is untouched.
        assert_eq!(&fb[seam_right + 8..seam_right + 12], &[0xaa; 4]);

        {
            let mut dst = PixelsMut::new(&mut fb, 1600, 4, stride).unwrap();
            clear_cluster_pane(&mut dst, rect);
        }
        assert_eq!(&fb[seam_left..seam_left + 4], &[0xaa; 4]);
        assert_eq!(&fb[seam_right..seam_right + 8], &[0; 8]);
        assert_eq!(&fb[seam_right + 8..seam_right + 12], &[0xaa; 4]);
    }
}
