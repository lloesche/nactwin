//! The emulated NAND's disk image.

use std::io::{self, BufWriter, Write};
use std::path::Path;

use nac_image::flash::ERASED;

/// Creates the NAND image at `path` unless one exists: `size` bytes of erased flash, as a new
/// unit's NAND is. The guest formats it with UBI at its first boot.
///
/// Erased flash reads as 0xFF, so the image is written in full rather than created sparse; a
/// host does that in about a second, the emulated machine would take minutes.
pub fn create(path: &Path, size: u64) -> io::Result<()> {
    crate::image::create(path, |file| {
        let mut image = BufWriter::new(file);
        let chunk = [ERASED; 1 << 16];
        let mut left = size;
        while left > 0 {
            let len = left.min(chunk.len() as u64) as usize;
            image.write_all(&chunk[..len])?;
            left -= len as u64;
        }
        image.flush()
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn creates_erased_flash_once() {
        let dir = std::env::temp_dir().join(format!("nac-emu-nand-{}", std::process::id()));
        let path = dir.join("machine/nand.img");
        create(&path, 100_000).unwrap();
        let image = fs::read(&path).unwrap();
        assert_eq!(image.len(), 100_000);
        assert!(image.iter().all(|&byte| byte == 0xFF));
        assert!(!dir.join("machine/nand.img.partial").exists());

        // An existing image is the unit's state: it is never touched.
        fs::write(&path, b"state").unwrap();
        create(&path, 100_000).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"state");
        fs::remove_dir_all(dir).unwrap();
    }
}
