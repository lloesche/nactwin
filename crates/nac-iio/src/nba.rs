//! NBA, the firmware's block manager on the NAND's raw partition, in its on-flash format.
//!
//! NBA (`ssw_pers_nba_svc`) keeps a volume of logical eraseblocks (LEBs) on physical ones
//! (PEBs) of the raw partition, and the image I/O service keeps its NAND images in LEBs. The
//! bootloader reads the same format to load its kernels and the exchange data's images. On the
//! flash, from the daemon's code and what it writes:
//!
//! - a PEB's first page starts with its 36-byte header (little-endian words): 0, the magic
//!   `HabN`, the PEB, the LEB, a sequence number (the highest of the blocks in use, plus one:
//!   the daemon's log calls it EC), the page holding the block's state, 1, the LEB's update
//!   count (a new copy of a LEB counts one up), 0;
//! - the LEB's data are the pages after the two header pages: 62 pages of 4 KiB, 248 KiB;
//! - the block's state is an 8-byte code in the last 8 bytes of the out-of-band data (OOB) of
//!   its state page, the first data page. The codes clear bits as the block goes from erased to
//!   in use, discarding and discarded (programming flash clears bits only); a reader takes the
//!   code nearest to what it reads (by differing bits), so a flipped bit doesn't change it.
//!
//! See docs/imageio.md.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use crate::image::{Header, ImageId, Kind};

/// `HabN`.
pub const MAGIC: u32 = 0x4e62_6148;
/// Pages at the start of a PEB that hold no LEB data: the header's and one more.
pub const HEADER_PAGES: u32 = 2;
/// The header's size.
pub const HEADER_SIZE: usize = 36;
/// The header's word that is always 1.
const HEADER_VERSION: u32 = 1;
/// Bytes of the block state code, at the end of the state page's OOB.
const STATE_SIZE: usize = 8;

/// The flash's geometry, as NBA sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub page: usize,
    pub oob: usize,
    pub pages_per_block: u32,
}

impl Layout {
    /// The unit's NAND: 4 KiB pages with 224 bytes of OOB, 64 pages to an eraseblock.
    pub const UNIT: Self = Self { page: 4096, oob: 224, pages_per_block: 64 };

    /// A LEB's size: an eraseblock less its header pages.
    pub const fn leb_size(&self) -> usize {
        (self.pages_per_block - HEADER_PAGES) as usize * self.page
    }

    /// First page index of physical eraseblock `peb`.
    pub const fn first_page(&self, peb: u32) -> u32 {
        peb * self.pages_per_block
    }
}

/// NBA's volume: the PEBs it manages and the LEBs it offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Volume {
    pub first_peb: u32,
    pub pebs: u32,
    /// The PEBs at the volume's start that the daemon keeps to itself: it doesn't scan them
    /// and puts no LEB there.
    pub reserved: u32,
    pub lebs: u32,
}

impl Volume {
    /// The unit's, as its device tree defines it (`volume` of the raw partition's node): PEBs
    /// 8 to 95, after the boot ROM's structures and the bootloaders, 60 LEBs; the daemon reserves
    /// the first 8 of them (its scan reports "8 RESERVED" and starts at PEB 16).
    pub const UNIT: Self = Self { first_peb: 8, pebs: 88, reserved: 8, lebs: 60 };

    /// The PEBs that hold LEBs.
    pub fn usable(&self) -> core::ops::Range<u32> {
        self.first_peb + self.reserved..self.first_peb + self.pebs
    }
}

/// A PEB's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockState {
    Erased,
    InUse,
    Discarding,
    Discarded,
    Bad,
}

impl BlockState {
    const ALL: [Self; 5] =
        [Self::Erased, Self::InUse, Self::Discarding, Self::Discarded, Self::Bad];

    /// The code as it is written.
    pub fn code(self) -> [u8; STATE_SIZE] {
        match self {
            Self::Erased => [0xff; 8],
            Self::InUse => [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0],
            Self::Discarding => [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0],
            Self::Discarded => [0xff, 0xff, 0, 0, 0, 0, 0, 0],
            Self::Bad => [0; 8],
        }
    }

    /// The state whose code is nearest to `bytes`.
    pub fn of(bytes: &[u8; STATE_SIZE]) -> Self {
        let distance = |code: &[u8; STATE_SIZE]| -> u32 {
            code.iter().zip(bytes).map(|(a, b)| (a ^ b).count_ones()).sum()
        };
        Self::ALL.into_iter().min_by_key(|state| distance(&state.code())).unwrap()
    }
}

/// A PEB's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockHeader {
    pub peb: u32,
    pub leb: u32,
    /// The block's place in the order of writes: one more than the highest of the blocks in
    /// use when it was written.
    pub sequence: u32,
    /// The page (within the PEB) whose OOB holds the block's state.
    pub state_page: u32,
    /// How often the LEB has been written: the highest is its current copy.
    pub update: u32,
}

impl BlockHeader {
    /// The header at the start of `page`, if it is one.
    pub fn parse(page: &[u8]) -> Option<Self> {
        let word = |index: usize| {
            page.get(4 * index..4 * index + 4)
                .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
        };
        (word(1)? == MAGIC).then_some(())?;
        Some(Self {
            peb: word(2)?,
            leb: word(3)?,
            sequence: word(4)?,
            state_page: word(5)?,
            update: word(7)?,
        })
    }

    pub fn encode(&self) -> [u8; HEADER_SIZE] {
        let words = [
            0,
            MAGIC,
            self.peb,
            self.leb,
            self.sequence,
            self.state_page,
            HEADER_VERSION,
            self.update,
            0,
        ];
        let mut bytes = [0; HEADER_SIZE];
        for (chunk, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *chunk = word.to_le_bytes();
        }
        bytes
    }
}

/// The raw partition's pages: their data and their OOB, read without error correction.
pub trait Flash {
    type Error;
    fn read_page(&mut self, page: u32, data: &mut [u8]) -> Result<(), Self::Error>;
    fn read_oob(&mut self, page: u32, oob: &mut [u8]) -> Result<(), Self::Error>;
}

/// Programming pages, as the factory does on a new unit's erased flash.
pub trait FlashWrite: Flash {
    fn program_page(&mut self, page: u32, data: &[u8]) -> Result<(), Self::Error>;
    fn program_oob(&mut self, page: u32, oob: &[u8]) -> Result<(), Self::Error>;
}

/// Which PEB holds each LEB of the volume: the in-use block with the highest update count, or
/// a discarding one (a copy being moved) where there is no other.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Map {
    blocks: BTreeMap<u32, (BlockHeader, BlockState)>,
    max_sequence: u32,
}

impl Map {
    /// Reads every PEB's header and state.
    pub fn scan<F: Flash>(flash: &mut F, layout: Layout, volume: Volume) -> Result<Self, F::Error> {
        let mut map = Self::default();
        let mut data = vec![0; layout.page];
        let mut oob = vec![0; layout.oob];
        for peb in volume.usable() {
            let first = layout.first_page(peb);
            flash.read_page(first, &mut data)?;
            let Some(header) = BlockHeader::parse(&data) else { continue };
            if header.peb != peb
                || header.leb >= volume.lebs
                || header.state_page >= layout.pages_per_block
            {
                continue;
            }
            flash.read_oob(first + header.state_page, &mut oob)?;
            let state = BlockState::of(oob[layout.oob - STATE_SIZE..].try_into().unwrap());
            if matches!(state, BlockState::InUse | BlockState::Discarding | BlockState::Discarded) {
                map.max_sequence = map.max_sequence.max(header.sequence);
            }
            map.consider(header, state);
        }
        Ok(map)
    }

    fn consider(&mut self, header: BlockHeader, state: BlockState) {
        let rank = |state| match state {
            BlockState::InUse => 2,
            BlockState::Discarding => 1,
            _ => 0,
        };
        if rank(state) == 0 {
            return;
        }
        let better = match self.blocks.get(&header.leb) {
            None => true,
            Some((known, known_state)) => {
                (rank(state), header.update) > (rank(*known_state), known.update)
            }
        };
        if better {
            self.blocks.insert(header.leb, (header, state));
        }
    }

    /// The PEB holding `leb`.
    pub fn peb(&self, leb: u32) -> Option<u32> {
        self.block(leb).map(|header| header.peb)
    }

    /// The header of the active PEB holding `leb`.
    pub fn block(&self, leb: u32) -> Option<BlockHeader> {
        self.blocks.get(&leb).map(|(header, _)| *header)
    }

    /// Highest block sequence number seen across the volume's PEBs, or `0` if empty.
    pub fn max_sequence(&self) -> u32 {
        self.max_sequence
    }
}

/// Where the image I/O service keeps its images in NBA's volume, by its `NAND256-eMMC` flash
/// table: the image, its first LEB, its LEBs.
pub const NAND256_EMMC: [(ImageId, u32, u32); 9] = [
    (ImageId::BOOTLOADER, 0, 1),
    (ImageId::BOOTLOADER_ALT, 1, 1),
    (ImageId::HWINFO_ALT, 2, 1),
    (ImageId::HWINFO, 3, 1),
    (ImageId::SECURED_ALT, 4, 1),
    (ImageId::SECURED, 5, 1),
    (ImageId::AUDIO, 6, 4),
    (ImageId::EARLY, 10, 1),
    (ImageId::EARLY_ALT, 11, 1),
];

/// Where [`NAND256_EMMC`] places the image `id`: its first LEB and its LEBs.
pub fn place(id: ImageId) -> Option<(u32, u32)> {
    NAND256_EMMC.iter().find(|(known, _, _)| *known == id).map(|&(_, first, lebs)| (first, lebs))
}

/// The image `id` as NBA's volume holds it (see [`place`]), if it holds one: its header and its
/// bytes, cut to the size the header gives. `None` for no image, or one that isn't an FLI image
/// of that id.
pub fn read_image<F: Flash>(
    flash: &mut F,
    layout: Layout,
    map: &Map,
    id: ImageId,
) -> Result<Option<(Header, Vec<u8>)>, F::Error> {
    let Some((first, lebs)) = place(id) else { return Ok(None) };
    let mut image = Vec::new();
    for leb in first..first + lebs {
        let Some(peb) = map.peb(leb) else { break };
        image.extend(read_leb(flash, layout, peb)?);
        let Some(header) = Header::of(&image).filter(|header| header.kind == Kind::Fli) else {
            return Ok(None);
        };
        if image.len() >= header.size as usize {
            image.truncate(header.size as usize);
            return Ok((header.id == id).then_some((header, image)));
        }
    }
    Ok(None)
}

/// Reads the newer copy of an image pair (`standard` and `alternative`), or the only copy present.
pub fn read_pair<F: Flash>(
    flash: &mut F,
    layout: Layout,
    map: &Map,
    standard: ImageId,
    alternative: ImageId,
) -> Result<Option<(Header, Vec<u8>)>, F::Error> {
    let std_img = read_image(flash, layout, map, standard)?;
    let alt_img = read_image(flash, layout, map, alternative)?;
    Ok(match (std_img, alt_img) {
        (Some(a), Some(b)) => Some(if b.0.writes.newer_than(&a.0.writes) { b } else { a }),
        (one, other) => one.or(other),
    })
}

/// The data of the LEB in `peb`.
pub fn read_leb<F: Flash>(flash: &mut F, layout: Layout, peb: u32) -> Result<Vec<u8>, F::Error> {
    let mut data = vec![0; layout.leb_size()];
    let first = layout.first_page(peb) + HEADER_PAGES;
    for (index, page) in data.chunks_exact_mut(layout.page).enumerate() {
        flash.read_page(first + index as u32, page)?;
    }
    Ok(data)
}

/// Whether every page (data and OOB) of `peb` is erased (`0xFF`).
pub fn is_peb_erased<F: Flash>(flash: &mut F, layout: Layout, peb: u32) -> Result<bool, F::Error> {
    let mut data = vec![0u8; layout.page];
    let mut oob = vec![0u8; layout.oob];
    let first = layout.first_page(peb);
    for page in first..first + layout.pages_per_block {
        flash.read_page(page, &mut data)?;
        if !data.iter().all(|&b| b == 0xff) {
            return Ok(false);
        }
        flash.read_oob(page, &mut oob)?;
        if !oob.iter().all(|&b| b == 0xff) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Writes `data` (at most a LEB) as `header`'s LEB into its PEB, which must be erased: the
/// header, the data, and last the state `InUse`, which makes the block count.
pub fn write_leb<F: FlashWrite>(
    flash: &mut F,
    layout: Layout,
    header: BlockHeader,
    data: &[u8],
) -> Result<(), F::Error> {
    assert!(data.len() <= layout.leb_size(), "a LEB's data");
    assert_eq!(header.state_page, HEADER_PAGES, "the state is in the first data page's OOB");
    let first = layout.first_page(header.peb);
    let mut page = vec![0xff; layout.page];
    page[..HEADER_SIZE].copy_from_slice(&header.encode());
    flash.program_page(first, &page)?;
    for (index, chunk) in data.chunks(layout.page).enumerate() {
        page.fill(0xff);
        page[..chunk.len()].copy_from_slice(chunk);
        flash.program_page(first + HEADER_PAGES + index as u32, &page)?;
    }
    program_state(flash, layout, header, BlockState::InUse)
}

/// Marks `header`'s PEB as [`BlockState::Discarded`] in its state page's OOB so NBA stops mapping
/// it and can reclaim it.
pub fn discard_peb<F: FlashWrite>(
    flash: &mut F,
    layout: Layout,
    header: BlockHeader,
) -> Result<(), F::Error> {
    program_state(flash, layout, header, BlockState::Discarded)
}

fn program_state<F: FlashWrite>(
    flash: &mut F,
    layout: Layout,
    header: BlockHeader,
    state: BlockState,
) -> Result<(), F::Error> {
    debug_assert!(header.state_page < layout.pages_per_block, "state page outside PEB");
    debug_assert!(layout.oob >= STATE_SIZE, "OOB smaller than block state code");
    let mut oob = vec![0xff; layout.oob];
    oob[layout.oob - STATE_SIZE..].copy_from_slice(&state.code());
    flash.program_oob(layout.first_page(header.peb) + header.state_page, &oob)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Flash in memory, erased.
    pub(crate) struct Memory {
        pub layout: Layout,
        pub data: Vec<u8>,
        pub oob: Vec<u8>,
    }

    impl Memory {
        pub(crate) fn erased(layout: Layout, blocks: u32) -> Self {
            let pages = (blocks * layout.pages_per_block) as usize;
            Self {
                layout,
                data: vec![0xff; pages * layout.page],
                oob: vec![0xff; pages * layout.oob],
            }
        }
    }

    impl Flash for Memory {
        type Error = ();
        fn read_page(&mut self, page: u32, data: &mut [u8]) -> Result<(), ()> {
            let at = page as usize * self.layout.page;
            data.copy_from_slice(self.data.get(at..at + data.len()).ok_or(())?);
            Ok(())
        }
        fn read_oob(&mut self, page: u32, oob: &mut [u8]) -> Result<(), ()> {
            let at = page as usize * self.layout.oob;
            oob.copy_from_slice(self.oob.get(at..at + oob.len()).ok_or(())?);
            Ok(())
        }
    }

    impl FlashWrite for Memory {
        fn program_page(&mut self, page: u32, data: &[u8]) -> Result<(), ()> {
            let at = page as usize * self.layout.page;
            for (cell, byte) in self.data[at..at + data.len()].iter_mut().zip(data) {
                *cell &= byte;
            }
            Ok(())
        }
        fn program_oob(&mut self, page: u32, oob: &[u8]) -> Result<(), ()> {
            let at = page as usize * self.layout.oob;
            for (cell, byte) in self.oob[at..at + oob.len()].iter_mut().zip(oob) {
                *cell &= byte;
            }
            Ok(())
        }
    }

    pub(crate) fn header(peb: u32, leb: u32, update: u32) -> BlockHeader {
        BlockHeader { peb, leb, sequence: 1, state_page: HEADER_PAGES, update }
    }

    #[test]
    fn a_header_reads_as_the_daemon_wrote_it() {
        // PEB 16 of a unit after its first boot: the hardware info in LEB 3.
        let mut page = [0xffu8; 64];
        let words = [0, MAGIC, 0x10, 3, 1, 2, 1, 1, 0];
        for (chunk, word) in page.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *chunk = word.to_le_bytes();
        }
        let header = BlockHeader::parse(&page).unwrap();
        assert_eq!(header, BlockHeader { peb: 16, leb: 3, sequence: 1, state_page: 2, update: 1 });
        assert_eq!(&header.encode()[..], &page[..HEADER_SIZE]);
        assert_eq!(BlockHeader::parse(&[0xff; 64]), None, "erased");
    }

    #[test]
    fn states_read_through_flipped_bits() {
        for state in BlockState::ALL {
            let code = state.code();
            assert_eq!(BlockState::of(&code), state);
            let mut flipped = code;
            flipped[3] ^= 0x10;
            assert_eq!(BlockState::of(&flipped), state);
        }
        assert_eq!(BlockState::InUse.code()[6..], [0, 0]);
    }

    #[test]
    fn written_lebs_map_and_read_back() {
        let layout = Layout { page: 64, oob: 16, pages_per_block: 8 };
        let volume = Volume { first_peb: 1, pebs: 7, reserved: 1, lebs: 4 };
        let mut flash = Memory::erased(layout, 8);
        let old: Vec<u8> = (0..200u32).map(|i| i as u8).collect();
        write_leb(&mut flash, layout, header(2, 1, 1), &old).unwrap();
        write_leb(&mut flash, layout, BlockHeader { sequence: 3, ..header(5, 1, 2) }, &old[..10])
            .unwrap();
        write_leb(&mut flash, layout, header(3, 0, 1), b"zero").unwrap();
        // Outside the volume, and a header naming another PEB: ignored.
        write_leb(&mut flash, layout, header(1, 2, 1), b"x").unwrap();
        write_leb(&mut flash, layout, header(4, 3, 1), b"y").unwrap();
        let peb_word = 4 * layout.pages_per_block as usize * layout.page + 8;
        flash.data[peb_word] = 6;

        let map = Map::scan(&mut flash, layout, volume).unwrap();
        assert_eq!(map.peb(1), Some(5), "the newer copy");
        assert_eq!(map.peb(0), Some(3));
        assert_eq!(map.peb(2), None);
        assert_eq!(map.peb(3), None);
        let leb = read_leb(&mut flash, layout, 5).unwrap();
        assert_eq!(leb.len(), layout.leb_size());
        assert_eq!(&leb[..10], &old[..10]);
        assert!(leb[10..].iter().all(|&b| b == 0xff));

        // A copy discarded: the older one counts again.
        let active = map.block(1).unwrap();
        assert_eq!((active.peb, active.update), (5, 2));
        discard_peb(&mut flash, layout, active).unwrap();
        let after_discard = Map::scan(&mut flash, layout, volume).unwrap();
        assert_eq!(after_discard.peb(1), Some(2));
        assert_eq!(after_discard.max_sequence(), 3);

        // Bad blocks do not pollute max_sequence, and is_peb_erased checks both data and OOB.
        assert!(is_peb_erased(&mut flash, layout, 6).unwrap());
        assert!(!is_peb_erased(&mut flash, layout, 2).unwrap());
        write_leb(
            &mut flash,
            layout,
            BlockHeader { peb: 6, leb: 2, sequence: u32::MAX, state_page: HEADER_PAGES, update: 1 },
            b"bad",
        )
        .unwrap();
        let bad_oob = (6 * layout.pages_per_block + HEADER_PAGES) as usize * layout.oob;
        flash.oob[bad_oob + layout.oob - 8..bad_oob + layout.oob]
            .copy_from_slice(&BlockState::Bad.code());
        assert_eq!(Map::scan(&mut flash, layout, volume).unwrap().max_sequence(), 3);
        assert!(!is_peb_erased(&mut flash, layout, 6).unwrap());
    }
}
