//! Image I/O images: a 64-byte header and the data.
//!
//! An FLI image has its header first and the data after it; an NBX image (the update's
//! kernels and filesystems, written in whole eraseblocks) has its data first and the header in
//! its last 64 bytes. The header (all fields little-endian):
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 4 | magic `0x55AA55AA` |
//! | 4 | 2 | the low half of the id word, 0 |
//! | 6 | 2 | the image id |
//! | 8 | 4 | the image's size, header included |
//! | 12 | 2 | header version and subversion, 3 and 3 |
//! | 16 | 2 | state flags |
//! | 18 | 2 | the data's [`crc16`](crate::crc16) |
//! | 20 | 4 | the data's size |
//! | 24 | 4 | write count, kept by the library |
//! | 28 | 4 | the image's version, four bytes |
//! | 32 | 4 | a flash address to write it to, `0xFFFFFFFF` for none |
//! | 36 | 4 | 0 |
//! | 40 | 4 | `0xFFFFFFFF` |
//! | 44 | 4 | type: 0 FLI, 1 NBX |
//! | 48 | 4 | generation of a pair's copy, kept by the library |
//! | 52 | 12 | 0 |
//!
//! There is no CRC over the header itself; the library checks the data's CRC when it writes an
//! image, not when it reads one.

use alloc::vec::Vec;

use crate::crc16::crc16;

pub const HEADER_SIZE: usize = 64;
pub const MAGIC: u32 = 0x55aa_55aa;
/// Header version 3, subversion 3: the version the firmware writes and its state flags need.
const VERSION: [u8; 2] = [3, 3];
/// The flash address of an image the library places itself.
const ANY_ADDRESS: u32 = 0xffff_ffff;

/// An image's id. The library passes ids as 32-bit words, the id in the upper half.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImageId(pub u16);

impl ImageId {
    /// The bootloader, and its second copy.
    pub const BOOTLOADER: Self = Self(0x0601);
    pub const BOOTLOADER_ALT: Self = Self(0x060d);
    /// The hardware info, written by the factory, and its alternative copy.
    pub const HWINFO: Self = Self(0x0606);
    pub const HWINFO_ALT: Self = Self(0x0635);
    /// The persistence's early data container.
    pub const EARLY: Self = Self(0x0603);
    pub const EARLY_ALT: Self = Self(0x0604);
    /// The persistence's secured data container: the vehicle's coding among it.
    pub const SECURED: Self = Self(0x0636);
    pub const SECURED_ALT: Self = Self(0x0637);
    /// The audio DSP's data, and the id the bootloader pairs it with.
    pub const AUDIO: Self = Self(0x0646);
    pub const AUDIO_ALT: Self = Self(0x0600);

    /// The other id of a pair this crate knows.
    pub const fn pair(self) -> Option<Self> {
        Some(match self {
            Self::HWINFO => Self::HWINFO_ALT,
            Self::EARLY => Self::EARLY_ALT,
            Self::SECURED => Self::SECURED_ALT,
            Self::AUDIO => Self::AUDIO_ALT,
            _ => return None,
        })
    }

    /// The id as the library's functions take it.
    pub const fn word(self) -> u32 {
        (self.0 as u32) << 16
    }
}

/// An image's type: where its header is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Header first.
    Fli,
    /// Header last.
    Nbx,
}

/// What the image I/O library keeps in an image's header about its writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writes {
    /// How often the image was written.
    pub count: u32,
    /// The generation of its pair's copy: one more than the other copy's when written.
    pub generation: u32,
}

impl Writes {
    /// Not written by the library yet: an image as the factory's tools hand it over.
    pub const NONE: Self = Self { count: 0, generation: 0 };
    /// As the library leaves an image after writing it the first time.
    pub const FIRST: Self = Self { count: 1, generation: 1 };

    /// Whether these are a newer copy's than `other`'s: the generation counts on across
    /// `0xFFFF`, so the newer is the one less than half that range ahead.
    pub fn newer_than(&self, other: &Self) -> bool {
        ((self.generation as u16).wrapping_sub(other.generation as u16) as i16) > 0
    }
}

/// What an image's header says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub id: ImageId,
    pub kind: Kind,
    /// The image's size, header included.
    pub size: u32,
    /// The data's size.
    pub data_size: u32,
    /// The image's version, four bytes.
    pub version: [u8; 4],
    pub writes: Writes,
}

impl Header {
    /// The header of `image`: at its start (FLI) or its end (NBX), as the library looks for it.
    pub fn of(image: &[u8]) -> Option<Self> {
        let at = |offset| image.get(offset..offset + HEADER_SIZE);
        let (bytes, kind) = match at(0) {
            Some(bytes) if u32_at(bytes, 0) == MAGIC => (bytes, Kind::Fli),
            _ => (at(image.len().checked_sub(HEADER_SIZE)?)?, Kind::Nbx),
        };
        (u32_at(bytes, 0) == MAGIC && bytes[12] == VERSION[0]).then(|| Self {
            id: ImageId(u16::from_le_bytes([bytes[6], bytes[7]])),
            kind,
            size: u32_at(bytes, 8),
            data_size: u32_at(bytes, 20),
            version: bytes[28..32].try_into().unwrap(),
            writes: Writes { count: u32_at(bytes, 24), generation: u32_at(bytes, 48) },
        })
    }

    /// The data bytes of `image` described by this header, or `None` if `image` is shorter than
    /// the header plus [`Self::data_size`].
    pub fn data<'a>(&self, image: &'a [u8]) -> Option<&'a [u8]> {
        let size = self.data_size as usize;
        let total = HEADER_SIZE.checked_add(size)?;
        if image.len() < total {
            return None;
        }
        Some(match self.kind {
            Kind::Fli => &image[HEADER_SIZE..total],
            Kind::Nbx => &image[..size],
        })
    }
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// An FLI image of `data`, placed by the library, with `writes`.
pub fn fli(id: ImageId, version: [u8; 4], writes: Writes, data: &[u8]) -> Vec<u8> {
    let size = u32::try_from(HEADER_SIZE + data.len()).expect("an image fits in 4 GiB");
    let mut image = Vec::with_capacity(size as usize);
    image.extend_from_slice(&MAGIC.to_le_bytes());
    image.extend_from_slice(&0u16.to_le_bytes());
    image.extend_from_slice(&id.0.to_le_bytes());
    image.extend_from_slice(&size.to_le_bytes());
    image.extend_from_slice(&[VERSION[0], VERSION[1], 0, 0]);
    image.extend_from_slice(&0u16.to_le_bytes()); // state flags
    image.extend_from_slice(&crc16(data).to_le_bytes());
    image.extend_from_slice(&(data.len() as u32).to_le_bytes());
    image.extend_from_slice(&writes.count.to_le_bytes());
    image.extend_from_slice(&version);
    image.extend_from_slice(&ANY_ADDRESS.to_le_bytes());
    image.extend_from_slice(&0u32.to_le_bytes());
    image.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
    image.extend_from_slice(&0u32.to_le_bytes()); // FLI
    image.extend_from_slice(&writes.generation.to_le_bytes());
    image.resize(HEADER_SIZE, 0);
    image.extend_from_slice(data);
    image
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    #[test]
    fn an_fli_image_has_its_header_first() {
        let image = fli(ImageId::HWINFO, [1, 2, 3, 4], Writes { count: 5, generation: 7 }, b"data");
        assert_eq!(image.len(), 68);
        assert_eq!(&image[..4], &[0xaa, 0x55, 0xaa, 0x55]);
        assert_eq!(&image[4..8], &[0, 0, 0x06, 0x06]);
        assert_eq!(&image[12..16], &[3, 3, 0, 0]);
        assert_eq!(&image[32..36], &[0xff; 4]);
        assert_eq!(&image[64..], b"data");
        assert_eq!(&image[8..12], &68u32.to_le_bytes());
        assert_eq!(&image[18..20], &crc16(b"data").to_le_bytes());
        assert_eq!(&image[28..32], &[1, 2, 3, 4]);
        let header = Header::of(&image).unwrap();
        assert_eq!(header.data(&image), Some(&b"data"[..]));
        assert_eq!(header.data(&image[..image.len() - 1]), None);
        assert_eq!(
            header,
            Header {
                id: ImageId::HWINFO,
                kind: Kind::Fli,
                size: 68,
                data_size: 4,
                version: [1, 2, 3, 4],
                writes: Writes { count: 5, generation: 7 },
            }
        );
    }

    #[test]
    fn an_nbx_image_has_its_header_last() {
        let mut image = vec![0x11; 4096];
        let header = fli(ImageId(0x0630), [0; 4], Writes::NONE, &[]);
        image[4096 - 64..].copy_from_slice(&header);
        let header = Header::of(&image).unwrap();
        assert_eq!((header.id, header.kind), (ImageId(0x0630), Kind::Nbx));
    }

    #[test]
    fn anything_else_has_no_header() {
        assert_eq!(Header::of(&[0; 63]), None);
        assert_eq!(Header::of(&[0xff; 4096]), None);
        let mut image = fli(ImageId::HWINFO, [0; 4], Writes::NONE, &[]);
        image[12] = 2; // an older header version
        assert_eq!(Header::of(&image), None);
    }

    #[test]
    fn the_newer_copy_counts_on_across_the_wrap() {
        let generation = |generation| Writes { count: 1, generation };
        assert!(generation(2).newer_than(&generation(1)));
        assert!(!generation(1).newer_than(&generation(2)));
        assert!(generation(1).newer_than(&generation(0xffff)));
        assert!(!generation(3).newer_than(&generation(3)));
    }

    #[test]
    fn id_words_carry_the_id_in_their_upper_half() {
        assert_eq!(ImageId::HWINFO.word(), 0x0606_0000);
    }

    #[test]
    fn pairs_are_known_by_their_standard_id() {
        assert_eq!(ImageId::HWINFO.pair(), Some(ImageId::HWINFO_ALT));
        assert_eq!(ImageId::HWINFO_ALT.pair(), None);
    }
}
