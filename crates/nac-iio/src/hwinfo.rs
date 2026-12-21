//! The hardware info: the image the factory writes (id [`ImageId::HWINFO`]), whose data is a
//! container of keys.
//!
//! Its readers ask the persistence for ids `0x0200xxxx` (`ssw_ergUserReadData`, or by the
//! names of the resource table, such as `ERG_OIP_HWI_CONN_CONFIG`), whose lower half is the
//! key. The container has no header of its own: its entries follow each other from the start
//! of the data to its end, each
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 2 | key |
//! | 2 | 2 | the value's [`crc16`] |
//! | 4 | 4 | the value's size |
//! | 8 | size | the value, then zeros up to a multiple of 4 |
//!
//! A reader walks the entries from the start and checks each one it passes: a bad entry hides
//! every key behind it.

use alloc::vec::Vec;

use crate::crc16::crc16;
use crate::image::{self, ImageId, Writes};

/// The keys this crate's users write, with the persistence's names for them.
pub mod key {
    /// `ERG_OIP_HWI_HW_VERSION`, 4 bytes.
    pub const HW_VERSION: u16 = 0x0000;
    /// `ERG_OVIP_SSW_UIN`, 20 uppercase ASCII hex characters: the unit's OVIP Unique
    /// Identification Number (`0D01` Wave 2 prefix followed by an 8-byte SoC identifier in hex).
    pub const SSW_UIN: u16 = 0x400d;
    /// `ERG_OIP_HWI_SERIAL_NUMBER_DEVICE`, up to 16 bytes of text: the machine id's source.
    pub const SERIAL_NUMBER_DEVICE: u16 = 0x8101;
    /// `ERG_OIP_HWI_BT_MACADDR`, 6 bytes.
    pub const BT_MACADDR: u16 = 0x8104;
    /// `ERG_OIP_HWI_WIFI_MACADDR`, 6 bytes, least significant byte first.
    pub const WIFI_MACADDR: u16 = 0x8106;
    /// `ERG_OIP_HWI_DIRANA_HERO_CONFIG`, 33 bytes (format version 2): the radio's Dirana3
    /// tuner chip and how it is wired.
    pub const DIRANA_HERO_CONFIG: u16 = 0x8116;
    /// `ERG_OIP_HWI_CONN_CONFIG`, 32 bytes: the board and the connectivity chip's settings.
    pub const CONN_CONFIG: u16 = 0x8117;
    /// `ERG_OIP_HWI_MMS_VIDEO_ENABLED`, 1 byte: whether the media stack indexes and plays video
    /// (`0x00` off, `0x01` video and DivX enabled, `0x11` video without DivX).
    pub const MMS_VIDEO_ENABLED: u16 = 0x8118;
    /// `ERG_OIP_HWI_DAB`, 3 bytes: whether the unit has a DAB module.
    pub const DAB: u16 = 0x811a;
}

/// A hardware info's keys, in the order they are stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HwInfo {
    entries: Vec<(u16, Vec<u8>)>,
}

impl HwInfo {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a key; a key can be stored only once.
    pub fn with(mut self, key: u16, value: &[u8]) -> Self {
        assert!(self.get(key).is_none(), "key {key:#06x} twice");
        self.entries.push((key, value.to_vec()));
        self
    }

    pub fn get(&self, key: u16) -> Option<&[u8]> {
        self.entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_slice())
    }

    /// Sets `key` to `value` (updating an existing entry in place or appending a new one).
    /// Returns `true` if the container changed.
    pub fn set(&mut self, key: u16, value: &[u8]) -> bool {
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            if existing.as_slice() == value {
                return false;
            }
            existing.clear();
            existing.extend_from_slice(value);
            return true;
        }
        self.entries.push((key, value.to_vec()));
        true
    }

    /// Appends every key from `defaults` that is not already present, preserving existing keys and
    /// values. Returns `true` if any key was added.
    pub fn merge_missing(&mut self, defaults: &Self) -> bool {
        let mut changed = false;
        for (key, value) in &defaults.entries {
            if self.get(*key).is_none() {
                self.entries.push((*key, value.clone()));
                changed = true;
            }
        }
        changed
    }

    /// The container: the image's data.
    pub fn container(&self) -> Vec<u8> {
        let mut data = Vec::new();
        for (key, value) in &self.entries {
            data.extend_from_slice(&key.to_le_bytes());
            data.extend_from_slice(&crc16(value).to_le_bytes());
            data.extend_from_slice(&(value.len() as u32).to_le_bytes());
            data.extend_from_slice(value);
            data.resize(data.len().next_multiple_of(4), 0);
        }
        data
    }

    /// The hardware info's image: an FLI image of the container, with `writes`.
    pub fn image(&self, version: [u8; 4], writes: Writes) -> Vec<u8> {
        image::fli(ImageId::HWINFO, version, writes, &self.container())
    }

    /// Reads a container, checking each entry as the firmware's parser does.
    pub fn parse(mut data: &[u8]) -> Option<Self> {
        let mut info = Self::new();
        while !data.is_empty() {
            let key = u16::from_le_bytes(data.get(0..2)?.try_into().unwrap());
            let crc = u16::from_le_bytes(data.get(2..4)?.try_into().unwrap());
            let size = u32::from_le_bytes(data.get(4..8)?.try_into().unwrap()) as usize;
            let end = 8usize.checked_add(size)?;
            let value = data.get(8..end)?;
            if crc16(value) != crc {
                return None;
            }
            info.entries.push((key, value.to_vec()));
            data = data.get(end.checked_next_multiple_of(4)?..)?;
        }
        Some(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Header;

    #[test]
    fn entries_are_padded_to_words() {
        let info = HwInfo::new().with(key::DAB, &[1, 0, 0]).with(key::BT_MACADDR, &[2; 6]);
        let data = info.container();
        assert_eq!(data.len(), 12 + 16);
        assert_eq!((&data[..2], &data[4..8]), (&[0x1a, 0x81][..], &[3, 0, 0, 0][..]));
        assert_eq!(u16::from_le_bytes([data[2], data[3]]), crc16(&[1, 0, 0]));
        assert_eq!(&data[8..12], &[1, 0, 0, 0]);
        assert_eq!(&data[12..14], &[0x04, 0x81]);
        assert_eq!(HwInfo::parse(&data), Some(info));
    }

    #[test]
    fn a_bad_entry_fails_the_container() {
        let mut data = HwInfo::new().with(key::DAB, &[1, 0, 0]).container();
        data[8] ^= 1;
        assert_eq!(HwInfo::parse(&data), None);
        assert_eq!(HwInfo::parse(&[0x17, 0x81, 0, 0, 9, 0, 0, 0]), None);
        assert_eq!(HwInfo::parse(&[0x17, 0x81, 0, 0, 0xff, 0xff, 0xff, 0xff]), None);
    }

    #[test]
    fn the_image_is_the_hardware_info_image() {
        let info = HwInfo::new().with(key::CONN_CONFIG, &[3; 32]);
        let image = info.image([0; 4], Writes::NONE);
        let header = Header::of(&image).unwrap();
        assert_eq!(header.id, ImageId::HWINFO);
        assert_eq!(header.data_size as usize, info.container().len());
        assert_eq!(HwInfo::parse(&image[64..]), Some(info));
    }

    #[test]
    #[should_panic(expected = "twice")]
    fn a_key_is_stored_once() {
        let _ = HwInfo::new().with(key::DAB, &[0]).with(key::DAB, &[1]);
    }

    #[test]
    fn merge_missing_appends_only_absent_keys() {
        let defaults = HwInfo::new()
            .with(key::DAB, &[1, 0, 0])
            .with(key::MMS_VIDEO_ENABLED, &[1])
            .with(key::BT_MACADDR, &[2; 6]);
        let mut existing = HwInfo::new().with(key::DAB, &[9, 9, 9]);
        assert!(existing.merge_missing(&defaults));
        assert_eq!(existing.get(key::DAB), Some(&[9, 9, 9][..]));
        assert_eq!(existing.get(key::MMS_VIDEO_ENABLED), Some(&[1][..]));
        assert_eq!(existing.get(key::BT_MACADDR), Some(&[2; 6][..]));
        assert!(!existing.merge_missing(&defaults));
    }

    #[test]
    fn set_updates_existing_key_or_appends_new_key_idempotently() {
        let mut info = HwInfo::new().with(key::DAB, &[1, 0, 0]);
        assert!(!info.set(key::DAB, &[1, 0, 0]));
        assert!(info.set(key::MMS_VIDEO_ENABLED, &[0]));
        assert_eq!(info.get(key::MMS_VIDEO_ENABLED), Some(&[0][..]));
        assert!(!info.set(key::MMS_VIDEO_ENABLED, &[0]));
        assert!(info.set(key::MMS_VIDEO_ENABLED, &[1]));
        assert_eq!(info.get(key::MMS_VIDEO_ENABLED), Some(&[1][..]));
        assert_eq!(info.get(key::DAB), Some(&[1, 0, 0][..]));
    }
}
