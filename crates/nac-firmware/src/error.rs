//! The crate's error type.

use std::io;
use std::path::PathBuf;

use der::asn1::ObjectIdentifier;

use crate::media::Sha256Digest;

/// Result alias with [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong reading a package or decrypting a payload.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),

    /// A metadata file or container doesn't have the expected structure.
    #[error("malformed {what}: {reason}")]
    Malformed { what: &'static str, reason: String },

    #[error("ASN.1 decoding failed: {0}")]
    Asn1(#[from] der::Error),

    /// A file the package must contain is not in the archive.
    #[error("{0} is missing from the update package")]
    MissingMember(String),

    /// `HashList.ini` doesn't match the checksum that `MediaVersion.ini` records for it.
    #[error("HashList.ini does not match the checksum in MediaVersion.ini")]
    HashListChecksum,

    /// A payload has no entry in `HashList.ini`.
    #[error("HashList.ini has no entry for {0}")]
    NoHash(String),

    /// A payload's content doesn't match its `HashList.ini` entry.
    #[error("{path}: SHA-256 is {actual}, HashList.ini expects {expected}")]
    HashMismatch { path: String, expected: Sha256Digest, actual: Sha256Digest },

    /// The envelope uses an algorithm other than RSA key transport with AES-256-CBC.
    #[error("unsupported algorithm {0}")]
    UnsupportedAlgorithm(ObjectIdentifier),

    /// None of the envelope's recipients can be opened with the key: it's the wrong key.
    #[error("the decryption key does not open this envelope")]
    WrongKey,

    /// The unit's device key does not open the unit license.
    #[error("the device key does not open this unit license")]
    WrongDeviceKey,

    /// The decrypted content's padding is invalid: corrupt ciphertext.
    #[error("invalid padding after decryption")]
    Padding,

    /// An encrypted payload was to be extracted without a key.
    #[error("{0} is encrypted and needs a decryption key")]
    KeyRequired(String),

    /// A key file can't be read.
    #[error("reading key file {}", path.display())]
    KeyFile {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// The key isn't an RSA private key in PEM form.
    #[error("invalid decryption key: {0}")]
    InvalidKey(String),

    /// No upstream key name can be derived from the package's identity.
    #[error("no upstream key is known for version {version} of {ecu_type}")]
    UnknownKeyName { version: String, ecu_type: String },

    /// The upstream key is not in the cache, and this build can't download it (it was built
    /// without the `fetch` feature).
    #[error("decryption key not cached at {}; it is published at {url}", path.display())]
    KeyNotCached { path: PathBuf, url: String },

    /// Downloading an upstream key failed.
    #[error("downloading {url} failed")]
    Download {
        url: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    /// Writing a filesystem image (the map image) failed.
    #[error("writing the filesystem image")]
    Image(#[from] nac_image::ext2::Ext2Error),

    /// The caller stopped the extraction through its progress callback.
    #[error("cancelled")]
    Cancelled,
}

impl Error {
    pub(crate) fn malformed(what: &'static str, reason: impl Into<String>) -> Self {
        Error::Malformed { what, reason: reason.into() }
    }
}
