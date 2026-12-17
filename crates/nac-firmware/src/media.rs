//! The media metadata: `MediaHeader/MediaVersion.ini` and `HashList.ini`.
//!
//! `MediaVersion.ini` is signed and records the SHA-256 of `HashList.ini`, which in turn lists the
//! SHA-256 of every payload's plaintext. The signature itself is not verified here; that needs the
//! PSA root certificate, which only the head unit has.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::{ini, smime};

/// A SHA-256 digest, shown and parsed as lowercase hex.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256Digest(pub [u8; 32]);

impl Sha256Digest {
    /// The digest of `data`.
    pub fn of(data: &[u8]) -> Self {
        Sha256Digest(Sha256::digest(data).into())
    }
}

impl From<Sha256> for Sha256Digest {
    fn from(hasher: Sha256) -> Self {
        Sha256Digest(hasher.finalize().into())
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256Digest({self})")
    }
}

impl FromStr for Sha256Digest {
    type Err = String;

    fn from_str(hex: &str) -> Result<Self, String> {
        let invalid = || format!("not a SHA-256 digest: {hex:?}");
        if hex.len() != 64 || !hex.is_ascii() {
            return Err(invalid());
        }
        let mut digest = [0; 32];
        for (byte, pair) in digest.iter_mut().zip(hex.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
        }
        Ok(Sha256Digest(digest))
    }
}

/// The `[MediaHeader]` of `MediaVersion.ini`: the media's identity and how to get its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaVersion {
    /// The media ID, also the name of the media's `SWL/` directory.
    pub media_version: String,
    /// When the media was built, as `YYYYMMDDhhmmss`.
    pub creation_date: String,
    /// Free text; the software version for firmware media.
    pub description: String,
    /// Where on the media the unit looks for its license key (with `$(…)` placeholders).
    pub local_key_location: Option<String>,
    /// Where the unit downloads its license key from (with `$(…)` placeholders).
    pub server_key_url: Option<String>,
    /// SHA-256 of `HashList.ini`.
    pub hash_list_checksum: Sha256Digest,
}

impl MediaVersion {
    const FILE: &str = "MediaVersion.ini";

    /// Parses the file as stored on the media: S/MIME signed text.
    pub fn parse(signed: &[u8]) -> Result<Self> {
        let content = smime::signed_content(signed)?;
        let text = std::str::from_utf8(content)
            .map_err(|e| Error::malformed(Self::FILE, e.to_string()))?;
        let sections = ini::parse(text).map_err(|e| Error::malformed(Self::FILE, e))?;
        let header = sections
            .iter()
            .find(|s| s.name == "MediaHeader")
            .ok_or_else(|| Error::malformed(Self::FILE, "no [MediaHeader] section"))?;
        let required = |key: &str| {
            header.get(key).ok_or_else(|| Error::malformed(Self::FILE, format!("{key} is missing")))
        };
        let optional = |key: &str| header.get(key).filter(|v| !v.is_empty()).map(str::to_owned);
        Ok(MediaVersion {
            media_version: required("MediaVersion")?.to_owned(),
            creation_date: required("MediaCreationDate")?.to_owned(),
            description: required("Description")?.to_owned(),
            local_key_location: optional("LocalEncryptionKeyLocation"),
            server_key_url: optional("ServerEncryptionKeyURL"),
            hash_list_checksum: required("HashListChecksum")?
                .parse()
                .map_err(|e| Error::malformed(Self::FILE, e))?,
        })
    }

    /// Whether the media's payloads are encrypted: only then does it say where the license
    /// (the wrapped decryption key) comes from.
    pub fn is_encrypted(&self) -> bool {
        self.local_key_location.is_some() || self.server_key_url.is_some()
    }
}

/// `HashList.ini`: the SHA-256 of each payload's plaintext, by its path in the package.
///
/// Paths are relative to the media root (`SWL/<media ID>/…`), as in the package archive; a split
/// payload is listed once, under the name of its first part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HashList {
    entries: BTreeMap<String, Sha256Digest>,
}

impl HashList {
    const FILE: &str = "HashList.ini";
    const MEDIA_ROOT: &str = "$(MEDIA_ROOT)/";

    pub fn parse(text: &str) -> Result<Self> {
        let sections = ini::parse(text).map_err(|e| Error::malformed(Self::FILE, e))?;
        let entries = sections
            .iter()
            .map(|section| {
                let path = section.name.strip_prefix(Self::MEDIA_ROOT).ok_or_else(|| {
                    Error::malformed(
                        Self::FILE,
                        format!("[{}] is not below {}", section.name, Self::MEDIA_ROOT),
                    )
                })?;
                let hash = section.get("Hash").ok_or_else(|| {
                    Error::malformed(Self::FILE, format!("[{}] has no Hash", section.name))
                })?;
                let hash = hash.parse().map_err(|e| Error::malformed(Self::FILE, e))?;
                Ok((path.to_owned(), hash))
            })
            .collect::<Result<_>>()?;
        Ok(HashList { entries })
    }

    /// The digest recorded for `path`.
    pub fn get(&self, path: &str) -> Option<Sha256Digest> {
        self.entries.get(path).copied()
    }

    /// All entries, sorted by path.
    pub fn iter(&self) -> impl Iterator<Item = (&str, Sha256Digest)> {
        self.entries.iter().map(|(path, &hash)| (path.as_str(), hash))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    const DIGEST: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn digest_round_trips_as_hex() {
        let digest: Sha256Digest = DIGEST.parse().unwrap();
        assert_eq!(digest.0[..3], [0x00, 0x11, 0x22]);
        assert_eq!(digest.to_string(), DIGEST);
        assert!("00".parse::<Sha256Digest>().is_err());
        assert!(DIGEST.replace('a', "g").parse::<Sha256Digest>().is_err());
        assert_eq!(
            Sha256Digest::of(b"abc").to_string(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn media_version_of_encrypted_media() {
        let ini = format!(
            "[MediaHeader]\r\n; comment\r\nMediaVersion=0001\r\nMediaCreationDate=20240102030405\r\n\
             Description=1.2.3\r\nLocalEncryptionKeyLocation=\"$(MEDIAROOT)/license.key\"\r\n\
             ServerEncryptionKeyURL=\r\nHashListChecksum={DIGEST}\r\n"
        );
        let media = MediaVersion::parse(&testutil::signed_message(&ini)).unwrap();
        assert_eq!(media.media_version, "0001");
        assert_eq!(media.creation_date, "20240102030405");
        assert_eq!(media.description, "1.2.3");
        assert_eq!(media.local_key_location.as_deref(), Some("$(MEDIAROOT)/license.key"));
        assert_eq!(media.server_key_url, None);
        assert_eq!(media.hash_list_checksum.to_string(), DIGEST);
        assert!(media.is_encrypted());
    }

    #[test]
    fn media_version_requires_checksum() {
        let ini = "[MediaHeader]\nMediaVersion=1\nMediaCreationDate=2\nDescription=3\n";
        let err = MediaVersion::parse(&testutil::signed_message(ini)).unwrap_err();
        assert!(
            matches!(err, Error::Malformed { reason, .. } if reason == "HashListChecksum is missing")
        );
    }

    #[test]
    fn hash_list_paths_are_relative_to_the_media_root() {
        let text = format!(
            "[$(MEDIA_ROOT)/SWL/1/a.bin]\nHash = {DIGEST}\n\n[$(MEDIA_ROOT)/SWL/1/b.ini]\nHash = {DIGEST}\n"
        );
        let list = HashList::parse(&text).unwrap();
        let paths: Vec<_> = list.iter().map(|(path, _)| path).collect();
        assert_eq!(paths, ["SWL/1/a.bin", "SWL/1/b.ini"]);
        assert_eq!(list.get("SWL/1/a.bin").unwrap().to_string(), DIGEST);
        assert_eq!(list.get("SWL/1/c"), None);
    }

    #[test]
    fn hash_list_rejects_foreign_paths_and_missing_hashes() {
        assert!(HashList::parse(&format!("[/abs]\nHash = {DIGEST}\n")).is_err());
        assert!(HashList::parse("[$(MEDIA_ROOT)/x]\nOther = 1\n").is_err());
    }
}
