//! Pure-Rust QCOW2 v3 backing-file overlay creation.
//!
//! Creates a tiny copy-on-write QCOW2 v3 image backed by a read-only raw disk image without
//! requiring an external `qemu-img` binary (which is not bundled in `nactwin`'s runtime). All
//! guest writes go to the overlay while the backing image stays untouched, and subsequent reboots
//! against the same overlay preserve everything written so far.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// QCOW2 magic bytes (`"QFI\xfb"`).
const MAGIC: &[u8; 4] = b"QFI\xfb";
/// QCOW2 format version 3.
const VERSION: u32 = 3;
/// 64 KiB clusters (`1 << 16`).
const CLUSTER_BITS: u32 = 16;
const CLUSTER_SIZE: u64 = 1 << CLUSTER_BITS;
/// 16-bit refcounts (`refcount_order = 4` -> `1 << 4 = 16` bits per cluster).
const REFCOUNT_ORDER: u32 = 4;
/// Standard QCOW2 v3 header length (bytes).
const HEADER_LEN: u32 = 104;
/// Header extension type for backing file format (`"raw"`).
const EXT_BACKING_FORMAT: u32 = 0xe279_2aca;
/// Backing file format string.
const BACKING_FORMAT: &[u8] = b"raw";
/// Maximum backing-file path length permitted by the QCOW2 specification (`1023` bytes).
pub const MAX_BACKING_PATH_BYTES: usize = 1023;

/// Validates that `path` is a valid, non-empty backing file path that QEMU can open as a QCOW2
/// backing file (UTF-8, at most [`MAX_BACKING_PATH_BYTES`] bytes, no control characters, and no
/// non-ASCII bytes that bundled Windows QEMU's narrow-char `open()` cannot resolve).
pub fn validate_backing_path(path: &Path) -> io::Result<String> {
    let abs = std::path::absolute(path)?;
    let text = abs.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("backing path {} is not valid UTF-8", abs.display()),
        )
    })?;
    if text.len() > MAX_BACKING_PATH_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "backing path {} is {} bytes, exceeding the {MAX_BACKING_PATH_BYTES}-byte QCOW2 \
                 limit",
                abs.display(),
                text.len()
            ),
        ));
    }
    if text.bytes().any(|b| b < 0x20 || b == 0x7f || (cfg!(windows) && !b.is_ascii())) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "backing path {} contains characters QEMU cannot open reliably; move the test \
                 machine to a plain ASCII path",
                abs.display()
            ),
        ));
    }
    Ok(text.to_owned())
}

/// Creates a new QCOW2 v3 overlay at `overlay` backed by the raw disk image at `backing`.
///
/// The backing path is resolved to an absolute path and validated via [`validate_backing_path`] so
/// QEMU can locate it regardless of working directory. The file is written atomically via a
/// `.partial` sibling and renamed into place.
pub fn create_overlay(overlay: &Path, backing: &Path) -> io::Result<()> {
    let backing_str = validate_backing_path(backing)?;
    let backing_size = fs::metadata(&backing_str)?.len();
    if backing_size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("backing image {backing_str} is empty"),
        ));
    }
    let backing_bytes = backing_str.as_bytes();

    // Each L2 table holds `CLUSTER_SIZE / 8 = 8192` entries covering `8192 * 64 KiB = 512 MiB`.
    let l2_coverage = CLUSTER_SIZE * (CLUSTER_SIZE / 8);
    let l1_entries = backing_size.div_ceil(l2_coverage);
    let l1_size = u32::try_from(l1_entries).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "backing image too large for QCOW2 L1 table")
    })?;
    let l1_bytes = u64::from(l1_size) * 8;
    let l1_clusters = l1_bytes.div_ceil(CLUSTER_SIZE).max(1);

    // Layout:
    //   cluster 0: header + extensions + backing path
    //   cluster 1: refcount table (entry 0 -> cluster 2)
    //   cluster 2: refcount block (refcount = 1 for clusters 0..(3 + l1_clusters))
    //   clusters 3..(3 + l1_clusters): zeroed L1 table
    let refcount_table_offset = CLUSTER_SIZE;
    let refcount_block_offset = 2 * CLUSTER_SIZE;
    let l1_table_offset = 3 * CLUSTER_SIZE;
    let total_clusters = 3 + l1_clusters;

    let max_refblock_entries = CLUSTER_SIZE / 2; // 16-bit refcounts
    if total_clusters > max_refblock_entries {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "backing image requires multiple refcount blocks",
        ));
    }

    // Header extensions start at byte 104:
    //   104..120: backing format extension (4B type + 4B len + 3B "raw" + 5B pad)
    //   120..128: end-of-extensions marker (4B type=0 + 4B len=0)
    //   128..   : backing file path
    let backing_file_offset: u64 = 128;
    let backing_file_size = backing_bytes.len() as u32;

    let mut cluster0 = vec![0u8; CLUSTER_SIZE as usize];
    cluster0[0..4].copy_from_slice(MAGIC);
    cluster0[4..8].copy_from_slice(&VERSION.to_be_bytes());
    cluster0[8..16].copy_from_slice(&backing_file_offset.to_be_bytes());
    cluster0[16..20].copy_from_slice(&backing_file_size.to_be_bytes());
    cluster0[20..24].copy_from_slice(&CLUSTER_BITS.to_be_bytes());
    cluster0[24..32].copy_from_slice(&backing_size.to_be_bytes());
    // 32..36: crypt_method = 0
    cluster0[36..40].copy_from_slice(&l1_size.to_be_bytes());
    cluster0[40..48].copy_from_slice(&l1_table_offset.to_be_bytes());
    cluster0[48..56].copy_from_slice(&refcount_table_offset.to_be_bytes());
    cluster0[56..60].copy_from_slice(&1u32.to_be_bytes()); // refcount_table_clusters
    // 60..96: nb_snapshots, snapshots_offset, incompatible/compatible/autoclear features = 0
    cluster0[96..100].copy_from_slice(&REFCOUNT_ORDER.to_be_bytes());
    cluster0[100..104].copy_from_slice(&HEADER_LEN.to_be_bytes());
    // Backing format extension
    cluster0[104..108].copy_from_slice(&EXT_BACKING_FORMAT.to_be_bytes());
    cluster0[108..112].copy_from_slice(&(BACKING_FORMAT.len() as u32).to_be_bytes());
    cluster0[112..115].copy_from_slice(BACKING_FORMAT);
    // 120..128: end-of-extensions (already zero)
    let start = backing_file_offset as usize;
    cluster0[start..start + backing_bytes.len()].copy_from_slice(backing_bytes);

    let mut cluster1 = vec![0u8; CLUSTER_SIZE as usize];
    cluster1[0..8].copy_from_slice(&refcount_block_offset.to_be_bytes());

    let mut cluster2 = vec![0u8; CLUSTER_SIZE as usize];
    for idx in 0..total_clusters as usize {
        cluster2[idx * 2..idx * 2 + 2].copy_from_slice(&1u16.to_be_bytes());
    }

    crate::image::create(overlay, |file| {
        file.write_all(&cluster0)?;
        file.write_all(&cluster1)?;
        file.write_all(&cluster2)?;
        // Extend to cover the zeroed L1 table clusters.
        file.set_len(total_clusters * CLUSTER_SIZE)
    })
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    #[test]
    fn creates_overlay_with_expected_header_and_size() {
        let dir = std::env::temp_dir().join(format!("nac-emu-qcow2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let backing = dir.join("emmc.img");
        let f = File::create(&backing).unwrap();
        f.set_len(16 * 1024 * 1024 * 1024).unwrap(); // 16 GiB sparse
        drop(f);

        let overlay = dir.join("emmc.qcow2");
        create_overlay(&overlay, &backing).unwrap();

        let bytes = fs::read(&overlay).unwrap();
        assert_eq!(&bytes[0..4], MAGIC);
        assert_eq!(bytes.len() as u64, 4 * CLUSTER_SIZE);
        let abs = std::path::absolute(&backing).unwrap();
        let abs_str = abs.to_str().unwrap();
        let len = u32::from_be_bytes(bytes[16..20].try_into().unwrap()) as usize;
        assert_eq!(&bytes[128..128 + len], abs_str.as_bytes());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_empty_backing_and_overlong_paths() {
        let dir = std::env::temp_dir().join(format!("nac-emu-qcow2-empty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let backing = dir.join("empty.img");
        fs::write(&backing, []).unwrap();
        let err = create_overlay(&dir.join("out.qcow2"), &backing).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let overlong = dir.join("a".repeat(MAX_BACKING_PATH_BYTES + 1));
        let err = validate_backing_path(&overlong).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let ctrl = dir.join("bad\npath");
        let err = validate_backing_path(&ctrl).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        fs::remove_dir_all(&dir).unwrap();
    }
}
