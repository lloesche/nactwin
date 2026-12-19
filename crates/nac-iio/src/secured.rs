//! The persistence's secured data container: the image the factory and vehicle coding write
//! (id [`ImageId::SECURED`]), carrying vehicle variant and calibration keys.
//!
//! Readers ask the persistence for resource ids `0x0100xxxx` (or by their names in the resource
//! table), whose lower half is the key. Keys in `0x0100..=0x0FFF` are stored directly in the
//! container's key directory; keys in `0x1000..=0xFFFE` are grouped under their upper byte
//! (`key >> 8`) as an entry in the directory, with each object tagged by its lower byte
//! (`key & 0xFF`).
//!
//! Container layout (the FLI image's data, with FLI version `[1, 0, 0, 0]`):
//!
//! - 16-byte header: magic `LILI` (`0x494C494C`), update counter (`1` initially), byte offset
//!   from the start of the FLI image to the last byte of key data (inclusive; `3151` when
//!   empty), and a zero word;
//! - 256 directory slots of 12 bytes each (3072 bytes): key or group id (`u16`), data
//!   [`crc16`] (`u16`), byte offset from the start of the FLI image (`u32`, `0xFFFFFFFF` when
//!   unused), and byte length (`u32`);
//! - concatenated key data starting at FLI offset `3152` (container offset `3088`), padded with
//!   zeros at the end to a multiple of 4 bytes.
//!
//! Each group entry's value starts with a 4-byte format word (`0x01000000`), followed by
//! consecutive object records: marker byte `0x5B` (`'['`), XOR checksum of the value bytes,
//! object id (`u16`), value length (`u16`), and the value bytes.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;

use crate::crc16::crc16;
use crate::image::{self, HEADER_SIZE, ImageId, Writes};
use crate::nba::Layout;

/// `LILI`.
pub const MAGIC: u32 = 0x494c_494c;
/// FLI image version required by the secured persistence service.
pub const FLI_VERSION: [u8; 4] = [1, 0, 0, 0];
/// Initial container counter when freshly provisioned.
const INITIAL_VERSION: u32 = 1;
/// Size of the container header in bytes.
const CONTAINER_HEADER_SIZE: usize = 16;
/// Number of directory slots in the container.
pub const SLOTS: usize = 256;
/// Size of each directory slot in bytes.
const SLOT_SIZE: usize = 12;
/// Container offset where key values begin (`16 + 256 * 12 = 3088`).
const DATA_START: usize = CONTAINER_HEADER_SIZE + SLOTS * SLOT_SIZE;
/// Directory offset value marking an unused slot.
const UNUSED_OFFSET: u32 = 0xffff_ffff;
/// Maximum container size fitting in a single unit NBA LEB (less the 64-byte FLI header).
const MAX_CONTAINER_SIZE: usize = Layout::UNIT.leb_size() - HEADER_SIZE;

/// First standalone key id.
const STANDALONE_START: u16 = 0x0100;
/// Last standalone key id.
const STANDALONE_END: u16 = 0x0fff;
/// First grouped key id.
const GROUPED_START: u16 = 0x1000;
/// Last grouped key id.
const GROUPED_END: u16 = 0xfffe;

/// Group buffer format header word.
const GROUP_VERSION: u32 = 0x0100_0000;
/// Leading marker byte of each object record inside a group buffer (`'['`).
const OBJECT_MARKER: u8 = b'[';
/// Size of each object header inside a group buffer.
const OBJECT_HEADER_SIZE: usize = 6;
/// Maximum encoded size of a single group buffer.
const MAX_GROUP_SIZE: usize = 0xf000;

/// The secured keys the emulator's factory provisions, with their persistence resource names.
pub mod key {
    /// `ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000`, 1 byte: vehicle brand (`0` Peugeot / Pixel,
    /// `1` Citroën / Essentiel, `2` DS / Hypnose, `3` Toyota, `4` Opel / GM, `5` Vauxhall / GM).
    pub const BRAND_CFG: u16 = 0x88a0;
    /// `ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000`, 1 byte: whether a second display is fitted.
    pub const SECOND_DISPLAY: u16 = 0x9080;
    /// `ERG_OVIP_DAT_DG_LUMINOSITY_DAYLIGHT`, 1 byte: daylight display luminance index (`0..=15`).
    pub const LUMINOSITY_DAYLIGHT: u16 = 0xb680;
    /// `ERG_OVIP_DAT_DG_LUM_OFFSET_DARKNESS`, 1 byte: 4-biased darkness luminance offset
    /// (effective offset is `value - 4`, so `4` is zero).
    pub const LUM_OFFSET_DARKNESS: u16 = 0xb681;
    /// `ERG_OVIP_DAT_DG_LUM_OFFSET_DAYLIGHT`, 1 byte: 4-biased daylight luminance offset
    /// (effective offset is `value - 4`, so `4` is zero).
    pub const LUM_OFFSET_DAYLIGHT: u16 = 0xb682;
}

/// A secured persistence container's keys, ordered by key id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Secured {
    entries: BTreeMap<u16, Vec<u8>>,
}

impl Secured {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a standalone (`0x0100..=0x0FFF`) or grouped (`0x1000..=0xFFFE`) key. A key can be
    /// stored only once, values must be non-empty, and grouped values cannot exceed `u16::MAX`
    /// bytes.
    pub fn with(mut self, key: u16, value: &[u8]) -> Self {
        assert!(is_valid_key(key), "key {key:#06x} outside standalone/grouped ranges");
        assert!(!self.entries.contains_key(&key), "key {key:#06x} twice");
        assert!(!value.is_empty(), "key {key:#06x} value must be non-empty");
        if key >= GROUPED_START {
            assert!(
                value.len() <= u16::MAX as usize,
                "grouped key {key:#06x} length {}",
                value.len()
            );
        }
        self.entries.insert(key, value.to_vec());
        self
    }

    pub fn get(&self, key: u16) -> Option<&[u8]> {
        self.entries.get(&key).map(Vec::as_slice)
    }

    /// Encodes the container body (the FLI image's data), 4-byte aligned.
    pub fn container(&self) -> Vec<u8> {
        let slots = self.directory_entries();
        assert!(slots.len() <= SLOTS, "too many secured directory entries ({})", slots.len());

        let mut data = vec![0u8; DATA_START];
        // Initialize every directory slot as unused.
        for slot in 0..SLOTS {
            let at = CONTAINER_HEADER_SIZE + slot * SLOT_SIZE;
            data[at + 4..at + 8].copy_from_slice(&UNUSED_OFFSET.to_le_bytes());
        }

        for (slot, (dir_id, payload)) in slots.into_iter().enumerate() {
            assert!(
                data.len().saturating_add(payload.len()) <= MAX_CONTAINER_SIZE,
                "secured container exceeds one LEB"
            );
            let fli_offset = (HEADER_SIZE + data.len()) as u32;
            let at = CONTAINER_HEADER_SIZE + slot * SLOT_SIZE;
            data[at..at + 2].copy_from_slice(&dir_id.to_le_bytes());
            data[at + 2..at + 4].copy_from_slice(&crc16(&payload).to_le_bytes());
            data[at + 4..at + 8].copy_from_slice(&fli_offset.to_le_bytes());
            data[at + 8..at + 12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
            data.extend_from_slice(&payload);
        }

        let last_used = (HEADER_SIZE + data.len() - 1) as u32;
        let aligned_len = data.len().next_multiple_of(4);
        assert!(aligned_len <= MAX_CONTAINER_SIZE, "secured container exceeds one LEB");
        data[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        data[4..8].copy_from_slice(&INITIAL_VERSION.to_le_bytes());
        data[8..12].copy_from_slice(&last_used.to_le_bytes());
        data.resize(aligned_len, 0);
        data
    }

    /// Encodes the container as an FLI image (`ImageId::SECURED`, version `[1, 0, 0, 0]`).
    pub fn image(&self, writes: Writes) -> Vec<u8> {
        image::fli(ImageId::SECURED, FLI_VERSION, writes, &self.container())
    }

    /// Parses a secured container body, checking magic, bounds, directory CRC16s, and group
    /// object checksums as the firmware's parser does.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < DATA_START {
            return None;
        }
        if u32_at(data, 0) != MAGIC {
            return None;
        }
        let last_used = u32_at(data, 8) as usize;
        if last_used < HEADER_SIZE + DATA_START - 1 {
            return None;
        }
        let used_end = last_used.checked_add(1)?.checked_sub(HEADER_SIZE)?;
        if used_end > data.len() {
            return None;
        }

        let mut secured = Self::new();
        let mut seen_dir_ids = BTreeSet::new();
        for slot in 0..SLOTS {
            let at = CONTAINER_HEADER_SIZE + slot * SLOT_SIZE;
            let fli_offset = u32_at(data, at + 4);
            if fli_offset == UNUSED_OFFSET {
                continue;
            }
            let dir_id = u16_at(data, at);
            if !seen_dir_ids.insert(dir_id) {
                return None;
            }
            let expected_crc = u16_at(data, at + 2);
            let len = u32_at(data, at + 8) as usize;
            let start = (fli_offset as usize).checked_sub(HEADER_SIZE)?;
            if start < DATA_START {
                return None;
            }
            let end = start.checked_add(len)?;
            if end > used_end {
                return None;
            }
            let payload = &data[start..end];
            if crc16(payload) != expected_crc {
                return None;
            }
            if (STANDALONE_START..=STANDALONE_END).contains(&dir_id) {
                secured.entries.insert(dir_id, payload.to_vec());
            } else if ((GROUPED_START >> 8)..=(GROUPED_END >> 8)).contains(&dir_id) {
                parse_group(dir_id, payload, &mut secured.entries)?;
            } else {
                return None;
            }
        }
        Some(secured)
    }

    /// Collapses standalone keys and grouped keys into `(directory_id, encoded_bytes)` pairs
    /// ordered by directory id (groups `0x0010..=0x00FF` first, standalone `0x0100..=0x0FFF` next).
    fn directory_entries(&self) -> Vec<(u16, Vec<u8>)> {
        let mut groups: BTreeMap<u16, Vec<(u8, &[u8])>> = BTreeMap::new();
        let mut standalone = Vec::new();
        for (&key, value) in &self.entries {
            if key >= GROUPED_START {
                groups.entry(key >> 8).or_default().push(((key & 0xff) as u8, value.as_slice()));
            } else {
                standalone.push((key, value.clone()));
            }
        }
        let mut out: Vec<_> =
            groups.into_iter().map(|(id, members)| (id, encode_group(&members))).collect();
        out.extend(standalone);
        out
    }
}

fn is_valid_key(key: u16) -> bool {
    (STANDALONE_START..=STANDALONE_END).contains(&key)
        || (GROUPED_START..=GROUPED_END).contains(&key)
}

fn xor_checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc ^ b)
}

fn encode_group(members: &[(u8, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&GROUP_VERSION.to_le_bytes());
    for &(object_id, value) in members {
        buf.push(OBJECT_MARKER);
        buf.push(xor_checksum(value));
        buf.extend_from_slice(&u16::from(object_id).to_le_bytes());
        buf.extend_from_slice(&(value.len() as u16).to_le_bytes());
        buf.extend_from_slice(value);
    }
    assert!(buf.len() <= MAX_GROUP_SIZE, "secured group exceeds maximum size");
    buf
}

fn parse_group(group_id: u16, mut data: &[u8], out: &mut BTreeMap<u16, Vec<u8>>) -> Option<()> {
    if data.len() < 4 || u32_at(data, 0) != GROUP_VERSION {
        return None;
    }
    data = &data[4..];
    while !data.is_empty() {
        if data.len() < OBJECT_HEADER_SIZE || data[0] != OBJECT_MARKER {
            return None;
        }
        let checksum = data[1];
        let object_id = u16_at(data, 2);
        if object_id > u16::from(u8::MAX) {
            return None;
        }
        let len = u16_at(data, 4) as usize;
        let value = data.get(OBJECT_HEADER_SIZE..OBJECT_HEADER_SIZE + len)?;
        if xor_checksum(value) != checksum {
            return None;
        }
        let full_key = (group_id << 8) | object_id;
        if full_key == u16::MAX || out.insert(full_key, value.to_vec()).is_some() {
            return None;
        }
        data = &data[OBJECT_HEADER_SIZE + len..];
    }
    Some(())
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{Header, Kind};

    #[test]
    fn empty_container_has_valid_header_and_unused_slots() {
        let empty = Secured::new();
        let data = empty.container();
        assert_eq!(data.len(), DATA_START);
        assert_eq!(u32_at(&data, 0), MAGIC);
        assert_eq!(u32_at(&data, 4), INITIAL_VERSION);
        assert_eq!(u32_at(&data, 8), (HEADER_SIZE + DATA_START - 1) as u32);
        assert_eq!(u32_at(&data, 12), 0);
        for slot in 0..SLOTS {
            assert_eq!(u32_at(&data, CONTAINER_HEADER_SIZE + slot * SLOT_SIZE + 4), UNUSED_OFFSET);
        }
        assert_eq!(Secured::parse(&data), Some(empty));
    }

    #[test]
    fn grouped_and_standalone_keys_round_trip() {
        let secured = Secured::new()
            .with(key::BRAND_CFG, &[0x01])
            .with(key::LUMINOSITY_DAYLIGHT, &[0x08])
            .with(key::LUM_OFFSET_DARKNESS, &[0x04])
            .with(key::LUM_OFFSET_DAYLIGHT, &[0x04])
            .with(0xb690, &[0x11, 0x22, 0x33, 0x44])
            .with(key::SECOND_DISPLAY, &[0x00])
            .with(0x0123, b"raw");

        let data = secured.container();
        assert_eq!(data.len() % 4, 0);
        assert_eq!(Secured::parse(&data), Some(secured.clone()));

        // Group 0x0088 holds only BRAND_CFG (object 0xA0, value [0x01]):
        // 4-byte version + 6-byte header + 1-byte data = 11 bytes.
        assert_eq!(u16_at(&data, CONTAINER_HEADER_SIZE), 0x0088);
        assert_eq!(u32_at(&data, CONTAINER_HEADER_SIZE + 4), (HEADER_SIZE + DATA_START) as u32);
        assert_eq!(u32_at(&data, CONTAINER_HEADER_SIZE + 8), 11);
        assert_eq!(
            &data[DATA_START..DATA_START + 11],
            &[0x00, 0x00, 0x00, 0x01, b'[', 0x01, 0xa0, 0x00, 0x01, 0x00, 0x01]
        );

        let image = secured.image(Writes::FIRST);
        let header = Header::of(&image).unwrap();
        assert_eq!(
            (header.id, header.kind, header.writes),
            (ImageId::SECURED, Kind::Fli, Writes::FIRST)
        );
        assert_eq!(&image[28..32], &FLI_VERSION);
        assert_eq!(image.len() % 4, 0);
        assert_eq!(Secured::parse(&image[HEADER_SIZE..]), Some(secured));
    }

    #[test]
    fn corrupt_magic_crc_or_group_checksum_is_rejected() {
        let base = Secured::new().with(key::BRAND_CFG, &[0x01]).container();

        let mut bad_magic = base.clone();
        bad_magic[0] ^= 1;
        assert_eq!(Secured::parse(&bad_magic), None);

        let mut bad_crc = base.clone();
        bad_crc[CONTAINER_HEADER_SIZE + 2] ^= 1;
        assert_eq!(Secured::parse(&bad_crc), None);

        // Corrupt the group object XOR byte and recompute the directory CRC so only the XOR fails.
        let mut bad_xor = base.clone();
        bad_xor[DATA_START + 5] ^= 0xff;
        let len = u32_at(&bad_xor, CONTAINER_HEADER_SIZE + 8) as usize;
        let crc = crc16(&bad_xor[DATA_START..DATA_START + len]);
        bad_xor[CONTAINER_HEADER_SIZE + 2..CONTAINER_HEADER_SIZE + 4]
            .copy_from_slice(&crc.to_le_bytes());
        assert_eq!(Secured::parse(&bad_xor), None);

        let mut bad_last_used = base.clone();
        bad_last_used[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Secured::parse(&bad_last_used), None);

        // Duplicate group directory slot pointing to a valid empty group is rejected.
        let mut dup_group = base;
        let slot1 = CONTAINER_HEADER_SIZE + SLOT_SIZE;
        let empty_group = GROUP_VERSION.to_le_bytes();
        let fli_offset = (HEADER_SIZE + dup_group.len()) as u32;
        dup_group[slot1..slot1 + 2].copy_from_slice(&0x0088u16.to_le_bytes());
        dup_group[slot1 + 2..slot1 + 4].copy_from_slice(&crc16(&empty_group).to_le_bytes());
        dup_group[slot1 + 4..slot1 + 8].copy_from_slice(&fli_offset.to_le_bytes());
        dup_group[slot1 + 8..slot1 + 12].copy_from_slice(&(empty_group.len() as u32).to_le_bytes());
        dup_group.extend_from_slice(&empty_group);
        let new_last = (HEADER_SIZE + dup_group.len() - 1) as u32;
        dup_group[8..12].copy_from_slice(&new_last.to_le_bytes());
        assert_eq!(Secured::parse(&dup_group), None);
    }

    #[test]
    #[should_panic(expected = "twice")]
    fn duplicate_key_is_rejected() {
        let _ = Secured::new().with(key::BRAND_CFG, &[0x01]).with(key::BRAND_CFG, &[0x01]);
    }
}
