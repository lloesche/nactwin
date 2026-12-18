//! [`Firmware`] on top of the `nac-firmware` crate: real update packages, real keys, the root
//! filesystem and the datastore seed decrypted into the firmware's cache directory.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use nac_firmware::datastore::seed_file_name;
use nac_firmware::{DecryptionKey, KeySource, PackageKind, Sha256Digest, UpdatePackage, smime};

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
            if DecryptionKey::from_pem_file(path).is_ok() {
                return Ok(MediaFile::new(path, FileKind::Key));
            }
            // A license is an S/MIME message (signed, with the key enveloped for one unit). It
            // is told apart by its content: its name is the unit's and the media's.
            let mut reader = BufReader::new(File::open(path).map_err(io_error)?);
            if smime::is_mime_message(&mut reader).map_err(io_error)? {
                let content = std::fs::read(path).map_err(io_error)?;
                let digest = Some(Sha256Digest::of(&content).to_string());
                return Ok(MediaFile { digest, ..MediaFile::new(path, FileKind::License) });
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
        let downgrades_allowed = kind == FileKind::Firmware
            && package.allows_downgrades().map_err(package_error("reading", path))?;
        Ok(MediaFile {
            media_id: Some(info.media_id.clone()),
            version: Some(info.version.clone()),
            downgrades_allowed,
            ..MediaFile::new(path, kind)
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
        let image = boot_image(firmware, media.maps.as_ref(), cache_dir);
        // Both are written atomically: what is there is complete and verified.
        let (rootfs_missing, datastore_missing) =
            (!image.rootfs.is_file(), !image.datastore.is_file());
        if !rootfs_missing && !datastore_missing {
            progress(Progress { stage: "Using the prepared firmware".into(), fraction: 1.0 });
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
        let extracting = |what: &'static str| {
            move |error| match error {
                nac_firmware::Error::Cancelled => FirmwareError::Cancelled,
                error => package_error(what, &firmware.path)(error),
            }
        };
        // The root filesystem is about 70 % of what there is to decrypt.
        let split = match (rootfs_missing, datastore_missing) {
            (true, true) => 0.05 + 0.95 * 0.7,
            (true, false) => 1.0,
            (false, _) => 0.05,
        };
        if rootfs_missing {
            let report = reporter(progress, cancel, "Decrypting the root filesystem", 0.05..split);
            nac_firmware::extract_rootfs(&package, &key, &image.rootfs, report)
                .map_err(extracting("extracting the root filesystem from"))?;
        }
        if datastore_missing {
            let report = reporter(progress, cancel, "Decrypting the datastore", split..1.0);
            nac_firmware::extract_datastore(&package, &key, &image.datastore, report)
                .map_err(extracting("extracting the datastore from"))?;
        }
        progress(stage("Ready", 1.0));
        Ok(image)
    }

    /// The firmware's root filesystem and datastore seed; the maps aren't prepared (the
    /// machine doesn't boot with them yet).
    fn unprepared(&self, media: &MediaSet, cache_dir: &Path) -> Vec<FileKind> {
        let Some(firmware) = &media.firmware else { return Vec::new() };
        let image = boot_image(firmware, media.maps.as_ref(), cache_dir);
        let prepared = image.rootfs.is_file() && image.datastore.is_file();
        if prepared { Vec::new() } else { vec![FileKind::Firmware] }
    }
}

/// Where the boot image of `firmware` (and `maps`) is, once prepared into `cache_dir`.
fn boot_image(firmware: &MediaFile, maps: Option<&MediaFile>, cache_dir: &Path) -> BootImage {
    BootImage {
        rootfs: cache_dir.join(ROOTFS),
        datastore: cache_dir.join(seed_file_name()),
        maps: maps.map(|maps| maps.path.clone()),
        version: firmware.version.clone(),
    }
}

/// An extraction's progress callback: reports `stage` with the extraction's progress mapped
/// onto `span` of the whole, at most every 0.2 % so the UI isn't flooded, and stops the
/// extraction once `cancel` is set.
fn reporter<'a>(
    progress: &'a mut dyn FnMut(Progress),
    cancel: &'a AtomicBool,
    stage: &'static str,
    span: Range<f32>,
) -> impl FnMut(nac_firmware::Progress) -> ControlFlow<()> + 'a {
    let mut reported = f32::NEG_INFINITY;
    move |p| {
        let done = p.done as f32 / p.total.max(1) as f32;
        let fraction = span.start + (span.end - span.start) * done;
        if fraction - reported >= 0.002 {
            reported = fraction;
            progress(Progress { stage: stage.into(), fraction });
        }
        if cancel.load(Ordering::SeqCst) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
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
        let inspected = fw.inspect(&license).unwrap();
        assert_eq!(inspected.kind, FileKind::License);
        let renamed = dir.0.join("renamed.key");
        fs::write(&renamed, "MIME-Version: 1.0\n").unwrap();
        assert!(inspected.is_same_media(&fw.inspect(&renamed).unwrap()), "same content");
        fs::write(&renamed, "MIME-Version: 1.0\nother\n").unwrap();
        assert!(!inspected.is_same_media(&fw.inspect(&renamed).unwrap()), "other content");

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

    /// Firmware for an update package that isn't there: only what is prepared can be used.
    fn absent_firmware(dir: &Path) -> MediaSet {
        let mut media = MediaSet::default();
        let firmware = MediaFile::new(dir.join("absent.tar"), FileKind::Firmware);
        media.add(MediaFile { version: Some("21.08".into()), ..firmware });
        media
    }

    #[test]
    fn a_prepared_firmware_is_reused() {
        let dir = TempDir::new("reuse");
        fs::write(dir.0.join(ROOTFS), "image").unwrap();
        fs::write(dir.0.join(seed_file_name()), "seed").unwrap();
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let mut last = None;
        let media = absent_firmware(&dir.0);
        let image =
            fw.prepare(&media, &dir.0, &mut |p| last = Some(p), &AtomicBool::new(false)).unwrap();
        assert_eq!(image.rootfs, dir.0.join(ROOTFS));
        assert_eq!(image.datastore, dir.0.join(seed_file_name()));
        assert_eq!(image.version.as_deref(), Some("21.08"));
        assert_eq!(last.unwrap().fraction, 1.0);
    }

    #[test]
    fn unprepared_names_the_firmware_while_its_files_are_missing() {
        let dir = TempDir::new("unprepared");
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let mut media = absent_firmware(&dir.0);
        assert_eq!(fw.unprepared(&MediaSet::default(), &dir.0), []);
        assert_eq!(fw.unprepared(&media, &dir.0), [FileKind::Firmware]);
        fs::write(dir.0.join(ROOTFS), "image").unwrap();
        fs::write(dir.0.join(seed_file_name()), "seed").unwrap();
        assert_eq!(fw.unprepared(&media, &dir.0), []);
        // Nothing is prepared of maps: a map package that is gone doesn't hold up the boot.
        media.add(MediaFile::new(dir.0.join("absent-maps.tar"), FileKind::Maps));
        assert_eq!(fw.unprepared(&media, &dir.0), []);
    }

    #[test]
    fn a_missing_or_outdated_datastore_is_prepared_from_the_package() {
        let dir = TempDir::new("no-datastore");
        fs::write(dir.0.join(ROOTFS), "image").unwrap();
        // A seed of another definition doesn't count.
        fs::write(dir.0.join("datastore-00000000.tar"), "old seed").unwrap();
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let media = absent_firmware(&dir.0);
        let error = fw.prepare(&media, &dir.0, &mut |_| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(matches!(error, FirmwareError::Package { action: "reading", .. }), "{error:?}");
    }
}
