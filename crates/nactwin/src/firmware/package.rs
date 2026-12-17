//! [`Firmware`] on top of the `nac-firmware` crate: real update packages, real keys, the root
//! filesystem decrypted into the firmware's cache directory.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use nac_firmware::{DecryptionKey, KeySource, PackageKind, UpdatePackage, smime};

use super::{BootImage, FileKind, Firmware, FirmwareError, MediaFile, MediaSet, Progress};

/// The decrypted root filesystem in a firmware's cache directory.
const ROOTFS: &str = "rootfs.ubifs";

/// Update packages and keys as the head unit's update media contain them.
#[derive(Debug)]
pub struct PackageFirmware {
    /// Where keys fetched for a firmware version are kept.
    key_cache: PathBuf,
}

impl PackageFirmware {
    pub fn new(key_cache: PathBuf) -> Self {
        PackageFirmware { key_cache }
    }
}

impl Firmware for PackageFirmware {
    fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError> {
        let io_error = |source| FirmwareError::Io { path: path.to_owned(), source };
        if has_key_extension(path) {
            let file =
                |kind| MediaFile { path: path.to_owned(), kind, media_id: None, version: None };
            if DecryptionKey::from_pem_file(path).is_ok() {
                return Ok(file(FileKind::Key));
            }
            // A license is an S/MIME message (signed, with the key enveloped for one unit).
            let mut reader = BufReader::new(File::open(path).map_err(io_error)?);
            if smime::is_mime_message(&mut reader).map_err(io_error)? {
                return Ok(file(FileKind::License));
            }
            return Err(FirmwareError::Unrecognised { path: path.to_owned() });
        }
        if !is_tar(path).map_err(io_error)? {
            return Err(FirmwareError::Unrecognised { path: path.to_owned() });
        }
        let package = UpdatePackage::open(path).map_err(package_error("reading", path))?;
        let info = package.info();
        let kind = match package.kind() {
            PackageKind::Firmware => FileKind::Firmware,
            PackageKind::Map => FileKind::Maps,
            PackageKind::Other => {
                return Err(FirmwareError::Unrecognised { path: path.to_owned() });
            }
        };
        Ok(MediaFile {
            path: path.to_owned(),
            kind,
            media_id: Some(info.media_id.clone()),
            version: Some(info.version.clone()),
        })
    }

    fn prepare(
        &self,
        media: &MediaSet,
        cache_dir: &Path,
        progress: &mut dyn FnMut(Progress),
        cancel: &AtomicBool,
    ) -> Result<BootImage, FirmwareError> {
        let firmware = media.firmware.as_ref().ok_or(FirmwareError::NoFirmware)?;
        let rootfs = cache_dir.join(ROOTFS);
        let image = BootImage {
            rootfs: rootfs.clone(),
            maps: media.maps.as_ref().map(|maps| maps.path.clone()),
            version: firmware.version.clone(),
        };
        if rootfs.is_file() {
            // Written atomically: if it is there, it is complete and verified.
            progress(Progress {
                stage: "Using the prepared root filesystem".into(),
                fraction: 1.0,
            });
            return Ok(image);
        }

        let stage = |stage: &str, fraction| Progress { stage: stage.into(), fraction };
        progress(stage("Reading the update package", 0.0));
        let package = UpdatePackage::open(&firmware.path)
            .map_err(package_error("reading", &firmware.path))?;
        check(cancel)?;

        progress(stage("Loading the decryption key", 0.02));
        let source = match &media.key {
            Some(key) => KeySource::File(key.path.clone()),
            None => KeySource::Upstream { cache_dir: self.key_cache.clone() },
        };
        let key = source
            .load(package.info())
            .map_err(package_error("loading the decryption key for", &firmware.path))?;
        check(cancel)?;

        std::fs::create_dir_all(cache_dir)
            .map_err(|source| FirmwareError::Io { path: cache_dir.to_owned(), source })?;
        // Reports at most every 0.2 % so the UI isn't flooded.
        let mut reported = -1.0_f32;
        nac_firmware::extract_rootfs(&package, &key, &rootfs, |p| {
            let fraction = 0.05 + 0.95 * p.done as f32 / p.total.max(1) as f32;
            if fraction - reported >= 0.002 {
                reported = fraction;
                progress(stage("Decrypting the root filesystem", fraction));
            }
            if cancel.load(Ordering::SeqCst) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .map_err(|error| match error {
            nac_firmware::Error::Cancelled => FirmwareError::Cancelled,
            error => package_error("extracting the root filesystem from", &firmware.path)(error),
        })?;
        progress(stage("Ready", 1.0));
        Ok(image)
    }
}

fn check(cancel: &AtomicBool) -> Result<(), FirmwareError> {
    if cancel.load(Ordering::SeqCst) { Err(FirmwareError::Cancelled) } else { Ok(()) }
}

/// Wraps an error of `nac-firmware` while doing `action` with the package at `path`.
fn package_error(
    action: &'static str,
    path: &Path,
) -> impl FnOnce(nac_firmware::Error) -> FirmwareError {
    move |source| FirmwareError::Package { action, path: path.to_owned(), source: Box::new(source) }
}

fn has_key_extension(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    matches!(extension.as_deref(), Some("key" | "pem"))
}

/// Tar archives carry `ustar` at offset 257 of their first header.
fn is_tar(path: &Path) -> io::Result<bool> {
    let mut header = [0u8; 262];
    let mut file = File::open(path)?;
    let mut len = 0;
    while len < header.len() {
        match file.read(&mut header[len..])? {
            0 => break,
            n => len += n,
        }
    }
    Ok(len == header.len() && &header[257..262] == b"ustar")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nactwin-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn recognises_licenses_and_rejects_unknown_files() {
        let dir = TempDir::new("inspect");
        let fw = PackageFirmware::new(dir.0.join("keys"));

        let notes = dir.0.join("notes.txt");
        fs::write(&notes, "hello").unwrap();
        assert!(matches!(fw.inspect(&notes), Err(FirmwareError::Unrecognised { .. })));

        let license = dir.0.join("license_0013.key");
        fs::write(&license, "MIME-Version: 1.0\n").unwrap();
        assert_eq!(fw.inspect(&license).unwrap().kind, FileKind::License);

        let garbage = dir.0.join("garbage.key");
        fs::write(&garbage, "not a key").unwrap();
        assert!(matches!(fw.inspect(&garbage), Err(FirmwareError::Unrecognised { .. })));

        let missing = dir.0.join("missing.tar");
        assert!(matches!(fw.inspect(&missing), Err(FirmwareError::Io { .. })));
    }

    #[test]
    fn broken_packages_keep_the_cause() {
        let dir = TempDir::new("broken");
        let fw = PackageFirmware::new(dir.0.join("keys"));
        // A tar header, but no update media inside.
        let mut header = [0u8; 1024];
        header[257..262].copy_from_slice(b"ustar");
        let broken = dir.0.join("broken.tar");
        fs::write(&broken, header).unwrap();
        let error = fw.inspect(&broken).unwrap_err();
        assert!(matches!(error, FirmwareError::Package { action: "reading", .. }), "{error:?}");
        assert_eq!(error.to_string(), "reading broken.tar");
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn a_prepared_root_filesystem_is_reused() {
        let dir = TempDir::new("reuse");
        fs::write(dir.0.join(ROOTFS), "image").unwrap();
        let mut media = MediaSet::default();
        media.add(MediaFile {
            path: dir.0.join("absent.tar"),
            kind: FileKind::Firmware,
            media_id: None,
            version: Some("21.08".into()),
        });
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let mut last = None;
        let image =
            fw.prepare(&media, &dir.0, &mut |p| last = Some(p), &AtomicBool::new(false)).unwrap();
        assert_eq!(image.rootfs, dir.0.join(ROOTFS));
        assert_eq!(image.version.as_deref(), Some("21.08"));
        assert_eq!(last.unwrap().fraction, 1.0);
    }
}
