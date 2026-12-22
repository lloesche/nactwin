//! The user's own CarPlay identity: a private key and its certificate, for the head unit's Apple
//! authentication chip (see [`nac_mfi`]).
//!
//! The two files are the user's; the app comes with none. They are recognised by their content
//! when dropped, and kept in the data folder as they are, readable by the user alone where the
//! platform has such permissions. A machine that starts with both gets a chip with them. Without
//! them it has no chip.

use std::io;
use std::path::{Path, PathBuf};

use nac_firmware::key;
use nac_mfi::software::{Certificate, Identity, IdentityError, IdentityFile, PrivateKey};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::fsutil::write_private_atomically;

/// The folder of the two files in the data folder, and their names there.
const DIR: &str = "carplay";
const KEY: &str = "identity.pk8";
const CERTIFICATE: &str = "certificate.p7b";

/// Why the identity can't be used. The messages never contain key material.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("{name} in {}", dir.display())]
    File {
        name: &'static str,
        dir: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("CarPlay identity")]
    Identity(#[from] IdentityError),
}

/// What of the identity is there.
#[derive(Debug)]
pub enum Stored {
    Nothing,
    KeyOnly,
    CertificateOnly,
    Complete(Box<Identity>),
}

type Bytes = Zeroizing<Vec<u8>>;

/// A dropped file that belongs to an identity, and its content as it was. It may be the key, so it
/// has no `Debug`.
pub struct DroppedFile {
    file: IdentityFile,
    bytes: Bytes,
}

impl DroppedFile {
    /// Recognises the file at `path` by its content; `None` for any other file, or one that can't
    /// be read, which is for others to report.
    pub fn recognise(path: &Path) -> Option<Result<Self, IdentityError>> {
        let bytes = key::read_capped(path, "CarPlay identity").ok()?;
        let file = IdentityFile::recognise(&bytes)?;
        Some(file.map(|file| Self { file, bytes }))
    }
}

/// The key or the certificate, with the content to store if it was dropped.
struct Part<T> {
    value: T,
    dropped: Option<Bytes>,
}

/// The identity's place in the data folder.
#[derive(Clone, Debug)]
pub struct IdentityStore {
    dir: PathBuf,
}

impl IdentityStore {
    /// The store in the app's `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        Self { dir: data_dir.join(DIR) }
    }

    /// Keeps the files dropped together, in place of earlier ones, and says what is there now. Only
    /// a file that forms an identity with another one, dropped or stored, or that has no
    /// counterpart yet, is kept; if there is none, nothing changes and the error is
    /// [`IdentityError::Mismatch`].
    pub fn keep(&self, dropped: Vec<DroppedFile>) -> Result<Stored, StoreError> {
        let (mut keys, mut certificates) = (Vec::new(), Vec::new());
        for DroppedFile { file, bytes } in dropped {
            let dropped = Some(bytes);
            match file {
                IdentityFile::Key(value) => keys.push(Part { value, dropped }),
                IdentityFile::Certificate(value) => certificates.push(Part { value, dropped }),
            }
        }
        // A stored file that is damaged is no counterpart, and may be replaced.
        keys.extend(self.key()?.and_then(Result::ok).map(|value| Part { value, dropped: None }));
        certificates.extend(
            self.certificate()?.and_then(Result::ok).map(|value| Part { value, dropped: None }),
        );
        for key in &keys {
            for certificate in &certificates {
                if key.dropped.is_none() && certificate.dropped.is_none() {
                    continue; // the pair that is stored already
                }
                let pair = Identity::new(key.value.clone(), certificate.value.clone());
                if let Ok(identity) = pair {
                    self.write(KEY, key)?;
                    self.write(CERTIFICATE, certificate)?;
                    return Ok(Stored::Complete(Box::new(identity)));
                }
            }
        }
        match (keys.first(), certificates.first()) {
            (Some(key), None) => self.write(KEY, key).map(|()| Stored::KeyOnly),
            (None, Some(certificate)) => {
                self.write(CERTIFICATE, certificate).map(|()| Stored::CertificateOnly)
            }
            (None, None) => Ok(Stored::Nothing),
            (Some(_), Some(_)) => Err(IdentityError::Mismatch.into()),
        }
    }

    /// Reads what is there; an error if the two files don't make an identity.
    pub fn load(&self) -> Result<Stored, StoreError> {
        Ok(match (self.key()?.transpose()?, self.certificate()?.transpose()?) {
            (Some(key), Some(certificate)) => {
                Stored::Complete(Box::new(Identity::new(key, certificate)?))
            }
            (Some(_), None) => Stored::KeyOnly,
            (None, Some(_)) => Stored::CertificateOnly,
            (None, None) => Stored::Nothing,
        })
    }

    fn key(&self) -> Result<Option<Result<PrivateKey, IdentityError>>, StoreError> {
        Ok(self.read(KEY)?.map(|bytes| PrivateKey::from_pkcs8(&bytes)))
    }

    fn certificate(&self) -> Result<Option<Result<Certificate, IdentityError>>, StoreError> {
        Ok(self.read(CERTIFICATE)?.map(|bytes| Certificate::from_pkcs7(&bytes)))
    }

    fn read(&self, name: &'static str) -> Result<Option<Bytes>, StoreError> {
        match key::read_capped(&self.dir.join(name), "CarPlay identity") {
            Ok(bytes) => Ok(Some(bytes)),
            Err(nac_firmware::Error::Io(source)) if source.kind() == io::ErrorKind::NotFound => {
                Ok(None)
            }
            Err(nac_firmware::Error::Io(source)) => Err(self.failed(name)(source)),
            Err(other) => Err(self.failed(name)(io::Error::other(other))),
        }
    }

    /// Writes `part` if it was dropped; a stored one is there already.
    fn write<T>(&self, name: &'static str, part: &Part<T>) -> Result<(), StoreError> {
        let Some(bytes) = &part.dropped else { return Ok(()) };
        std::fs::create_dir_all(&self.dir)
            .and_then(|()| write_private_atomically(&self.dir.join(name), bytes))
            .map_err(self.failed(name))
    }

    fn failed(&self, name: &'static str) -> impl FnOnce(io::Error) -> StoreError {
        let dir = self.dir.clone();
        move |source| StoreError::File { name, dir, source }
    }
}

#[cfg(test)]
mod tests {
    use nac_firmware::testutil::TempDir;
    use nac_mfi::software::testing::{self, Throwaway};

    use super::*;

    fn dropped(dir: &TempDir, bytes: &[u8]) -> DroppedFile {
        let path = dir.path().join("any name");
        std::fs::write(&path, bytes).unwrap();
        DroppedFile::recognise(&path).unwrap().unwrap()
    }

    fn keep(store: &IdentityStore, dir: &TempDir, files: &[&[u8]]) -> Result<Stored, StoreError> {
        store.keep(files.iter().map(|bytes| dropped(dir, bytes)).collect())
    }

    /// The store holds `identity`, complete.
    fn holds(store: &IdentityStore, identity: &Throwaway) -> bool {
        matches!(store.load(), Ok(Stored::Complete(stored))
            if stored.certificate().pkcs7() == identity.pkcs7)
    }

    fn is_mismatch(result: Result<Stored, StoreError>) -> bool {
        matches!(result, Err(StoreError::Identity(IdentityError::Mismatch)))
    }

    #[test]
    fn the_two_files_make_an_identity_once_both_are_there() {
        let dir = TempDir::new("carplay-store");
        let store = IdentityStore::new(dir.path());
        let ours = testing::ec();
        assert!(matches!(store.load(), Ok(Stored::Nothing)));
        assert!(matches!(keep(&store, &dir, &[&ours.pkcs8]), Ok(Stored::KeyOnly)));
        assert!(matches!(store.load(), Ok(Stored::KeyOnly)));
        assert!(matches!(keep(&store, &dir, &[&ours.pkcs7]), Ok(Stored::Complete(_))));
        assert!(holds(&store, &ours));
    }

    #[test]
    fn a_file_without_its_counterpart_leaves_a_working_pair_alone() {
        let dir = TempDir::new("carplay-keep");
        let store = IdentityStore::new(dir.path());
        let (ours, other, third) = (testing::ec(), testing::ec(), testing::ec());
        keep(&store, &dir, &[&ours.pkcs8, &ours.pkcs7]).unwrap();
        for files in [&[&other.pkcs8[..]][..], &[&other.pkcs7], &[&other.pkcs8, &third.pkcs7]] {
            assert!(is_mismatch(keep(&store, &dir, files)));
            assert!(holds(&store, &ours));
        }
        // Another pair replaces it, whatever else is dropped with it.
        keep(&store, &dir, &[&third.pkcs8, &other.pkcs7, &other.pkcs8]).unwrap();
        assert!(holds(&store, &other));
    }

    #[test]
    fn two_files_that_do_not_belong_together_are_not_stored() {
        let dir = TempDir::new("carplay-mismatch");
        let store = IdentityStore::new(dir.path());
        let (ours, other) = (testing::ec(), testing::ec());
        assert!(is_mismatch(keep(&store, &dir, &[&ours.pkcs8, &other.pkcs7])));
        assert!(matches!(store.load(), Ok(Stored::Nothing)));
    }

    #[test]
    fn a_damaged_stored_file_can_be_replaced() {
        let dir = TempDir::new("carplay-damaged");
        let store = IdentityStore::new(dir.path());
        let ours = testing::ec();
        keep(&store, &dir, &[&ours.pkcs8, &ours.pkcs7]).unwrap();
        std::fs::write(dir.path().join(DIR).join(CERTIFICATE), "damaged").unwrap();
        assert!(store.load().is_err());
        keep(&store, &dir, &[&ours.pkcs7]).unwrap();
        assert!(holds(&store, &ours));
    }

    #[test]
    fn other_files_are_left_to_others() {
        let dir = TempDir::new("carplay-other");
        let path = dir.path().join("identity.pk8");
        assert!(DroppedFile::recognise(&path).is_none(), "missing");
        std::fs::write(&path, "not a key").unwrap();
        assert!(DroppedFile::recognise(&path).is_none());
    }
}
