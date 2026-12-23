//! The bridge's pairing with an iPhone: what "Trust This Computer?" on its screen is about.
//!
//! An iPhone lets a USB host use its services once it is paired with it. The host makes its own
//! identity for that, a certificate authority of one iPhone that signs a certificate for the host
//! and one for the iPhone's own public key, and the iPhone keeps them when its user agrees. These
//! keys are made here, at random, and mean nothing to anyone but this iPhone. They have nothing to
//! do with the accessory authentication of CarPlay, which the bridge only passes through.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use rand_core::OsRng;
use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::pkcs1v15::{Signature, SigningKey};
use rsa::pkcs8::spki::SubjectPublicKeyInfoOwned;
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use rsa::sha2::{Digest, Sha256};
use rsa::{RsaPrivateKey, RsaPublicKey};
use serde::{Deserialize, Serialize};
use x509_cert::builder::{Builder, CertificateBuilder, Profile};
use x509_cert::der::EncodePem;
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::time::Validity;

const KEY_BITS: usize = 2048;
const LIFETIME: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);

/// A pairing, as it is kept. The names are the iPhone's.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Pairing {
    #[serde(rename = "HostID")]
    pub host_id: String,
    #[serde(rename = "SystemBUID")]
    pub system_buid: String,
    pub root_certificate: plist::Data,
    /// The key of the root certificate, with which the host shows the iPhone who it is.
    pub root_private_key: plist::Data,
    pub host_certificate: plist::Data,
    pub device_certificate: plist::Data,
}

impl Pairing {
    /// Makes a new identity for the iPhone with this public key (PKCS #1, PEM).
    pub fn new(device_public_key: &[u8]) -> io::Result<Self> {
        let device_key = std::str::from_utf8(device_public_key)
            .map_err(io::Error::other)
            .and_then(|pem| RsaPublicKey::from_pkcs1_pem(pem.trim()).map_err(io::Error::other))?;
        let new_key = || RsaPrivateKey::new(&mut OsRng, KEY_BITS).map_err(io::Error::other);
        let (root_key, host_key) = (new_key()?, new_key()?);
        let signer = SigningKey::<Sha256>::new(root_key.clone());
        let issuer = Name::from_str("CN=nactwin").map_err(io::Error::other)?;
        let leaf = || Profile::Leaf {
            issuer: issuer.clone(),
            enable_key_agreement: false,
            enable_key_encipherment: true,
        };
        let certificate = |profile, serial: u8, subject: &str, key: &RsaPublicKey| {
            let subject = Name::from_str(subject)?;
            let serial = SerialNumber::new(&[serial])?;
            let validity = Validity::from_now(LIFETIME)?;
            let key = SubjectPublicKeyInfoOwned::from_key(key.clone())?;
            let builder =
                CertificateBuilder::new(profile, serial, validity, subject, key, &signer)?;
            let pem = builder.build::<Signature>()?.to_pem(LineEnding::LF)?;
            Ok::<_, x509_cert::builder::Error>(plist::Data::new(pem.into_bytes()))
        };
        let certificate = |profile, serial, subject, key: &RsaPublicKey| {
            certificate(profile, serial, subject, key).map_err(io::Error::other)
        };
        let root_pem = root_key.to_pkcs8_pem(LineEnding::LF).map_err(io::Error::other)?;
        Ok(Self {
            host_id: new_id(),
            system_buid: new_id(),
            root_certificate: certificate(Profile::Root, 1, "CN=nactwin", &root_key.into())?,
            root_private_key: plist::Data::new(root_pem.as_bytes().to_vec()),
            host_certificate: certificate(leaf(), 2, "CN=nactwin host", &host_key.into())?,
            device_certificate: certificate(leaf(), 3, "CN=iPhone", &device_key)?,
        })
    }
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

/// Where the pairings are kept: a folder with a file for each iPhone.
#[derive(Clone, Debug)]
pub struct PairingStore(PathBuf);

impl PairingStore {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self(folder.into())
    }

    /// The pairing with the iPhone of this serial number. One that can't be read is none: the
    /// iPhone asks its user again.
    pub fn load(&self, serial: &str) -> Option<Pairing> {
        let path = self.path(serial);
        plist::from_file(&path)
            .inspect_err(|err| {
                if path.exists() {
                    log::warn!("iPhone: {} can't be read: {err}", path.display());
                }
            })
            .ok()
    }

    /// Keeps `pairing`. Its keys are for the user's eyes only, where the platform has file
    /// permissions of that kind.
    pub fn save(&self, serial: &str, pairing: &Pairing) -> io::Result<()> {
        fs::create_dir_all(&self.0)?;
        let path = self.path(serial);
        let new = path.with_extension("new");
        // One left by a save that was cut short would keep its own permissions.
        match fs::remove_file(&new) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        nac_emu::restrict_to_owner(&mut options);
        plist::to_writer_xml(options.open(&new)?, pairing).map_err(io::Error::other)?;
        fs::rename(new, path)
    }

    /// The file is named by a digest, so neither folder listings nor logs tell the serial number.
    fn path(&self, serial: &str) -> PathBuf {
        let digest = Sha256::digest(serial.as_bytes());
        let name: String = digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect();
        self.0.join(name).with_extension("plist")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::{env, process};

    use super::*;

    #[test]
    fn only_the_owner_may_read_a_pairing() {
        let folder = env::temp_dir().join(format!("nac-iphone-private-{}", process::id()));
        let empty = || plist::Data::new(Vec::new());
        let pairing = Pairing {
            host_id: String::new(),
            system_buid: String::new(),
            root_certificate: empty(),
            root_private_key: empty(),
            host_certificate: empty(),
            device_certificate: empty(),
        };
        let store = PairingStore::new(&folder);
        store.save("serial", &pairing).unwrap();
        let mode = fs::metadata(store.path("serial")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::remove_dir_all(folder).unwrap();
    }
}
