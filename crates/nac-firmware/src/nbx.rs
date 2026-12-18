//! NBX images, as the update's fragments carry them: what the update installs into the unit's
//! raw NAND through its block manager (NBA), the kernels among them.
//!
//! A fragment (`.FRG`, decrypted) is a preamble (its install commands and a table of its
//! files) followed by its images. Each image is a whole number of 4 KiB pages and ends with a
//! 64-byte trailer: the magic `0x55AA55AA` (little-endian), the image id as the bootloader
//! knows it (16 bits at offset 6) and the image's size, trailer included (32 bits at offset 8).
//! The images are found from the fragment's end, trailer by trailer.
//!
//! A kernel image (`kernel.nbx`, `swl-kernel.nbx`) combines the kernel with its initramfs. It
//! starts with a 64-byte header (the magic `0x87147AB9` at offset 0x18, the number of sections
//! at 0x1C) followed by a 64-byte descriptor per section: where the bootloader loads it (start
//! and end, 64 bits each, at 0 and 8), where it is in the image (64 bits at 0x10), its name (24
//! bytes at 0x18) and its kind (32 bits at 0x30: [`SectionKind::Kernel`] or
//! [`SectionKind::Ramfs`], of which the bootloader allows one).

use crate::error::{Error, Result};

const TRAILER_LEN: usize = 64;
const TRAILER_MAGIC: u32 = 0x55AA_55AA;
const HEADER_LEN: usize = 64;
const HEADER_MAGIC: u32 = 0x8714_7AB9;
const DESCRIPTOR_LEN: usize = 64;
const NAME_LEN: usize = 24;
const PAGE: usize = 4096;
const WHAT: &str = "NBX image";

/// An image of a fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Image<'a> {
    /// The image id, e.g. `0x060B` for `swl-kernel.nbx`.
    pub id: u16,
    /// The image, its trailer included.
    pub data: &'a [u8],
}

/// What a section of a kernel image is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Kernel,
    Ramfs,
    Other(u32),
}

/// A section of a kernel image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section<'a> {
    pub name: &'a str,
    pub kind: SectionKind,
    pub data: &'a [u8],
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}

/// The images of the decrypted fragment `fragment`, last first.
pub fn images(fragment: &[u8]) -> Vec<Image<'_>> {
    let mut images = Vec::new();
    let mut end = fragment.len();
    while end >= TRAILER_LEN {
        let trailer = &fragment[end - TRAILER_LEN..end];
        let size = le32(trailer, 8) as usize;
        if le32(trailer, 0) != TRAILER_MAGIC
            || !size.is_multiple_of(PAGE)
            || size < TRAILER_LEN
            || size > end
        {
            break;
        }
        let id = u16::from_le_bytes([trailer[6], trailer[7]]);
        images.push(Image { id, data: &fragment[end - size..end] });
        end -= size;
    }
    images
}

impl<'a> Image<'a> {
    /// The sections of a kernel image.
    pub fn sections(&self) -> Result<Vec<Section<'a>>> {
        let data = self.data;
        let malformed = |reason: String| Error::malformed(WHAT, reason);
        if data.len() < HEADER_LEN || le32(data, 0x18) != HEADER_MAGIC {
            return Err(malformed(format!("image {:#06x} is no kernel image", self.id)));
        }
        let count = le32(data, 0x1C) as usize;
        let table = HEADER_LEN..HEADER_LEN + count * DESCRIPTOR_LEN;
        let table = data.get(table).ok_or_else(|| malformed(format!("{count} sections")))?;
        table
            .as_chunks::<DESCRIPTOR_LEN>()
            .0
            .iter()
            .map(|descriptor| {
                let (start, end, offset) =
                    (le64(descriptor, 0), le64(descriptor, 8), le64(descriptor, 0x10));
                let name = &descriptor[0x18..0x18 + NAME_LEN];
                let name = name.split(|&byte| byte == 0).next().unwrap_or_default();
                let name = std::str::from_utf8(name)
                    .map_err(|_| malformed("a section name that is no text".into()))?;
                let kind = match le32(descriptor, 0x30) {
                    0x10 => SectionKind::Kernel,
                    0x20 => SectionKind::Ramfs,
                    other => SectionKind::Other(other),
                };
                let range = end
                    .checked_sub(start)
                    .and_then(|len| {
                        Some(usize::try_from(offset).ok()?..usize::try_from(offset + len).ok()?)
                    })
                    .filter(|range| range.end <= data.len() - TRAILER_LEN)
                    .ok_or_else(|| malformed(format!("section {name:?} lies outside the image")))?;
                Ok(Section { name, kind, data: &data[range] })
            })
            .collect()
    }

    /// The image's initramfs: its one [`SectionKind::Ramfs`] section.
    pub fn ramfs(&self) -> Result<Section<'a>> {
        let mut ramfs = self.sections()?.into_iter().filter(|s| s.kind == SectionKind::Ramfs);
        match (ramfs.next(), ramfs.next()) {
            (Some(section), None) => Ok(section),
            (None, _) => {
                Err(Error::malformed(WHAT, format!("image {:#06x} has no ramfs", self.id)))
            }
            (Some(_), Some(_)) => {
                Err(Error::malformed(WHAT, format!("image {:#06x} has several ramfs", self.id)))
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A kernel image `id` of the sections `(name, kind, data)`, padded and with its trailer.
    pub(crate) fn kernel_image(id: u16, sections: &[(&str, u32, &[u8])]) -> Vec<u8> {
        let mut image = vec![0; HEADER_LEN + sections.len() * DESCRIPTOR_LEN];
        image[0x18..0x1C].copy_from_slice(&HEADER_MAGIC.to_le_bytes());
        image[0x1C..0x20].copy_from_slice(&(sections.len() as u32).to_le_bytes());
        for (i, (name, kind, data)) in sections.iter().enumerate() {
            let offset = image.len() as u64;
            let load = 0x1200_0000 + offset;
            let at = HEADER_LEN + i * DESCRIPTOR_LEN;
            image[at..at + 8].copy_from_slice(&load.to_le_bytes());
            image[at + 8..at + 16].copy_from_slice(&(load + data.len() as u64).to_le_bytes());
            image[at + 0x10..at + 0x18].copy_from_slice(&offset.to_le_bytes());
            image[at + 0x18..at + 0x18 + name.len()].copy_from_slice(name.as_bytes());
            image[at + 0x30..at + 0x34].copy_from_slice(&kind.to_le_bytes());
            image.extend_from_slice(data);
        }
        let size = (image.len() + TRAILER_LEN).next_multiple_of(PAGE);
        image.resize(size - TRAILER_LEN, 0);
        let mut trailer = [0; TRAILER_LEN];
        trailer[..4].copy_from_slice(&TRAILER_MAGIC.to_le_bytes());
        trailer[6..8].copy_from_slice(&id.to_le_bytes());
        trailer[8..12].copy_from_slice(&(size as u32).to_le_bytes());
        image.extend_from_slice(&trailer);
        image
    }

    /// A fragment of a preamble and `images`.
    pub(crate) fn fragment(images: &[Vec<u8>]) -> Vec<u8> {
        let mut fragment = b"preamble: INSTALL_KERNELS".to_vec();
        for image in images {
            fragment.extend_from_slice(image);
        }
        fragment
    }

    #[test]
    fn finds_the_images_and_their_sections() {
        let normal =
            kernel_image(0x630, &[("early", 0x20, b"ramfs one"), ("kernel", 0x10, b"zimage")]);
        let update = kernel_image(0x60B, &[("swl", 0x20, b"ramfs two"), ("kernel", 0x10, b"z")]);
        let fragment = fragment(&[normal, update]);
        let images = images(&fragment);
        assert_eq!(images.iter().map(|i| i.id).collect::<Vec<_>>(), [0x60B, 0x630]);
        let sections = images[0].sections().unwrap();
        assert_eq!(
            sections[0],
            Section { name: "swl", kind: SectionKind::Ramfs, data: b"ramfs two" }
        );
        assert_eq!(sections[1].kind, SectionKind::Kernel);
        assert_eq!(images[1].ramfs().unwrap().data, b"ramfs one");
    }

    #[test]
    fn rejects_what_isnt_a_kernel_image() {
        assert!(images(b"no images here").is_empty());
        let two = kernel_image(0x60B, &[("a", 0x20, b"x"), ("b", 0x20, b"y")]);
        assert!(images(&two)[0].ramfs().is_err());
        let mut outside = kernel_image(0x60B, &[("a", 0x20, b"x")]);
        outside[HEADER_LEN + 12] = 0x01; // the end, far beyond the image
        assert!(images(&outside)[0].sections().is_err());
    }
}
