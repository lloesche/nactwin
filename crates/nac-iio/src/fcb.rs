//! The i.MX6 NAND boot control blocks on the raw partition: the Firmware Configuration Block
//! (FCB) in PEBs `0..4` and the Discovered Bad Block Table (DBBT) in PEBs `4..8`.
//!
//! The SoC's boot ROM and the firmware's image I/O boot-record library read page 0 of these
//! blocks in raw mode (without BCH error correction) before NBA's volume starts at PEB 8.
//!
//! An FCB page holds:
//!
//! - 12 zero bytes;
//! - a 512-byte FCB area containing the 220-byte configuration structure (padded with zeros),
//!   starting with its bitwise-inverted byte sum, fingerprint `"FCB "` (`0x20424346`), version
//!   `0x01000000`, NAND timing and BCH geometry, bootloader starting pages, and DBBT search
//!   area start;
//! - 512 bytes of Hamming(13,8) parity (one 5-bit parity byte for each byte of the 512-byte FCB
//!   area);
//! - zeros to the end of the page.
//!
//! A DBBT page starts with a 20-byte header: checksum (0 for an empty table), fingerprint
//! `"DBBT"` (`0x54424244`), version `0x01000000`, reserved word 0, and bad-block page count 0.

use alloc::vec;
use alloc::vec::Vec;

use crate::nba::{FlashWrite, Layout};

/// `"FCB "` (`0x20424346`).
pub const FCB_FINGERPRINT: u32 = 0x2042_4346;
/// `"DBBT"` (`0x54424244`).
pub const DBBT_FINGERPRINT: u32 = 0x5442_4244;
/// Boot control block structure version (`1.0.0.0`).
pub const VERSION: u32 = 0x0100_0000;

/// Number of redundant search-area blocks for each boot structure (FCB in `0..4`, DBBT in `4..8`).
pub const SEARCH_BLOCKS: u32 = 4;
/// PEB range holding the FCB copies.
pub const FCB_PEBS: core::ops::Range<u32> = 0..SEARCH_BLOCKS;
/// PEB range holding the DBBT copies.
pub const DBBT_PEBS: core::ops::Range<u32> = SEARCH_BLOCKS..2 * SEARCH_BLOCKS;

/// Leading zero bytes before the FCB structure on page 0.
const FCB_OFFSET: usize = 12;
/// Size of the Hamming-protected FCB area in bytes.
const FCB_AREA_SIZE: usize = 512;
/// Size of the populated FCB structure within the 512-byte area (bytes covered by the checksum).
const FCB_STRUCT_SIZE: usize = 220;
/// Offset of the 512-byte Hamming(13,8) parity table on page 0.
const PARITY_OFFSET: usize = FCB_OFFSET + FCB_AREA_SIZE;
/// Minimum page size needed for an FCB page.
const MIN_FCB_PAGE: usize = PARITY_OFFSET + FCB_AREA_SIZE;

/// Standard i.MX6 GPMI Hamming(13,8) parity bitmasks for NP0..NP4.
const HAMMING_MASKS: [u8; 5] = [0x6c, 0xb6, 0xe3, 0x99, 0x5f];

/// Default NAND timing parameters used by the firmware's boot-record library:
/// data setup (80), data hold (60), address setup (25), data sample (6).
const UNIT_TIMING: [u8; 4] = [80, 60, 25, 6];
/// ECC chunk size in bytes on the unit's NAND.
const ECC_CHUNK_SIZE: u32 = 512;
/// Galois field width in bits (GF13).
const GF_BITS: u32 = 13;
/// Metadata bytes reserved per page by the unit's GPMI configuration.
const METADATA_BYTES: u32 = 1;

/// Encodes the 512-byte FCB area for `layout` (for [`Layout::UNIT`]: 4 KiB + 224 B pages, 64
/// pages per block, 16-bit GF13 BCH over eight 512-byte chunks with 1 metadata byte, DBBT
/// starting at PEB 4, and bootloader starting pages pointing at PEB 8, where NBA begins).
pub fn encode_fcb_area(layout: Layout) -> [u8; FCB_AREA_SIZE] {
    let page = u32::try_from(layout.page).expect("NAND page size fits in u32");
    let oob = u32::try_from(layout.oob).expect("NAND OOB size fits in u32");
    assert!(
        page >= ECC_CHUNK_SIZE && page.is_multiple_of(ECC_CHUNK_SIZE) && oob > METADATA_BYTES,
        "unsupported NAND page/OOB geometry ({page}+{oob})"
    );
    let chunks = page / ECC_CHUNK_SIZE;
    // Maximum even BCH strength that fits the OOB area after metadata.
    let ecc_strength = (((oob - METADATA_BYTES) * 8) / (GF_BITS * chunks)) & !1;
    assert!(ecc_strength > 0, "NAND OOB too small for BCH ECC ({page}+{oob})");
    let ecc_type = ecc_strength / 2;
    let bbm_bit = ((page - METADATA_BYTES) * 8)
        .checked_sub(ecc_strength * GF_BITS * (chunks - 1))
        .expect("NAND BCH geometry overflows page data");
    let first_nba_page = layout.first_page(DBBT_PEBS.end);

    let mut area = [0u8; FCB_AREA_SIZE];
    put_u32(&mut area, 0x04, FCB_FINGERPRINT);
    put_u32(&mut area, 0x08, VERSION);
    area[0x0c..0x10].copy_from_slice(&UNIT_TIMING);
    put_u32(&mut area, 0x14, page);
    put_u32(&mut area, 0x18, page + oob);
    put_u32(&mut area, 0x1c, layout.pages_per_block);
    put_u32(&mut area, 0x2c, ecc_type);
    put_u32(&mut area, 0x30, ECC_CHUNK_SIZE);
    put_u32(&mut area, 0x34, ECC_CHUNK_SIZE);
    put_u32(&mut area, 0x38, ecc_type);
    put_u32(&mut area, 0x3c, METADATA_BYTES);
    put_u32(&mut area, 0x40, chunks - 1);
    put_u32(&mut area, 0x68, first_nba_page);
    put_u32(&mut area, 0x6c, first_nba_page);
    put_u32(&mut area, 0x70, 0);
    put_u32(&mut area, 0x74, 0);
    put_u32(&mut area, 0x78, layout.first_page(DBBT_PEBS.start));
    put_u32(&mut area, 0x7c, bbm_bit >> 3);
    put_u32(&mut area, 0x80, bbm_bit & 7);
    put_u32(&mut area, 0x84, page);
    put_u32(&mut area, 0x88, 0); // GF13 BCH

    let checksum = fcb_checksum(&area[..FCB_STRUCT_SIZE]);
    put_u32(&mut area, 0x00, checksum);
    area
}

/// Encodes a full raw page 0 for `layout`'s FCB: 12 zero bytes, the 512-byte FCB area, 512 bytes
/// of Hamming(13,8) parity, and zeros to `layout.page`.
pub fn encode_fcb_page(layout: Layout) -> Vec<u8> {
    assert!(layout.page >= MIN_FCB_PAGE, "page too small for an FCB");
    let area = encode_fcb_area(layout);
    let mut page = vec![0u8; layout.page];
    page[FCB_OFFSET..FCB_OFFSET + FCB_AREA_SIZE].copy_from_slice(&area);
    for (dst, &byte) in page[PARITY_OFFSET..PARITY_OFFSET + FCB_AREA_SIZE].iter_mut().zip(&area) {
        *dst = hamming_13_8(byte);
    }
    page
}

/// Encodes a raw page 0 for an empty DBBT (no bad blocks).
pub fn encode_empty_dbbt_page(page_size: usize) -> Vec<u8> {
    assert!(page_size >= 20, "page too small for a DBBT");
    let mut page = vec![0u8; page_size];
    put_u32(&mut page, 0x00, 0);
    put_u32(&mut page, 0x04, DBBT_FINGERPRINT);
    put_u32(&mut page, 0x08, VERSION);
    put_u32(&mut page, 0x0c, 0);
    put_u32(&mut page, 0x10, 0);
    page
}

/// Computes the 5-bit i.MX6 Hamming(13,8) parity byte for one data byte.
pub fn hamming_13_8(byte: u8) -> u8 {
    let mut parity = 0u8;
    for (bit, mask) in HAMMING_MASKS.into_iter().enumerate() {
        parity |= (((byte & mask).count_ones() as u8) & 1) << bit;
    }
    parity
}

/// Checks whether `page` holds a valid Hamming(13,8)-protected FCB, returning the bootloader
/// PEBs `(firmware1_peb, firmware2_peb)` if valid.
pub fn verify_fcb_page(page: &[u8], pages_per_block: u32) -> Option<(u32, u32)> {
    if page.len() < MIN_FCB_PAGE || pages_per_block == 0 {
        return None;
    }
    let area = &page[FCB_OFFSET..FCB_OFFSET + FCB_AREA_SIZE];
    let parity = &page[PARITY_OFFSET..PARITY_OFFSET + FCB_AREA_SIZE];
    if u32_at(area, 0x04) != FCB_FINGERPRINT || u32_at(area, 0x08) != VERSION {
        return None;
    }
    if u32_at(area, 0x00) != fcb_checksum(&area[..FCB_STRUCT_SIZE]) {
        return None;
    }
    for (&byte, &got) in area.iter().zip(parity) {
        if hamming_13_8(byte) != got {
            return None;
        }
    }
    Some((u32_at(area, 0x68) / pages_per_block, u32_at(area, 0x6c) / pages_per_block))
}

/// Checks whether `page` holds a valid DBBT header.
pub fn verify_dbbt_page(page: &[u8]) -> bool {
    page.len() >= 20 && u32_at(page, 0x04) == DBBT_FINGERPRINT && u32_at(page, 0x08) == VERSION
}

/// Writes `page_data` to page 0 of each PEB in `pebs`. Every block in `pebs` must be erased.
pub fn write_copies<F: FlashWrite>(
    flash: &mut F,
    layout: Layout,
    pebs: core::ops::Range<u32>,
    page_data: &[u8],
) -> Result<(), F::Error> {
    assert_eq!(page_data.len(), layout.page);
    for peb in pebs {
        flash.program_page(layout.first_page(peb), page_data)?;
    }
    Ok(())
}

fn fcb_checksum(struct_bytes: &[u8]) -> u32 {
    let sum = struct_bytes[4..].iter().fold(0u32, |acc, &b| acc.wrapping_add(u32::from(b)));
    !sum
}

fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn u32_at(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nba::{Flash, is_peb_erased, tests::Memory};

    #[test]
    fn unit_fcb_geometry_and_checksum_verify() {
        let area = encode_fcb_area(Layout::UNIT);
        assert_eq!(u32_at(&area, 0x14), 4096);
        assert_eq!(u32_at(&area, 0x18), 4320);
        assert_eq!(u32_at(&area, 0x1c), 64);
        assert_eq!(u32_at(&area, 0x2c), 8);
        assert_eq!(u32_at(&area, 0x38), 8);
        assert_eq!(u32_at(&area, 0x3c), 1);
        assert_eq!(u32_at(&area, 0x40), 7);
        assert_eq!(u32_at(&area, 0x78), 256);
        assert_eq!(u32_at(&area, 0x7c), 3913);
        assert_eq!(u32_at(&area, 0x80), 0);
        assert_eq!(u32_at(&area, 0x84), 4096);

        let page = encode_fcb_page(Layout::UNIT);
        assert_eq!(&page[..FCB_OFFSET], &[0u8; FCB_OFFSET]);
        assert_eq!(verify_fcb_page(&page, Layout::UNIT.pages_per_block), Some((8, 8)));

        // A single flipped data bit or parity bit invalidates the FCB.
        let mut flipped_data = page.clone();
        flipped_data[FCB_OFFSET + 0x14] ^= 0x04;
        assert_eq!(verify_fcb_page(&flipped_data, Layout::UNIT.pages_per_block), None);

        let mut flipped_parity = page.clone();
        flipped_parity[PARITY_OFFSET + 0x14] ^= 0x01;
        assert_eq!(verify_fcb_page(&flipped_parity, Layout::UNIT.pages_per_block), None);
    }

    #[test]
    fn hamming_single_bit_syndromes_are_nonzero_and_distinct() {
        // Every single-bit flip in the 8 data bits produces a distinct syndrome of weight >= 2.
        let mut syndromes = Vec::new();
        for bit in 0..8u8 {
            let syn = hamming_13_8(0) ^ hamming_13_8(1 << bit);
            assert!(syn.count_ones() >= 2, "bit {bit} syndrome {syn:#04x}");
            assert!(!syndromes.contains(&syn), "duplicate syndrome {syn:#04x}");
            syndromes.push(syn);
        }
        assert_eq!(hamming_13_8(0x00), 0x00);
        assert_eq!(hamming_13_8(0xff), 0x06);
    }

    #[test]
    fn boot_records_write_and_verify_across_search_blocks() {
        let layout = Layout::UNIT;
        let mut flash = Memory::erased(layout, 8);
        for peb in 0..8 {
            assert!(is_peb_erased(&mut flash, layout, peb).unwrap());
        }
        let fcb_page = encode_fcb_page(layout);
        let dbbt_page = encode_empty_dbbt_page(layout.page);
        write_copies(&mut flash, layout, FCB_PEBS, &fcb_page).unwrap();
        write_copies(&mut flash, layout, DBBT_PEBS, &dbbt_page).unwrap();

        let mut buf = vec![0u8; layout.page];
        for peb in FCB_PEBS {
            assert!(!is_peb_erased(&mut flash, layout, peb).unwrap());
            flash.read_page(layout.first_page(peb), &mut buf).unwrap();
            assert_eq!(verify_fcb_page(&buf, layout.pages_per_block), Some((8, 8)));
        }
        for peb in DBBT_PEBS {
            assert!(!is_peb_erased(&mut flash, layout, peb).unwrap());
            flash.read_page(layout.first_page(peb), &mut buf).unwrap();
            assert!(verify_dbbt_page(&buf));
        }
    }
}
