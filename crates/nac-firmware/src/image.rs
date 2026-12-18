//! What the ext2 images made from an update package share: their identity and the owner of
//! what the install makes itself.
//!
//! An image follows from its update: its filesystem UUID from the update's media id, its
//! creation date from `MediaVersion.ini`, so the same update makes the same image.

use nac_image::ext2::{Metadata, Options, Tally};
use sha2::{Digest, Sha256};

use crate::package::UpdatePackage;

/// The setup of an image made from an update package.
#[derive(Debug, Clone)]
pub(crate) struct ImageSetup {
    /// The image's options: sized for what was tallied, with the update's identity.
    pub options: Options,
    /// The folders the install makes itself (the root among them): root's, `0755`, dated when
    /// the update was made.
    pub folder: Metadata,
}

impl ImageSetup {
    /// The setup of the image `label` of `package`, holding what `tally` counted.
    pub fn new(package: &UpdatePackage, tally: &Tally, label: &str) -> Self {
        let created = unix_time(&package.media_version().creation_date).unwrap_or(0);
        let options = tally.options(uuid(&package.info().media_id), label, created);
        let folder = Metadata { uid: 0, gid: 0, mode: 0o755, mtime: created };
        ImageSetup { options, folder }
    }
}

/// A filesystem UUID that follows from the update's media id.
fn uuid(media_id: &str) -> [u8; 16] {
    let digest = Sha256::digest(media_id.as_bytes());
    let mut uuid: [u8; 16] = digest[..16].try_into().expect("16 of 32 bytes");
    // Version 4 and the RFC 4122 variant, as random UUIDs have.
    uuid[6] = uuid[6] & 0x0F | 0x40;
    uuid[8] = uuid[8] & 0x3F | 0x80;
    uuid
}

/// Seconds since the epoch of a `YYYYMMDDhhmmss` date (UTC), as `MediaVersion.ini` gives it.
fn unix_time(date: &str) -> Option<u32> {
    let digits = date.get(..14).filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
    let field = |range: std::ops::Range<usize>| digits[range].parse::<i64>().ok();
    let (year, month, day) = (field(0..4)?, field(4..6)?, field(6..8)?);
    let (hour, minute, second) = (field(8..10)?, field(10..12)?, field(12..14)?);
    // Days since the epoch of a proleptic Gregorian date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u32::try_from(days * 86_400 + hour * 3600 + minute * 60 + second).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_dates_in_seconds() {
        assert_eq!(unix_time("19700101000000"), Some(0));
        assert_eq!(unix_time("20241028132246"), Some(1_730_121_766));
        assert_eq!(unix_time("2024"), None);
    }

    #[test]
    fn uuids_follow_the_media_id_as_random_ones_look() {
        let uuid = uuid("0023");
        assert_eq!(uuid, super::uuid("0023"));
        assert_ne!(uuid, super::uuid("0024"));
        assert_eq!((uuid[6] >> 4, uuid[8] >> 6), (4, 0b10));
    }
}
