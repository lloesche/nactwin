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
use std::path::{Path, PathBuf};

use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};

use crate::error::{Error, Result};
use crate::package::UpdateInfo;

/// An RSA private key that unwraps the content keys of a firmware version's envelopes.
#[derive(Clone)]
pub struct DecryptionKey(RsaPrivateKey);

impl DecryptionKey {
    /// Reads a PEM key: PKCS #1 (`RSA PRIVATE KEY`, as published upstream) or PKCS #8.
    pub fn from_pem(pem: &str) -> Result<Self> {
        RsaPrivateKey::from_pkcs1_pem(pem)
            .or_else(|_| RsaPrivateKey::from_pkcs8_pem(pem))
            .map(DecryptionKey)
            .map_err(|_| Error::InvalidKey("not an RSA private key in PEM form".into()))
    }

    pub fn from_pem_file(path: &Path) -> Result<Self> {
        let pem = std::fs::read_to_string(path)
            .map_err(|source| Error::KeyFile { path: path.to_owned(), source })?;
        Self::from_pem(&pem).map_err(|_| {
            Error::InvalidKey(format!("{} is not an RSA private key in PEM form", path.display()))
        })
    }

    /// Decrypts an RSA-wrapped (PKCS #1 v1.5) content key; `None` if this is not the key it was
    /// wrapped for.
    pub(crate) fn unwrap_content_key(&self, wrapped: &[u8]) -> Option<Vec<u8>> {
        self.0.decrypt(Pkcs1v15Encrypt, wrapped).ok()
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
    /// The published key, from a cache directory laid out like the upstream `Firmware_Keys`.
    /// With the `fetch` feature, a key missing from the cache is downloaded into it.
    Upstream { cache_dir: PathBuf },
}

impl KeySource {
    /// Loads the key for the package described by `info`.
    pub fn load(&self, info: &UpdateInfo) -> Result<DecryptionKey> {
        match self {
            KeySource::File(path) => DecryptionKey::from_pem_file(path),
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
    }
}
