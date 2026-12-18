//! The emulated NAND chip and the disk image that holds it.
//!
//! The unit's NAND has 4 KiB pages, each with 224 bytes of out-of-band data (OOB), 64 pages to
//! an eraseblock and 4096 eraseblocks: 1 GiB. The firmware depends on the OOB (its block manager
//! for the raw partition keeps its blocks' states there) and on the unit's partitions, which
//! the device tree places at fixed offsets of that chip. The guest kernel's `nac-nand` driver
//! presents a disk as such a chip, in the geometry the host's image describes.
//!
//! The image holds the pages' data, then their OOB, then a [`DESCRIPTOR_SIZE`] descriptor
//! naming the format and the geometry:
//!
//! ```text
//! [ data: pages × page size ][ OOB: pages × OOB size ][ descriptor ]
//! ```
//!
//! A new image is erased flash: data and OOB all [`ERASED`]. Images of the emulator's earlier
//! format, a plain 1 GiB of data without OOB under a differently placed UBI, are recognised and
//! refused rather than misread.

use std::io::{self, Read, Seek, SeekFrom, Write};

use nac_iio::nba;

use crate::flash::{ERASED, Geometry};

/// Bytes of the descriptor at the end of the image.
pub const DESCRIPTOR_SIZE: usize = 4096;

const MAGIC: &[u8; 8] = b"NACNAND\0";
const FORMAT_VERSION: u32 = 1;

/// A NAND chip's geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chip {
    /// Data bytes of a page.
    pub page: u32,
    /// Out-of-band bytes of a page.
    pub oob: u32,
    pub pages_per_block: u32,
    pub blocks: u32,
}

/// Why a file isn't usable as the emulated NAND.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageError {
    #[error(
        "a NAND image of the emulator's earlier format (no out-of-band data, UBI over the whole \
         chip), which the unit's partitions can't be laid over: delete it to start with a \
         factory-fresh NAND"
    )]
    EarlierFormat,
    #[error("not a NAND image")]
    NotNand,
    #[error("NAND image format {0}, this emulator reads format {FORMAT_VERSION}")]
    OtherVersion(u32),
    #[error("a NAND image of another chip ({0:?}) than the unit's")]
    OtherChip(Chip),
    #[error("implausible NAND geometry: {0:?}")]
    ImplausibleGeometry(Chip),
    #[error("the NAND image has {actual} bytes, its geometry needs {expected}")]
    Size { expected: u64, actual: u64 },
}

impl Chip {
    /// The head unit's NAND.
    pub const UNIT: Chip = Chip { page: 4096, oob: 224, pages_per_block: 64, blocks: 4096 };

    pub fn pages(&self) -> u64 {
        u64::from(self.pages_per_block) * u64::from(self.blocks)
    }

    pub fn eraseblock(&self) -> u32 {
        self.page * self.pages_per_block
    }

    /// Data bytes of the whole chip.
    pub fn size(&self) -> u64 {
        self.pages() * u64::from(self.page)
    }

    /// Where the OOB area starts in the image.
    pub fn oob_area(&self) -> u64 {
        self.size()
    }

    /// Bytes of the image: data, OOB and descriptor.
    pub fn image_size(&self) -> u64 {
        self.size() + self.pages() * u64::from(self.oob) + DESCRIPTOR_SIZE as u64
    }

    /// The geometry, as NBA sees it on the raw partition.
    pub fn nba_layout(&self) -> nba::Layout {
        nba::Layout {
            page: self.page as usize,
            oob: self.oob as usize,
            pages_per_block: self.pages_per_block,
        }
    }

    /// The page and eraseblock, as UBI and UBIFS see them.
    pub fn geometry(&self) -> Geometry {
        Geometry { page: self.page, eraseblock: self.eraseblock() }
    }

    /// The `nac-nand` driver's `medium` parameter presenting `disk`, an image of this chip.
    pub fn medium_parameter(&self, disk: &str) -> String {
        format!("{disk},{},{},{},{}", self.page, self.oob, self.pages_per_block, self.blocks)
    }

    /// The descriptor at the end of an image of this chip.
    pub fn descriptor(&self) -> [u8; DESCRIPTOR_SIZE] {
        let mut descriptor = [0; DESCRIPTOR_SIZE];
        descriptor[..8].copy_from_slice(MAGIC);
        let fields = [FORMAT_VERSION, self.page, self.oob, self.pages_per_block, self.blocks];
        for (i, field) in fields.into_iter().enumerate() {
            descriptor[8 + 4 * i..12 + 4 * i].copy_from_slice(&field.to_le_bytes());
        }
        descriptor
    }

    /// The chip an image of `size` bytes holds, from its last [`DESCRIPTOR_SIZE`] bytes.
    pub fn of_image(size: u64, descriptor: &[u8]) -> Result<Self, ImageError> {
        if !descriptor.starts_with(MAGIC) {
            // The earlier format was erased flash or UBI in whole eraseblocks, nothing after.
            let eraseblock = u64::from(Self::UNIT.eraseblock());
            return Err(if size > 0 && size.is_multiple_of(eraseblock) {
                ImageError::EarlierFormat
            } else {
                ImageError::NotNand
            });
        }
        let le32 = |at: usize| u32::from_le_bytes(descriptor[at..at + 4].try_into().unwrap());
        let version = le32(8);
        if version != FORMAT_VERSION {
            return Err(ImageError::OtherVersion(version));
        }
        let chip =
            Chip { page: le32(12), oob: le32(16), pages_per_block: le32(20), blocks: le32(24) };
        if !chip.page.is_power_of_two()
            || chip.oob == 0
            || !chip.pages_per_block.is_power_of_two()
            || chip.blocks == 0
        {
            return Err(ImageError::ImplausibleGeometry(chip));
        }
        if size != chip.image_size() {
            return Err(ImageError::Size { expected: chip.image_size(), actual: size });
        }
        Ok(chip)
    }

    /// The chip the NAND image `image` holds, from its size and its descriptor; the outer error
    /// is one of reading.
    pub fn read_image(image: &mut (impl Read + Seek)) -> io::Result<Result<Self, ImageError>> {
        let size = image.seek(SeekFrom::End(0))?;
        let mut descriptor = vec![0; DESCRIPTOR_SIZE.min(size as usize)];
        image.seek(SeekFrom::Start(size - descriptor.len() as u64))?;
        image.read_exact(&mut descriptor)?;
        Ok(Self::of_image(size, &descriptor))
    }

    /// Writes a new image of this chip, erased flash, in pieces to `write`.
    pub fn write_erased_image(
        &self,
        mut write: impl FnMut(&[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let erased = [ERASED; 1 << 16];
        let mut left = self.image_size() - DESCRIPTOR_SIZE as u64;
        while left > 0 {
            let len = left.min(erased.len() as u64) as usize;
            write(&erased[..len])?;
            left -= len as u64;
        }
        write(&self.descriptor())
    }
}

/// An image of a chip as flash: pages' data and OOB at their places in the image. Programming
/// clears bits only, as on the chip.
pub struct ImageFlash<'a, F> {
    chip: Chip,
    image: &'a mut F,
}

impl<'a, F: Read + Write + Seek> ImageFlash<'a, F> {
    /// `image`, an image of `chip`.
    pub fn new(chip: Chip, image: &'a mut F) -> Self {
        Self { chip, image }
    }

    /// Where `page`'s data and its OOB are in the image.
    fn offsets(&self, page: u32) -> io::Result<(u64, u64)> {
        if u64::from(page) >= self.chip.pages() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("no page {page}")));
        }
        let page = u64::from(page);
        let data = page * u64::from(self.chip.page);
        Ok((data, self.chip.oob_area() + page * u64::from(self.chip.oob)))
    }

    fn read_at(&mut self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        self.image.seek(SeekFrom::Start(offset))?;
        self.image.read_exact(bytes)
    }

    fn program_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut cells = vec![0; bytes.len()];
        self.read_at(offset, &mut cells)?;
        for (cell, byte) in cells.iter_mut().zip(bytes) {
            *cell &= byte;
        }
        self.image.seek(SeekFrom::Start(offset))?;
        self.image.write_all(&cells)
    }
}

impl<F: Read + Write + Seek> nba::Flash for ImageFlash<'_, F> {
    type Error = io::Error;

    fn read_page(&mut self, page: u32, data: &mut [u8]) -> io::Result<()> {
        let (offset, _) = self.offsets(page)?;
        self.read_at(offset, data)
    }

    fn read_oob(&mut self, page: u32, oob: &mut [u8]) -> io::Result<()> {
        let (_, offset) = self.offsets(page)?;
        self.read_at(offset, oob)
    }
}

impl<F: Read + Write + Seek> nba::FlashWrite for ImageFlash<'_, F> {
    fn program_page(&mut self, page: u32, data: &[u8]) -> io::Result<()> {
        let (offset, _) = self.offsets(page)?;
        self.program_at(offset, data)
    }

    fn program_oob(&mut self, page: u32, oob: &[u8]) -> io::Result<()> {
        let (_, offset) = self.offsets(page)?;
        self.program_at(offset, oob)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Chip = Chip { page: 512, oob: 16, pages_per_block: 4, blocks: 8 };

    fn image(chip: Chip) -> Vec<u8> {
        let mut image = Vec::new();
        chip.write_erased_image(|piece| {
            image.extend_from_slice(piece);
            Ok(())
        })
        .unwrap();
        image
    }

    fn tail(image: &[u8]) -> &[u8] {
        &image[image.len().saturating_sub(DESCRIPTOR_SIZE)..]
    }

    #[test]
    fn the_unit_chip_is_a_gigabyte_with_its_oob() {
        let unit = Chip::UNIT;
        assert_eq!(unit.size(), 1 << 30);
        assert_eq!(unit.geometry(), Geometry { page: 4096, eraseblock: 256 << 10 });
        assert_eq!(unit.image_size(), (1 << 30) + 262_144 * 224 + 4096);
        assert_eq!(unit.medium_parameter("/dev/vdb"), "/dev/vdb,4096,224,64,4096");
    }

    #[test]
    fn a_new_image_is_erased_flash_that_describes_itself() {
        let image = image(SMALL);
        assert_eq!(image.len() as u64, SMALL.image_size());
        let content = &image[..image.len() - DESCRIPTOR_SIZE];
        assert_eq!(content.len() as u64, SMALL.size() + 32 * 16);
        assert!(content.iter().all(|&byte| byte == ERASED));
        assert_eq!(Chip::of_image(image.len() as u64, tail(&image)), Ok(SMALL));
        let read = Chip::read_image(&mut std::io::Cursor::new(&image)).unwrap();
        assert_eq!(read, Ok(SMALL));
        assert_eq!(
            Chip::read_image(&mut std::io::Cursor::new([])).unwrap(),
            Err(ImageError::NotNand)
        );
    }

    #[test]
    fn refuses_the_earlier_format_and_other_files() {
        // The earlier format: 1 GiB of erased flash or UBI, no descriptor.
        let erased = [ERASED; DESCRIPTOR_SIZE];
        assert_eq!(Chip::of_image(1 << 30, &erased), Err(ImageError::EarlierFormat));
        assert_eq!(Chip::of_image(12345, &erased), Err(ImageError::NotNand));
        assert_eq!(Chip::of_image(0, &[]), Err(ImageError::NotNand));
    }

    #[test]
    fn refuses_other_versions_sizes_and_geometries() {
        let image = image(SMALL);
        let size = image.len() as u64;
        assert_eq!(
            Chip::of_image(size + 1, tail(&image)),
            Err(ImageError::Size { expected: size, actual: size + 1 })
        );

        let mut descriptor = SMALL.descriptor();
        descriptor[8] = 2;
        assert_eq!(Chip::of_image(size, &descriptor), Err(ImageError::OtherVersion(2)));

        let odd = Chip { page: 500, ..SMALL };
        assert_eq!(
            Chip::of_image(odd.image_size(), &odd.descriptor()),
            Err(ImageError::ImplausibleGeometry(odd))
        );
    }
}
