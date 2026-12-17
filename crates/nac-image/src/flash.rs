//! The emulated NAND's flash geometry, and what UBI left on it.
//!
//! The firmware's UBIFS images are made for a particular flash geometry (page and eraseblock
//! size), which UBI and UBIFS check at mount time. [`Geometry`] is read from the root filesystem
//! image itself, and the emulated NAND is presented in exactly that geometry. Before UBI is
//! attached, the NAND's first written eraseblock tells whether it is erased flash, UBI made for
//! this geometry, or something else ([`Geometry::inspect`]).

/// What erased flash reads as.
pub const ERASED: u8 = 0xFF;

/// Bytes of UBI's erase counter header at the start of every eraseblock it has written.
pub const EC_HEADER_SIZE: usize = 64;

/// Bytes of a UBIFS image needed to read its superblock.
pub const UBIFS_SUPERBLOCK_SIZE: usize = 4096;

/// Flash geometry: the NAND page (UBI's minimum I/O unit) and the physical eraseblock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub page: u32,
    pub eraseblock: u32,
}

/// What [`Geometry::inspect`] finds at the start of an eraseblock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eraseblock {
    /// Erased: UBI hasn't written it yet.
    Erased,
    /// UBI's erase counter header, for this geometry.
    Ubi,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FlashError {
    #[error("not a UBIFS image")]
    NotUbifs,
    #[error("implausible UBIFS geometry: {page} byte pages, {leb} byte logical eraseblocks")]
    ImplausibleGeometry { page: u32, leb: u32 },
    #[error(
        "UBI on the NAND was made for another flash geometry (headers at {vid_header}, data at \
         {data}; the root filesystem image needs {expected_vid_header} and {expected_data})"
    )]
    OtherGeometry { vid_header: u32, data: u32, expected_vid_header: u32, expected_data: u32 },
    #[error("the NAND holds neither erased flash nor UBI")]
    NotUbi,
}

impl Geometry {
    /// The geometry a UBIFS image was made for, from its superblock (the image's first node,
    /// within its first [`UBIFS_SUPERBLOCK_SIZE`] bytes).
    pub fn of_ubifs_image(superblock: &[u8]) -> Result<Self, FlashError> {
        const MAGIC: u32 = 0x0610_1831;
        const SUPERBLOCK_NODE: u8 = 6;
        let le32 = |at: usize| -> u32 {
            superblock.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        if le32(0) != MAGIC || superblock.get(20) != Some(&SUPERBLOCK_NODE) {
            return Err(FlashError::NotUbifs);
        }
        // ubifs_sb_node: 24-byte common header, 2 padding, key hash, key format, flags, then
        // min_io_size and leb_size.
        let (page, leb) = (le32(32), le32(36));
        if !page.is_power_of_two() || leb == 0 || leb % page != 0 {
            return Err(FlashError::ImplausibleGeometry { page, leb });
        }
        Ok(Self { page, eraseblock: leb + 2 * page })
    }

    /// Where UBI keeps an eraseblock's volume identifier header: the second page (UBI's
    /// default for flash without sub-pages, as block2mtd presents it).
    pub fn vid_header_offset(&self) -> u32 {
        self.page
    }

    /// Where an eraseblock's data starts, after UBI's two headers of a page each.
    pub fn data_offset(&self) -> u32 {
        2 * self.page
    }

    /// The usable size of an eraseblock.
    pub fn leb_size(&self) -> u32 {
        self.eraseblock - self.data_offset()
    }

    /// What the start of an eraseblock (its first [`EC_HEADER_SIZE`] bytes) holds: erased
    /// flash, or UBI's erase counter header for this geometry. Anything else is an error, so
    /// UBI is never attached to flash it would misread.
    pub fn inspect(&self, head: &[u8]) -> Result<Eraseblock, FlashError> {
        const UBI_EC_MAGIC: &[u8; 4] = b"UBI#";
        let head = head.get(..EC_HEADER_SIZE).ok_or(FlashError::NotUbi)?;
        if head.iter().all(|&byte| byte == ERASED) {
            return Ok(Eraseblock::Erased);
        }
        if !head.starts_with(UBI_EC_MAGIC) {
            return Err(FlashError::NotUbi);
        }
        // ubi_ec_hdr: magic, version, 3 padding, erase counter (8), then the big-endian offsets.
        let be32 = |at: usize| u32::from_be_bytes(head[at..at + 4].try_into().unwrap());
        let (vid_header, data) = (be32(16), be32(20));
        if (vid_header, data) != (self.vid_header_offset(), self.data_offset()) {
            return Err(FlashError::OtherGeometry {
                vid_header,
                data,
                expected_vid_header: self.vid_header_offset(),
                expected_data: self.data_offset(),
            });
        }
        Ok(Eraseblock::Ubi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The head unit's NAND: 4 KiB pages, 256 KiB eraseblocks.
    const NAC: Geometry = Geometry { page: 4096, eraseblock: 256 << 10 };

    /// A UBIFS superblock node with the given minimum I/O unit and LEB size.
    fn superblock(page: u32, leb: u32) -> Vec<u8> {
        let mut node = vec![0; UBIFS_SUPERBLOCK_SIZE];
        node[0..4].copy_from_slice(&0x0610_1831u32.to_le_bytes());
        node[20] = 6;
        node[32..36].copy_from_slice(&page.to_le_bytes());
        node[36..40].copy_from_slice(&leb.to_le_bytes());
        node
    }

    /// UBI's erase counter header with the given offsets.
    fn ec_header(vid_header: u32, data: u32) -> [u8; EC_HEADER_SIZE] {
        let mut header = [0; EC_HEADER_SIZE];
        header[0..4].copy_from_slice(b"UBI#");
        header[4] = 1;
        header[15] = 3; // erase counter
        header[16..20].copy_from_slice(&vid_header.to_be_bytes());
        header[20..24].copy_from_slice(&data.to_be_bytes());
        header
    }

    #[test]
    fn reads_the_geometry_from_the_superblock() {
        let geometry = Geometry::of_ubifs_image(&superblock(4096, 248 << 10)).unwrap();
        assert_eq!(geometry, NAC);
        assert_eq!((geometry.vid_header_offset(), geometry.data_offset()), (4096, 8192));
        assert_eq!(geometry.leb_size(), 248 << 10);
    }

    #[test]
    fn rejects_other_images_and_implausible_geometries() {
        let mut not_a_superblock = superblock(4096, 248 << 10);
        not_a_superblock[20] = 1;
        assert_eq!(Geometry::of_ubifs_image(&not_a_superblock), Err(FlashError::NotUbifs));
        assert_eq!(Geometry::of_ubifs_image(&[0; 16]), Err(FlashError::NotUbifs));
        assert_eq!(
            Geometry::of_ubifs_image(&superblock(3000, 6000)),
            Err(FlashError::ImplausibleGeometry { page: 3000, leb: 6000 })
        );
        assert!(Geometry::of_ubifs_image(&superblock(4096, 4097)).is_err());
    }

    #[test]
    fn tells_erased_flash_from_ubi() {
        assert_eq!(NAC.inspect(&[ERASED; EC_HEADER_SIZE]), Ok(Eraseblock::Erased));
        assert_eq!(NAC.inspect(&ec_header(4096, 8192)), Ok(Eraseblock::Ubi));
    }

    #[test]
    fn refuses_ubi_of_another_geometry_and_anything_else() {
        assert_eq!(
            NAC.inspect(&ec_header(2048, 4096)),
            Err(FlashError::OtherGeometry {
                vid_header: 2048,
                data: 4096,
                expected_vid_header: 4096,
                expected_data: 8192
            })
        );
        // A never-erased (sparse, all-zero) image, and a short read.
        assert_eq!(NAC.inspect(&[0; EC_HEADER_SIZE]), Err(FlashError::NotUbi));
        assert_eq!(NAC.inspect(&[ERASED; 8]), Err(FlashError::NotUbi));
    }
}
