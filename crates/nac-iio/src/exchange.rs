//! The bootloader's exchange data: images it read from flash, left in RAM for the kernel.
//!
//! A table of contents (TOC) comes first, the images after it, each on a page of its own (user
//! space maps them). The unit's bootloader names the TOC's physical address in the device tree
//! and its TOC holds physical addresses; the emulator's exchange data is a file with the same
//! layout, offsets into the file in their place (see the kernel's `nac-shm-access`).
//!
//! TOC header, 44 bytes: magic `0x92340AC2`, version `0x01000000`, the number of entries, the
//! permanent area (start, end), the temporary area (start, end), 16 reserved bytes. Each entry,
//! 56 bytes: the image (start, end), its file's name (24 bytes, NUL-terminated), mode (2 bytes,
//! then 2 reserved), owner and group (4 bytes each), 12 reserved bytes. An image of the
//! temporary area can be deleted by its user, to give its memory back.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use crate::image::ImageId;
use crate::nba::{self, Flash, Layout, Map};

const MAGIC: u32 = 0x9234_0ac2;
const VERSION: u32 = 0x0100_0000;
const HEADER_SIZE: usize = 44;
const ENTRY_SIZE: usize = 56;
const NAME_SIZE: usize = 24;
/// The granule of the images: user space maps them, a page at a time.
pub const PAGE_SIZE: usize = 4096;

/// An image the bootloader reads, and how it presents it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cached {
    /// The pair: the newer of the two copies is read, or the one there is.
    pub id: ImageId,
    pub alt: ImageId,
    /// Its file's mode, owner and group (numeric: the bootloader knows no names).
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    /// Whether its user may delete it once read.
    pub temporary: bool,
}

impl Cached {
    /// Its file's name: `iio_<id>`, the name the image I/O cache library opens.
    pub fn name(&self) -> String {
        let mut name = String::new();
        write!(name, "iio_{:04x}", self.id.0).unwrap();
        name
    }
}

/// What a Wave 2 unit's bootloader reads: the image cache table of its flash layout
/// (NAND256-eMMC), as `libssw-imageio-dft-nand256-emmc.so` carries it too. Its first entry, the
/// pseudo image `0xFF80` (the bootloader's own flash table, owned by `persIio`), has no reader
/// in the root filesystem and is left out.
pub const WAVE2: [Cached; 4] = [
    // persErly: the persistence's early data
    Cached {
        id: ImageId::EARLY,
        alt: ImageId::EARLY_ALT,
        mode: 0o666,
        uid: 10591,
        gid: 10591,
        temporary: false,
    },
    // persScrd: the secured data, the vehicle's coding among it
    Cached {
        id: ImageId::SECURED,
        alt: ImageId::SECURED_ALT,
        mode: 0o666,
        uid: 10592,
        gid: 10592,
        temporary: false,
    },
    // persHwi: the hardware info
    Cached {
        id: ImageId::HWINFO,
        alt: ImageId::HWINFO_ALT,
        mode: 0o666,
        uid: 10590,
        gid: 10590,
        temporary: false,
    },
    // audmgr: the audio DSP's data, deleted by its reader once loaded
    Cached {
        id: ImageId::AUDIO,
        alt: ImageId::AUDIO_ALT,
        mode: 0o666,
        uid: 14573,
        gid: 14573,
        temporary: true,
    },
];

/// What the bootloader reads for the exchange data from NBA's volume: for each image of
/// [`WAVE2`] the newer of its two copies, or the one there is; images the unit doesn't have are
/// left out.
pub fn read<F: Flash>(
    flash: &mut F,
    layout: Layout,
    map: &Map,
) -> Result<Vec<(Cached, Vec<u8>)>, F::Error> {
    let mut images = Vec::new();
    for cached in WAVE2 {
        let standard = nba::read_image(flash, layout, map, cached.id)?;
        let alternative = nba::read_image(flash, layout, map, cached.alt)?;
        let newest = match (standard, alternative) {
            (Some(a), Some(b)) => Some(if b.0.writes.newer_than(&a.0.writes) { b } else { a }),
            (one, other) => one.or(other),
        };
        images.extend(newest.map(|(_, image)| (cached, image)));
    }
    Ok(images)
}

/// The exchange data of `images`, each read for its [`Cached`] entry: the TOC, then the permanent
/// images, then the temporary ones, each starting on a page of its own.
pub fn build(images: &[(Cached, Vec<u8>)]) -> Vec<u8> {
    let toc_size = (HEADER_SIZE + ENTRY_SIZE * images.len()).next_multiple_of(PAGE_SIZE);
    let mut bodies = Vec::new();
    let mut entries = Vec::new();
    let mut area = |temporary: bool| {
        let start = toc_size + bodies.len();
        for (cached, image) in images.iter().filter(|(c, _)| c.temporary == temporary) {
            let at = toc_size + bodies.len();
            entries.push(entry(cached, at, at + image.len()));
            bodies.extend_from_slice(image);
            bodies.resize(bodies.len().next_multiple_of(PAGE_SIZE), 0);
        }
        (start, toc_size + bodies.len())
    };
    let permanent = area(false);
    let temporary = area(true);

    let mut data = Vec::with_capacity(toc_size + bodies.len());
    for word in [MAGIC, VERSION, images.len() as u32] {
        data.extend_from_slice(&word.to_le_bytes());
    }
    for offset in [permanent.0, permanent.1, temporary.0, temporary.1] {
        data.extend_from_slice(&offset_word(offset).to_le_bytes());
    }
    data.resize(HEADER_SIZE, 0);
    for entry in entries {
        data.extend_from_slice(&entry);
    }
    data.resize(toc_size, 0);
    data.extend_from_slice(&bodies);
    data
}

fn offset_word(offset: usize) -> u32 {
    u32::try_from(offset).expect("exchange data fits in 4 GiB")
}

fn entry(cached: &Cached, start: usize, end: usize) -> [u8; ENTRY_SIZE] {
    let mut entry = [0; ENTRY_SIZE];
    entry[0..4].copy_from_slice(&offset_word(start).to_le_bytes());
    entry[4..8].copy_from_slice(&offset_word(end).to_le_bytes());
    let name = cached.name();
    assert!(name.len() < NAME_SIZE);
    entry[8..8 + name.len()].copy_from_slice(name.as_bytes());
    entry[32..34].copy_from_slice(&cached.mode.to_le_bytes());
    entry[36..40].copy_from_slice(&cached.uid.to_le_bytes());
    entry[40..44].copy_from_slice(&cached.gid.to_le_bytes());
    entry
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn word(data: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
    }

    #[test]
    fn the_newer_copy_of_each_pair_is_read() {
        use crate::image::{Writes, fli};
        use crate::nba::tests::{Memory, header};
        use crate::nba::write_leb;

        let layout = Layout::UNIT;
        let mut flash = Memory::erased(layout, 24);
        // The hardware info in its standard copy only; the early data in both, the
        // alternative one newer across the counter's wrap; no secured data.
        let generation = |generation| Writes { count: 1, generation };
        let hwinfo = fli(ImageId::HWINFO, [0; 4], Writes::FIRST, b"keys");
        let early_old = fli(ImageId::EARLY, [0; 4], generation(0xffff), b"old");
        let early_new = fli(ImageId::EARLY_ALT, [0; 4], generation(1), b"new");
        write_leb(&mut flash, layout, header(8, 3, 1), &hwinfo).unwrap();
        write_leb(&mut flash, layout, header(9, 10, 1), &early_old).unwrap();
        write_leb(&mut flash, layout, header(10, 11, 1), &early_new).unwrap();
        let map = Map::scan(
            &mut flash,
            layout,
            nba::Volume { first_peb: 8, pebs: 16, reserved: 0, lebs: 60 },
        )
        .unwrap();

        let images = read(&mut flash, layout, &map).unwrap();
        let names: Vec<String> = images.iter().map(|(cached, _)| cached.name()).collect();
        assert_eq!(names, ["iio_0603", "iio_0606"]);
        assert_eq!(images[0].1, early_new, "newer across the wrap");
        assert_eq!(images[1].1, hwinfo, "cut to its size");
    }

    #[test]
    fn images_follow_the_toc_page_aligned_temporary_ones_last() {
        let data = build(&[(WAVE2[3], vec![3; 10]), (WAVE2[2], vec![2; 5000])]);
        assert_eq!(data.len(), 4 * PAGE_SIZE);
        assert_eq!((word(&data, 0), word(&data, 4), word(&data, 8)), (MAGIC, VERSION, 2));
        // permanent area: the hardware info, two pages; temporary: the audio data
        assert_eq!([word(&data, 12), word(&data, 16)], [4096, 3 * 4096]);
        assert_eq!([word(&data, 20), word(&data, 24)], [3 * 4096, 4 * 4096]);

        let hwinfo = &data[HEADER_SIZE..HEADER_SIZE + ENTRY_SIZE];
        assert_eq!([word(hwinfo, 0), word(hwinfo, 4)], [4096, 4096 + 5000]);
        assert_eq!(&hwinfo[8..17], b"iio_0606\0");
        assert_eq!(&hwinfo[32..34], &0o666u16.to_le_bytes());
        assert_eq!([word(hwinfo, 36), word(hwinfo, 40)], [10590, 10590]);
        let audio = &data[HEADER_SIZE + ENTRY_SIZE..HEADER_SIZE + 2 * ENTRY_SIZE];
        assert_eq!([word(audio, 0), word(audio, 4)], [3 * 4096, 3 * 4096 + 10]);
        assert_eq!(&audio[8..17], b"iio_0646\0");

        assert!(data[4096..4096 + 5000].iter().all(|&b| b == 2));
        assert!(data[3 * 4096..3 * 4096 + 10].iter().all(|&b| b == 3));
    }

    #[test]
    fn names_are_the_cache_librarys() {
        assert_eq!(WAVE2.map(|c| c.name()), ["iio_0603", "iio_0636", "iio_0606", "iio_0646"]);
    }
}
