//! The early display tool writes the image straight to /dev/fb0 assuming the unit's
//! 800-pixel width. Our framebuffer also holds the cluster to the right of the touchscreen.

use std::io::{BufReader, Read};
use std::path::Path;

use lzo1x::lzop;

use super::EmulationError;

/// The monochrome splash selected by the bootloader parameter `scrID=screen1`.
pub(super) const SCREEN: &str = "usr/share/screens/screen1.fb.lzo";
// The touchscreen has 480 rows of 800 XRGB pixels, four bytes per pixel.
// The cluster occupies the second half of each emulator scanline.
const ROW: usize = 800 * 4;
const STRIDE: usize = 2 * ROW;
const HEIGHT: usize = 480;

/// Repack the stock image at the emulator's stride for the temporary overlay.
pub(super) fn for_framebuffer(rootfs: &Path) -> Result<Vec<u8>, EmulationError> {
    let file = std::fs::File::open(rootfs.join(SCREEN))
        .map_err(|source| EmulationError::Read { path: SCREEN.into(), source })?;
    repack(BufReader::new(file))
}

fn repack(mut input: impl Read) -> Result<Vec<u8>, EmulationError> {
    let splash_error = |source| EmulationError::Splash { path: SCREEN, source };
    let header = lzop::read_header(&mut input).map_err(splash_error)?;
    let mut image = vec![0; ROW * HEIGHT];
    let mut remaining = image.as_mut_slice();
    lzop::decompress(&mut input, &mut remaining, &header).map_err(splash_error)?;
    if !remaining.is_empty() {
        return Err(EmulationError::Unexpected {
            path: SCREEN,
            problem: "incomplete splash image",
        });
    }

    let mut frame = vec![0; STRIDE * HEIGHT];
    for (src, dst) in image.as_chunks::<ROW>().0.iter().zip(frame.as_chunks_mut::<STRIDE>().0) {
        dst[..ROW].copy_from_slice(src);
    }
    let mut packed = Vec::new();
    lzop::compress(&mut frame.as_slice(), &mut packed, &header).map_err(splash_error)?;
    Ok(packed)
}

#[cfg(test)]
fn encode(mut image: &[u8]) -> Vec<u8> {
    let mut packed = Vec::new();
    let header = lzop::Header::new(b"screen1.fb", 0o644, 0, 5);
    lzop::compress(&mut image, &mut packed, &header).unwrap();
    packed
}

#[cfg(test)]
pub(super) fn write_sample(rootfs: &Path) {
    let path = rootfs.join(SCREEN);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, encode(&vec![0; ROW * HEIGHT])).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touchscreen_rows_keep_their_pixels_and_leave_the_cluster_black() {
        let mut image = vec![0; ROW * HEIGHT];
        for (y, row) in image.as_chunks_mut::<ROW>().0.iter_mut().enumerate() {
            row.fill((y % 255 + 1) as u8);
        }
        let packed = repack(encode(&image).as_slice()).unwrap();
        let mut input = packed.as_slice();
        let header = lzop::read_header(&mut input).unwrap();
        let mut frame = Vec::new();
        lzop::decompress(&mut input, &mut frame, &header).unwrap();
        assert_eq!(frame.len(), 2 * image.len());
        for (src, dst) in image.as_chunks::<ROW>().0.iter().zip(frame.as_chunks::<STRIDE>().0) {
            assert_eq!(&dst[..ROW], src);
            assert!(dst[ROW..].iter().all(|&byte| byte == 0));
        }
    }

    #[test]
    fn preserves_read_errors_after_the_header() {
        use std::io::ErrorKind;

        struct FailedReader;
        impl Read for FailedReader {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(ErrorKind::PermissionDenied.into())
            }
        }

        let mut header = Vec::new();
        lzop::write_header(&mut header, &lzop::Header::new(b"screen1.fb", 0o644, 0, 5)).unwrap();
        let err = repack(header.as_slice().chain(FailedReader)).unwrap_err();
        assert!(matches!(
            err,
            EmulationError::Splash { path: SCREEN, source: lzop::FileError::Io(error) }
                if error.kind() == ErrorKind::PermissionDenied
        ));
    }

    #[test]
    fn rejects_incomplete_and_oversized_images() {
        for size in [ROW * HEIGHT - 1, ROW * HEIGHT + 1] {
            assert!(repack(encode(&vec![0; size]).as_slice()).is_err());
        }
    }
}
