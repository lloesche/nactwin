//! The RSA keys that open the payload envelopes, and where to get them.
//!
//! Each firmware version encrypts its payloads to one RSA key (`CN=enc-key`). A head unit receives
//! it wrapped in its unit-specific license; for desk use, the keys of most published versions are
//! collected in the [psa-nac-firmware-reverse-engineering] repository as
//! `Firmware_Keys/<ECU directory>/<version>.key`. [`UpstreamKey`] derives that location from a
//! package's identity, and [`KeySource`] loads a key from a file or from a local cache laid out
//! the same way, downloading it into the cache when the `fetch` feature is enabled.
//!
//! [psa-nac-firmware-reverse-engineering]: https://github.com/ludwig-v/psa-nac-firmware-reverse-engineering

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::package::UpdateInfo;
use crate::smime;

/// Upper bound for a PEM key or signed S/MIME unit license file (real files are ~2–7 KiB).
const MAX_KEY_FILE_BYTES: usize = 64 * 1024;

/// An RSA private key that unwraps the content keys of a firmware version's envelopes.
#[derive(Clone)]
pub struct DecryptionKey(RsaPrivateKey);

impl DecryptionKey {
    /// Reads a PEM key: PKCS #1 (`RSA PRIVATE KEY`, as published upstream) or PKCS #8.
    pub fn from_pem(pem: &str) -> Result<Self> {
        if pem.len() > MAX_KEY_FILE_BYTES {
            return Err(Error::malformed(
                "key",
                format!("larger than {} KiB", MAX_KEY_FILE_BYTES / 1024),
            ));
        }
        RsaPrivateKey::from_pkcs1_pem(pem)
            .or_else(|_| RsaPrivateKey::from_pkcs8_pem(pem))
            .map(DecryptionKey)
            .map_err(|_| Error::InvalidKey("not an RSA private key in PEM form".into()))
    }

    /// Reads a PEM key from raw UTF-8 bytes without taking a file path.
    pub fn from_pem_bytes(bytes: &[u8]) -> Result<Self> {
        let pem = std::str::from_utf8(bytes)
            .map_err(|_| Error::InvalidKey("not an RSA private key in PEM form".into()))?;
        Self::from_pem(pem)
    }

    pub fn from_pem_file(path: &Path) -> Result<Self> {
        let bytes = read_capped(path, "key file").map_err(attach_path(path))?;
        Self::from_pem_bytes(&bytes).map_err(|err| match err {
            Error::InvalidKey(_) => Error::InvalidKey(format!(
                "{} is not an RSA private key in PEM form",
                path.display()
            )),
            other => other,
        })
    }

    /// Unwraps a firmware `enc-key` from a unit license (`license_<UIN>_<media ID>.key`) using
    /// the unit's device key (`ovip_rsa_2048.key`).
    ///
    /// Rejects inputs larger than 64 KiB, returns [`Error::WrongDeviceKey`] if `device_key` does
    /// not open the license's envelope, and zeroizes temporary buffers before returning.
    pub fn from_license(license: &[u8], device_key: &DecryptionKey) -> Result<Self> {
        if license.len() > MAX_KEY_FILE_BYTES {
            return Err(Error::malformed(
                "unit license",
                format!("larger than {} KiB", MAX_KEY_FILE_BYTES / 1024),
            ));
        }
        let inner = smime::signed_content(license)?;
        let mut pem_bytes = Zeroizing::new(Vec::with_capacity(inner.len().min(MAX_KEY_FILE_BYTES)));
        smime::Envelope::open(inner, device_key)
            .map_err(|err| match err {
                Error::WrongKey => Error::WrongDeviceKey,
                other => other,
            })?
            .decrypt_to(&mut *pem_bytes)?;
        let pem = std::str::from_utf8(&pem_bytes)
            .map_err(|_| Error::InvalidKey("decrypted license is not UTF-8 PEM".into()))?;
        Self::from_pem(pem)
    }

    /// Reads a unit license file and a device key file, and returns the unwrapped firmware
    /// `enc-key`.
    pub fn from_license_file(license: &Path, device_key: &Path) -> Result<Self> {
        let device_key = Self::from_pem_file(device_key)?;
        let license_bytes = read_capped(license, "unit license").map_err(attach_path(license))?;
        Self::from_license(&license_bytes, &device_key)
    }

    /// Decrypts an RSA-wrapped (PKCS #1 v1.5) content key; `None` if this is not the key it was
    /// wrapped for.
    pub(crate) fn unwrap_content_key(&self, wrapped: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        self.0.decrypt(Pkcs1v15Encrypt, wrapped).ok().map(Zeroizing::new)
    }
}

/// Reads a key or unit license file up to 64 KiB into a pre-allocated zeroized buffer (preventing
/// heap reallocations from leaving unzeroized key prefixes behind).
///
/// Returns [`Error::Io`] without embedding `path` on I/O failure, or [`Error::Malformed`] if the
/// file is larger than 64 KiB.
pub fn read_capped(path: &Path, what: &'static str) -> Result<Zeroizing<Vec<u8>>> {
    let file = File::open(path)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_KEY_FILE_BYTES + 1));
    file.take(MAX_KEY_FILE_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_KEY_FILE_BYTES {
        return Err(Error::malformed(
            what,
            format!("larger than {} KiB", MAX_KEY_FILE_BYTES / 1024),
        ));
    }
    Ok(bytes)
}

fn attach_path(path: &Path) -> impl FnOnce(Error) -> Error + '_ {
    move |err| match err {
        Error::Io(source) => Error::KeyFile { path: path.to_owned(), source },
        other => other,
    }
}

impl From<RsaPrivateKey> for DecryptionKey {
    fn from(key: RsaPrivateKey) -> Self {
        DecryptionKey(key)
    }
}

impl fmt::Debug for DecryptionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DecryptionKey(..)")
    }
}

/// Where the key of a firmware version is published upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamKey {
    /// The ECU directory, e.g. `WAVE2` for `NAC_EUR_WAVE2`.
    pub directory: String,
    /// The key's file name, e.g. `21.08.90-52-r0.key` for `21.08.90.52_NAC-r0`.
    pub file_name: String,
}

impl UpstreamKey {
    /// The `Firmware_Keys` directory of the upstream repository, as raw files.
    pub const BASE_URL: &str = "https://raw.githubusercontent.com/ludwig-v/psa-nac-firmware-reverse-engineering/main/Firmware_Keys";

    /// Derives the key's location from a package's `UpdateInfo.xml`.
    ///
    /// The upstream names drop the `NAC_EUR_` prefix of European ECU types (other regions and
    /// unit types keep their full name) and spell the version `a.b.c-d-rN` for `a.b.c.d_NAC-rN`.
    pub fn for_update(info: &UpdateInfo) -> Result<Self> {
        let unknown = || Error::UnknownKeyName {
            version: info.version.clone(),
            ecu_type: info.ecu_types.join(", "),
        };
        let ecu_type = info.ecu_types.first().ok_or_else(unknown)?;
        let directory = ecu_type.strip_prefix("NAC_EUR_").unwrap_or(ecu_type).to_owned();
        let file_name = format!("{}.key", key_version(&info.version).ok_or_else(unknown)?);
        Ok(UpstreamKey { directory, file_name })
    }

    pub fn url(&self) -> String {
        format!("{}/{}/{}", Self::BASE_URL, self.directory, self.file_name)
    }

    /// The key's path relative to `Firmware_Keys`, also its place in a [`KeySource::Upstream`]
    /// cache.
    pub fn relative_path(&self) -> PathBuf {
        Path::new(&self.directory).join(&self.file_name)
    }

    /// Downloads the key as PEM text.
    #[cfg(feature = "fetch")]
    pub fn download(&self) -> Result<String> {
        let url = self.url();
        let failed =
            |source: ureq::Error| Error::Download { url: url.clone(), source: source.into() };
        ureq::get(&url).call().map_err(failed)?.body_mut().read_to_string().map_err(failed)
    }
}

/// The upstream spelling of a software version `<number>[_<product>][-<revision>]`:
/// `21.08.90.52_NAC-r0` → `21.08.90-52-r0`.
fn key_version(version: &str) -> Option<String> {
    let (number, revision) = match version.split_once('-') {
        Some((number, revision)) => (number, Some(revision)),
        None => (version, None),
    };
    let number = number.split('_').next()?;
    if number.split('.').any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    // four-part versions write the build number after a dash
    let mut name = match number.rsplit_once('.') {
        Some((release, build)) if number.split('.').count() == 4 => format!("{release}-{build}"),
        _ => number.to_owned(),
    };
    if let Some(revision) = revision {
        name = format!("{name}-{}", revision.to_ascii_lowercase());
    }
    Some(name)
}

/// Where to take a package's decryption key from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// A PEM key file, e.g. one the user supplied.
    File(PathBuf),
    /// A unit license (`license_<UIN>_<media ID>.key`) opened with the unit's device key.
    License { license: PathBuf, device_key: PathBuf },
    /// The published key, from a cache directory laid out like the upstream `Firmware_Keys`.
    /// With the `fetch` feature, a key missing from the cache is downloaded into it.
    Upstream { cache_dir: PathBuf },
}

impl KeySource {
    /// Loads the key for the package described by `info`.
    pub fn load(&self, info: &UpdateInfo) -> Result<DecryptionKey> {
        match self {
            KeySource::File(path) => DecryptionKey::from_pem_file(path),
            KeySource::License { license, device_key } => {
                DecryptionKey::from_license_file(license, device_key)
            }
            KeySource::Upstream { cache_dir } => {
                let upstream = UpstreamKey::for_update(info)?;
                let path = cache_dir.join(upstream.relative_path());
                if path.is_file() {
                    return DecryptionKey::from_pem_file(&path);
                }
                Self::download_into(&upstream, &path)
            }
        }
    }

    #[cfg(feature = "fetch")]
    fn download_into(upstream: &UpstreamKey, path: &Path) -> Result<DecryptionKey> {
        use std::io::Write;

        let pem = upstream.download()?;
        let key = DecryptionKey::from_pem(&pem)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::atomic::write_atomically(path, |file| Ok(file.write_all(pem.as_bytes())?))?;
        Ok(key)
    }

    #[cfg(not(feature = "fetch"))]
    fn download_into(upstream: &UpstreamKey, path: &Path) -> Result<DecryptionKey> {
        Err(Error::KeyNotCached { path: path.to_owned(), url: upstream.url() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn info(version: &str, ecu_type: &str) -> UpdateInfo {
        UpdateInfo {
            update_type: "ovip-int-firmware-version".into(),
            version: version.into(),
            provider: "CONTINENTAL".into(),
            ecu_types: vec![ecu_type.into()],
            media_id: "0001".into(),
        }
    }

    #[test]
    fn upstream_names() {
        let key = UpstreamKey::for_update(&info("21.08.90.52_NAC-r0", "NAC_EUR_WAVE2")).unwrap();
        assert_eq!(key.directory, "WAVE2");
        assert_eq!(key.file_name, "21.08.90-52-r0.key");
        assert_eq!(key.relative_path(), Path::new("WAVE2").join("21.08.90-52-r0.key"));
        assert_eq!(
            key.url(),
            "https://raw.githubusercontent.com/ludwig-v/psa-nac-firmware-reverse-engineering/main/Firmware_Keys/WAVE2/21.08.90-52-r0.key"
        );
        let cn = UpstreamKey::for_update(&info("22.07.26.32_NAC-r0", "NAC_CN_WAVE2")).unwrap();
        assert_eq!(
            (cn.directory.as_str(), cn.file_name.as_str()),
            ("NAC_CN_WAVE2", "22.07.26-32-r0.key")
        );
    }

    #[test]
    fn key_versions() {
        assert_eq!(key_version("21.08.90.52_NAC-r0").as_deref(), Some("21.08.90-52-r0"));
        assert_eq!(key_version("5.15.45.32-R0").as_deref(), Some("5.15.45-32-r0"));
        assert_eq!(key_version("7.3.1-r1").as_deref(), Some("7.3.1-r1"));
        assert_eq!(key_version("65.05.24.42").as_deref(), Some("65.05.24-42"));
        assert_eq!(key_version("28.0.0-r0").as_deref(), Some("28.0.0-r0"));
        assert_eq!(key_version("beta"), None);
        assert_eq!(key_version("1..2"), None);
    }

    #[test]
    fn unknown_names() {
        assert!(matches!(
            UpstreamKey::for_update(&info("x", "NAC_EUR_WAVE2")),
            Err(Error::UnknownKeyName { .. })
        ));
        let mut no_ecu = info("1.2.3.4_NAC-r0", "");
        no_ecu.ecu_types.clear();
        assert!(matches!(UpstreamKey::for_update(&no_ecu), Err(Error::UnknownKeyName { .. })));
    }

    #[test]
    fn loads_pem_files_and_cached_keys() {
        let dir = testutil::TempDir::new("key-cache");
        let pem = testutil::key_pem();
        let file = dir.path().join("dropped.pem");
        std::fs::write(&file, &pem).unwrap();
        let info = info("1.2.3.4_NAC-r0", "NAC_EUR_WAVE2");
        KeySource::File(file).load(&info).unwrap();

        let cached = dir.path().join("WAVE2").join("1.2.3-4-r0.key");
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, &pem).unwrap();
        KeySource::Upstream { cache_dir: dir.path().to_owned() }.load(&info).unwrap();
    }

    #[cfg(not(feature = "fetch"))]
    #[test]
    fn names_missing_keys_without_fetch() {
        let dir = testutil::TempDir::new("key-missing");
        let source = KeySource::Upstream { cache_dir: dir.path().to_owned() };
        let err = source.load(&info("1.2.3.4_NAC-r0", "NAC_EUR_WAVE2")).unwrap_err();
        assert!(
            matches!(err, Error::KeyNotCached { url, .. } if url.ends_with("/WAVE2/1.2.3-4-r0.key"))
        );
    }

    #[test]
    fn rejects_non_keys() {
        assert!(matches!(
            DecryptionKey::from_pem("-----BEGIN NOTHING-----"),
            Err(Error::InvalidKey(_))
        ));
        let oversized = "A".repeat(MAX_KEY_FILE_BYTES + 1);
        assert!(matches!(
            DecryptionKey::from_pem(&oversized),
            Err(Error::Malformed { what: "key", .. })
        ));
        assert!(matches!(
            DecryptionKey::from_pem_bytes(oversized.as_bytes()),
            Err(Error::Malformed { what: "key", .. })
        ));
        assert!(matches!(DecryptionKey::from_pem_bytes(&[0xff, 0xfe]), Err(Error::InvalidKey(_))));
    }

    #[test]
    fn unwraps_unit_licenses_with_the_device_key() {
        let crlf_pem = testutil::key_pem().replace('\n', "\r\n");
        for form in [testutil::LengthForm::Minimal, testutil::LengthForm::FourBytes] {
            let license = testutil::license(&crlf_pem, form);
            let unwrapped = DecryptionKey::from_license(&license, testutil::device_key()).unwrap();
            let envelope = testutil::envelope(b"payload", form);
            let mut out = Vec::new();
            smime::Envelope::open(envelope.as_slice(), &unwrapped)
                .unwrap()
                .decrypt_to(&mut out)
                .unwrap();
            assert_eq!(out, b"payload");
        }
    }

    #[test]
    fn rejects_wrong_device_key_oversized_and_malformed_licenses() {
        let license = testutil::license(&testutil::key_pem(), testutil::LengthForm::Minimal);
        assert!(matches!(
            DecryptionKey::from_license(&license, testutil::other_key()),
            Err(Error::WrongDeviceKey)
        ));

        let oversized = vec![b'A'; MAX_KEY_FILE_BYTES + 1];
        assert!(matches!(
            DecryptionKey::from_license(&oversized, testutil::device_key()),
            Err(Error::Malformed { what: "unit license", .. })
        ));

        let non_pem_license = testutil::license("not an rsa key", testutil::LengthForm::Minimal);
        assert!(matches!(
            DecryptionKey::from_license(&non_pem_license, testutil::device_key()),
            Err(Error::InvalidKey(_))
        ));

        assert!(matches!(
            DecryptionKey::from_license(b"not mime", testutil::device_key()),
            Err(Error::Malformed { .. })
        ));
    }

    #[test]
    fn loads_keys_from_license_files_and_caps_file_sizes() {
        let dir = testutil::TempDir::new("license-files");
        let license_path = dir.path().join("unit.lic");
        let device_path = dir.path().join("device.key");
        std::fs::write(
            &license_path,
            testutil::license(&testutil::key_pem(), testutil::LengthForm::Minimal),
        )
        .unwrap();
        std::fs::write(&device_path, testutil::device_key_pem()).unwrap();

        let source =
            KeySource::License { license: license_path.clone(), device_key: device_path.clone() };
        let unwrapped = source.load(&info("1.2.3.4_NAC-r0", "NAC_EUR_WAVE2")).unwrap();
        let pkg = crate::UpdatePackage::open(
            testutil::TestPackage::firmware(b"synthetic rootfs bytes", 2).write(dir.path()),
        )
        .unwrap();
        let rootfs_out = dir.path().join("rootfs.ubifs");
        crate::extract_rootfs(&pkg, &unwrapped, &rootfs_out, |_| {
            std::ops::ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(std::fs::read(&rootfs_out).unwrap(), b"synthetic rootfs bytes");

        let huge = dir.path().join("huge.key");
        std::fs::write(&huge, vec![b'x'; MAX_KEY_FILE_BYTES + 1]).unwrap();
        assert!(matches!(
            DecryptionKey::from_pem_file(&huge),
            Err(Error::Malformed { what: "key file", .. })
        ));
        assert!(matches!(
            DecryptionKey::from_license_file(&huge, &device_path),
            Err(Error::Malformed { what: "unit license", .. })
        ));
    }
}
