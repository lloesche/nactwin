//! [`Firmware`] on top of the `nac-firmware` crate: real update packages, real keys, the root
//! filesystem images, the update system seed, the update medium and the persistence's resource
//! package decrypted into the firmware's cache directory, and the map image of a map update into
//! the maps' one.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};

use nac_firmware::{
    Artifact, DecryptionKey, KeySource, PackageKind, Sha256Digest, UpdatePackage, key, smime,
};
use nac_image::maps::{image_file_name, is_image_file};
use nac_image::theme::{self, ThemeTable};
use nac_link::Stop;

use super::{
    BootImage, CacheDirs, FileKind, Firmware, FirmwareError, MediaFile, MediaSet, PrepareEvent,
    Progress,
};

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
        if is_tar(path).map_err(io_error)? {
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
            return Ok(MediaFile {
                media_id: Some(info.media_id.clone()),
                version: Some(info.version.clone()),
                downgrades_allowed,
                ..MediaFile::new(path, kind)
            });
        }
        // Recognise keys and unit licenses purely by content, regardless of filename:
        // a PEM RSA private key may be either an update enc-key or a unit's device key (decided
        // during preparation), and a unit license is a signed S/MIME message wrapping EnvelopedData.
        let bytes = match key::read_capped(path, "key or license") {
            Ok(bytes) => bytes,
            Err(nac_firmware::Error::Io(source)) => return Err(io_error(source)),
            Err(_) => return Err(FirmwareError::Unrecognised { path: path.to_owned() }),
        };
        if DecryptionKey::from_pem_bytes(&bytes).is_ok() {
            return Ok(MediaFile::new(path, FileKind::Key));
        }
        if smime::is_signed_envelope(&bytes) {
            let digest = Some(Sha256Digest::of(&bytes).to_string());
            return Ok(MediaFile { digest, ..MediaFile::new(path, FileKind::License) });
        }
        Err(FirmwareError::Unrecognised { path: path.to_owned() })
    }

    fn prepare(
        &self,
        media: &MediaSet,
        cache: &CacheDirs,
        report: &mut dyn FnMut(PrepareEvent),
        cancel: &Stop,
    ) -> Result<BootImage, FirmwareError> {
        let firmware = media.firmware.as_ref().ok_or(FirmwareError::NoFirmware)?;
        let mut image = boot_image(firmware, media.maps.as_ref(), cache);
        let missing = Missing::of(&image, cache);
        // The packages' sizes tell how the work divides.
        let share = |missing: bool, path: &Path| {
            if missing { std::fs::metadata(path).map_or(1, |m| m.len().max(1)) as f32 } else { 0.0 }
        };
        let firmware_share = share(!missing.firmware.is_empty(), &firmware.path);
        let maps_share = media.maps.as_ref().map_or(0.0, |maps| share(missing.maps, &maps.path));
        let split = firmware_share / (firmware_share + maps_share).max(f32::EPSILON);
        if !missing.firmware.is_empty() {
            let mut fw_report = scaled_events(report, 0.0..split);
            self.prepare_firmware(media, &missing.firmware, cache, &mut fw_report, cancel)?;
        }
        if let (Some(maps), Some(path), true) = (&media.maps, &image.maps, missing.maps) {
            let mut map_progress = |p| report(PrepareEvent::Progress(scale(p, split..1.0)));
            prepare_maps(maps, path, &mut map_progress, cancel)?;
        }
        if let Some(maps) = &image.maps {
            prune_map_cache(maps);
        }
        image.themes = load_cached_themes(&image.medium, cache, cancel)?;
        let stage = if missing.is_empty() { "Using the prepared firmware" } else { "Ready" };
        report(PrepareEvent::Progress(Progress { stage: stage.into(), fraction: 1.0 }));
        Ok(image)
    }

    /// The firmware's files ([`BootImage::firmware_files`]) and the map image, each where it
    /// is missing from the cache.
    fn unprepared(&self, media: &MediaSet, cache: &CacheDirs) -> Vec<FileKind> {
        let Some(firmware) = &media.firmware else { return Vec::new() };
        let missing = Missing::of(&boot_image(firmware, media.maps.as_ref(), cache), cache);
        [(FileKind::Firmware, !missing.firmware.is_empty()), (FileKind::Maps, missing.maps)]
            .into_iter()
            .filter_map(|(kind, missing)| missing.then_some(kind))
            .collect()
    }
}

/// Where the boot image of `firmware` (and `maps`) is, once prepared into `cache`.
fn boot_image(firmware: &MediaFile, maps: Option<&MediaFile>, cache: &CacheDirs) -> BootImage {
    let artifact = |artifact| artifact_path(cache, artifact);
    BootImage {
        rootfs: artifact(Artifact::Rootfs),
        test_software: artifact(Artifact::TestSoftware),
        update_system: artifact(Artifact::UpdateSystem),
        medium: artifact(Artifact::Medium),
        resources: artifact(Artifact::Resources),
        maps: maps.map(|maps| cache.maps.join(map_image_name(maps))),
        version: firmware.version.clone(),
        themes: None,
    }
}

/// Loads (or extracts once and caches beside `medium.img`) the firmware's UI theme defining
/// colours. Non-cancellation failures warn and fall back to `None` so booting is never blocked.
fn load_cached_themes(
    medium: &Path,
    cache: &CacheDirs,
    cancel: &Stop,
) -> Result<Option<ThemeTable>, FirmwareError> {
    let cache_file = cache.firmware.join(theme::cache_file_name(medium));
    match theme::load_or_extract(medium, &cache_file, || cancel.is_stopped()) {
        Ok(table) if !table.is_empty() => Ok(Some(table)),
        Ok(_) => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Err(FirmwareError::Cancelled),
        Err(err) => {
            log::warn!("could not read cluster theme colours from {}: {err}", medium.display());
            Ok(None)
        }
    }
}

/// Where a firmware's `artifact` is kept in `cache`.
fn artifact_path(cache: &CacheDirs, artifact: Artifact) -> PathBuf {
    cache.firmware.join(artifact.file_name())
}

/// What of a boot image is missing from the cache. Each file is written atomically: what is
/// there is complete and verified.
struct Missing {
    /// The firmware's artifacts to extract.
    firmware: Vec<Artifact>,
    /// Whether the map image is to be made.
    maps: bool,
}

impl Missing {
    fn of(image: &BootImage, cache: &CacheDirs) -> Self {
        let firmware = Artifact::ALL
            .into_iter()
            .filter(|&artifact| !artifact_path(cache, artifact).is_file())
            .collect();
        let maps = image.maps.as_ref().is_some_and(|maps| !maps.is_file());
        Missing { firmware, maps }
    }

    fn is_empty(&self) -> bool {
        self.firmware.is_empty() && !self.maps
    }
}

impl PackageFirmware {
    /// Extracts the firmware's `artifacts` into the cache, emitting progress and any key-resolution
    /// notice through `report`.
    fn prepare_firmware(
        &self,
        media: &MediaSet,
        artifacts: &[Artifact],
        cache: &CacheDirs,
        report: &mut dyn FnMut(PrepareEvent),
        cancel: &Stop,
    ) -> Result<(), FirmwareError> {
        let firmware = media.firmware.as_ref().ok_or(FirmwareError::NoFirmware)?;
        let stage = |stage: &str, fraction| {
            PrepareEvent::Progress(Progress { stage: stage.into(), fraction })
        };
        report(stage("Reading the update package", 0.0));
        let package = UpdatePackage::open(&firmware.path)
            .map_err(package_error("reading", &firmware.path))?;
        check(cancel)?;

        report(stage("Loading the decryption key", 0.02));
        let (key, notice) =
            resolve_key(&package, media.key.as_ref(), media.license.as_ref(), &self.key_cache)?;
        if let Some(message) = notice {
            report(stage(&message, 0.04));
            report(PrepareEvent::Notice(message));
        }
        check(cancel)?;

        std::fs::create_dir_all(&cache.firmware)
            .map_err(|source| FirmwareError::Io { path: cache.firmware.clone(), source })?;
        let total: f32 = artifacts.iter().map(|artifact| artifact.share()).sum();
        let mut start = 0.05;
        let mut progress = |p| report(PrepareEvent::Progress(p));
        for &artifact in artifacts {
            let end = start + 0.95 * artifact.share() / total.max(f32::EPSILON);
            let label = format!("Decrypting {}", artifact.description());
            let cb = reporter(&mut progress, cancel, label, start..end.min(1.0));
            artifact.extract(&package, &key, &artifact_path(cache, artifact), cb).map_err(
                extraction_error(
                    format!("extracting {} from", artifact.description()),
                    &firmware.path,
                ),
            )?;
            start = end;
        }
        Ok(())
    }
}

/// Resolves the firmware decryption key for `package`.
///
/// When a PEM key was dropped, resolution order is deterministic:
/// 1. Try it directly as the package's `enc-key` (probing an encrypted payload header).
/// 2. Only if that does not open the package, and a unit license was also dropped, try it as the
///    unit's device key to unwrap the license in memory for this run (never persisted).
/// 3. If no PEM key was dropped, fall back to the published upstream key cache.
///
/// Uses [`key::read_capped`] and the byte-level `nac-firmware` constructors so dropped key and
/// license paths never enter error messages or logs.
fn resolve_key(
    package: &UpdatePackage,
    key_file: Option<&MediaFile>,
    license: Option<&MediaFile>,
    key_cache: &Path,
) -> Result<(DecryptionKey, Option<String>), FirmwareError> {
    let wrap = package_error("loading the decryption key for", package.path());
    let Some(key_file) = key_file else {
        let source = KeySource::Upstream { cache_dir: key_cache.to_owned() };
        return Ok((source.load(package.info()).map_err(wrap)?, None));
    };
    let version = short_version(&package.info().version);
    let key_bytes = key::read_capped(&key_file.path, "key file").map_err(&wrap)?;
    let candidate = DecryptionKey::from_pem_bytes(&key_bytes).map_err(&wrap)?;
    drop(key_bytes);
    if package.key_opens(&candidate).map_err(&wrap)? {
        let notice = format!("update key recognised; key for {version}");
        return Ok((candidate, Some(notice)));
    }
    let Some(license_file) = license else {
        return Err(wrap(nac_firmware::Error::WrongKey));
    };
    let license_bytes = key::read_capped(&license_file.path, "unit license").map_err(&wrap)?;
    let unwrapped = DecryptionKey::from_license(&license_bytes, &candidate).map_err(&wrap)?;
    drop(license_bytes);
    if !package.key_opens(&unwrapped).map_err(&wrap)? {
        return Err(FirmwareError::LicenseKeyMismatch { version: version.to_owned() });
    }
    let notice = format!("device key recognised; license opened; key for {version}");
    Ok((unwrapped, Some(notice)))
}

/// The dotted release version without product/revision suffix: `21.08.90.52_NAC-r0` → `21.08.90.52`.
fn short_version(version: &str) -> &str {
    version.split('_').next().unwrap_or(version)
}

/// Builds the map image of the map update `maps` at `out`.
fn prepare_maps(
    maps: &MediaFile,
    out: &Path,
    progress: &mut dyn FnMut(Progress),
    cancel: &Stop,
) -> Result<(), FirmwareError> {
    progress(Progress { stage: "Reading the map update".into(), fraction: 0.0 });
    let package = UpdatePackage::open(&maps.path).map_err(package_error("reading", &maps.path))?;
    check(cancel)?;
    let folder = out.parent().expect("the image is in the cache");
    std::fs::create_dir_all(folder)
        .map_err(|source| FirmwareError::Io { path: folder.to_owned(), source })?;
    let report = reporter(progress, cancel, "Installing the maps".into(), 0.0..1.0);
    nac_firmware::extract_maps(&package, out, report)
        .map_err(extraction_error("installing the maps from", &maps.path))?;
    Ok(())
}

/// Removes what the map image `keep` leaves stale in its folder, the maps' cache: the other map
/// images (of other map updates, or made another way) and the temporary files of writes that
/// were cut short. A file that can't be removed, such as an image a running emulator holds open
/// on Windows, is left for a later run.
fn prune_map_cache(keep: &Path) {
    let (Some(folder), Some(keep)) = (keep.parent(), keep.file_name()) else { return };
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let stale = name != keep && name.to_str().is_some_and(is_image_file);
        if !stale || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        match std::fs::remove_file(&path) {
            Ok(()) => log::info!("removed the stale {}", path.display()),
            Err(error) => log::info!("keeping the stale {} for now: {error}", path.display()),
        }
    }
}

/// The map image's file name for the map update `maps`.
fn map_image_name(maps: &MediaFile) -> String {
    image_file_name(maps.media_id.as_deref().unwrap_or(&maps.file_name()))
}

/// Maps `p`'s fraction onto `span`.
fn scale(p: Progress, span: Range<f32>) -> Progress {
    let fraction = span.start + (span.end - span.start) * p.fraction;
    Progress { stage: p.stage, fraction }
}

/// `report` with progress fractions mapped onto `span` and notices forwarded verbatim.
fn scaled_events<'a>(
    report: &'a mut dyn FnMut(PrepareEvent),
    span: Range<f32>,
) -> impl FnMut(PrepareEvent) + 'a {
    move |event| match event {
        PrepareEvent::Progress(p) => report(PrepareEvent::Progress(scale(p, span.clone()))),
        PrepareEvent::Notice(text) => report(PrepareEvent::Notice(text)),
    }
}

/// An extraction's error: cancelled, or what failed doing `action` with the package at `path`.
fn extraction_error(
    action: impl Into<Cow<'static, str>>,
    path: &Path,
) -> impl FnOnce(nac_firmware::Error) -> FirmwareError {
    move |error| match error {
        nac_firmware::Error::Cancelled => FirmwareError::Cancelled,
        error => package_error(action, path)(error),
    }
}

/// An extraction's progress callback: reports `stage` with the extraction's progress mapped
/// onto `span` of the whole, at most every 0.2 % so the UI isn't flooded, and stops the
/// extraction once `cancel` is set.
fn reporter<'a>(
    progress: &'a mut dyn FnMut(Progress),
    cancel: &'a Stop,
    stage: String,
    span: Range<f32>,
) -> impl FnMut(nac_firmware::Progress) -> ControlFlow<()> + 'a {
    let mut reported = f32::NEG_INFINITY;
    move |p| {
        let done = p.done as f32 / p.total.max(1) as f32;
        let fraction = span.start + (span.end - span.start) * done;
        if fraction - reported >= 0.002 {
            reported = fraction;
            progress(Progress { stage: stage.clone(), fraction });
        }
        if cancel.is_stopped() { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    }
}

fn check(cancel: &Stop) -> Result<(), FirmwareError> {
    if cancel.is_stopped() { Err(FirmwareError::Cancelled) } else { Ok(()) }
}

/// Wraps an error of `nac-firmware` while doing `action` with the package at `path`.
fn package_error(
    action: impl Into<Cow<'static, str>>,
    path: &Path,
) -> impl Fn(nac_firmware::Error) -> FirmwareError {
    let action = action.into();
    let path = path.to_owned();
    move |source| FirmwareError::Package {
        action: action.clone(),
        path: path.clone(),
        source: Box::new(source),
    }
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
    fn recognises_keys_and_licenses_by_content_and_rejects_unknown_files() {
        use nac_firmware::testutil::{
            LengthForm, device_key_pem, key_pem, license, signed_message,
        };

        let dir = TempDir::new("inspect");
        let fw = PackageFirmware::new(dir.0.join("keys"));

        let notes = dir.0.join("notes.txt");
        fs::write(&notes, "hello").unwrap();
        assert!(matches!(fw.inspect(&notes), Err(FirmwareError::Unrecognised { .. })));

        // Recognised purely by content, without .key or .pem extensions.
        let enc_key = dir.0.join("arbitrary_enc_file");
        fs::write(&enc_key, key_pem()).unwrap();
        assert_eq!(fw.inspect(&enc_key).unwrap().kind, FileKind::Key);

        let dev_key = dir.0.join("unit_device_blob");
        fs::write(&dev_key, device_key_pem()).unwrap();
        assert_eq!(fw.inspect(&dev_key).unwrap().kind, FileKind::Key);

        let unit_license = dir.0.join("license_without_ext");
        fs::write(&unit_license, license(&key_pem(), LengthForm::Minimal)).unwrap();
        let inspected = fw.inspect(&unit_license).unwrap();
        assert_eq!(inspected.kind, FileKind::License);
        assert!(inspected.digest.is_some());

        // Plain MIME email and signed INI (not wrapping EnvelopedData) are rejected.
        let plain_mime = dir.0.join("mail.key");
        fs::write(&plain_mime, "MIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nhi").unwrap();
        assert!(matches!(fw.inspect(&plain_mime), Err(FirmwareError::Unrecognised { .. })));

        let signed_ini = dir.0.join("MediaVersion.ini");
        fs::write(&signed_ini, signed_message("[MediaHeader]\r\n")).unwrap();
        assert!(matches!(fw.inspect(&signed_ini), Err(FirmwareError::Unrecognised { .. })));

        // Oversized files are rejected cleanly without loading the whole file.
        let huge = dir.0.join("huge.bin");
        fs::write(&huge, vec![b'A'; 64 * 1024 + 16]).unwrap();
        assert!(matches!(fw.inspect(&huge), Err(FirmwareError::Unrecognised { .. })));

        let garbage = dir.0.join("garbage.key");
        fs::write(&garbage, "not a key").unwrap();
        assert!(matches!(fw.inspect(&garbage), Err(FirmwareError::Unrecognised { .. })));

        let missing = dir.0.join("missing.tar");
        assert!(matches!(fw.inspect(&missing), Err(FirmwareError::Io { .. })));
    }

    #[test]
    fn resolves_dropped_enc_key_or_device_key_with_license_in_memory() {
        use nac_firmware::testutil::{
            LengthForm, TestPackage, device_key_pem, key_pem, license, other_key_pem,
        };

        let dir = TempDir::new("resolve-keys");
        let key_cache = dir.0.join("keys");
        let pkg_path = TestPackage::firmware_version("21.08.90.52_NAC-r0", b"synthetic rootfs", 2)
            .write(&dir.0);
        let package = UpdatePackage::open(&pkg_path).unwrap();

        let enc_path = dir.0.join("dropped_enc");
        fs::write(&enc_path, key_pem()).unwrap();
        let dev_path = dir.0.join("dropped_device");
        fs::write(&dev_path, device_key_pem()).unwrap();
        let wrong_path = dir.0.join("dropped_wrong");
        fs::write(&wrong_path, other_key_pem()).unwrap();
        let lic_path = dir.0.join("dropped_license");
        fs::write(&lic_path, license(&key_pem(), LengthForm::FourBytes)).unwrap();
        let mismatched_lic_path = dir.0.join("mismatched_license");
        fs::write(&mismatched_lic_path, license(&other_key_pem(), LengthForm::Minimal)).unwrap();

        let enc_media = MediaFile::new(&enc_path, FileKind::Key);
        let dev_media = MediaFile::new(&dev_path, FileKind::Key);
        let wrong_media = MediaFile::new(&wrong_path, FileKind::Key);
        let lic_media = MediaFile::new(&lic_path, FileKind::License);
        let mismatched_lic = MediaFile::new(&mismatched_lic_path, FileKind::License);

        // 1. Direct enc-key opens the package without needing the license.
        let (resolved, notice) = resolve_key(&package, Some(&enc_media), None, &key_cache).unwrap();
        assert!(package.key_opens(&resolved).unwrap());
        assert_eq!(notice.as_deref(), Some("update key recognised; key for 21.08.90.52"));

        // 2. Device key + license unwraps the enc-key in memory and never touches key_cache.
        let (resolved, notice) =
            resolve_key(&package, Some(&dev_media), Some(&lic_media), &key_cache).unwrap();
        assert!(package.key_opens(&resolved).unwrap());
        assert_eq!(
            notice.as_deref(),
            Some("device key recognised; license opened; key for 21.08.90.52")
        );
        assert!(!key_cache.exists(), "derived key must not be persisted to key_cache");

        // 3. Wrong key + license fails with distinct WrongDeviceKey (and no key path in message).
        let err =
            resolve_key(&package, Some(&wrong_media), Some(&lic_media), &key_cache).unwrap_err();
        assert!(
            matches!(err, FirmwareError::Package { ref source, .. } if matches!(**source, nac_firmware::Error::WrongDeviceKey)),
            "{err:?}"
        );
        assert!(!err.to_string().contains("dropped_wrong"));

        // 4. Device key alone (without license) fails with WrongKey.
        let err = resolve_key(&package, Some(&dev_media), None, &key_cache).unwrap_err();
        assert!(
            matches!(err, FirmwareError::Package { ref source, .. } if matches!(**source, nac_firmware::Error::WrongKey)),
            "{err:?}"
        );

        // 5. Device key opens license for a different firmware version -> dedicated mismatch error.
        let err =
            resolve_key(&package, Some(&dev_media), Some(&mismatched_lic), &key_cache).unwrap_err();
        assert!(
            matches!(err, FirmwareError::LicenseKeyMismatch { ref version } if version == "21.08.90.52"),
            "{err:?}"
        );

        // 6. Missing key file never leaks the key path in the error or its source chain.
        let vanished = MediaFile::new(dir.0.join("secret_device_key_path"), FileKind::Key);
        let err = resolve_key(&package, Some(&vanished), Some(&lic_media), &key_cache).unwrap_err();
        assert!(!err.to_string().contains("secret_device_key_path"), "{err}");
        if let Some(src) = std::error::Error::source(&err) {
            assert!(!src.to_string().contains("secret_device_key_path"), "{src}");
        }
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
        assert!(
            matches!(&error, FirmwareError::Package { action, .. } if action == "reading"),
            "{error:?}"
        );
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

    fn cache(dir: &Path) -> CacheDirs {
        CacheDirs { firmware: dir.join("firmware"), maps: dir.join("maps") }
    }

    /// The firmware's prepared files in `cache`.
    fn prepared_firmware(cache: &CacheDirs) {
        fs::create_dir_all(&cache.firmware).unwrap();
        for artifact in Artifact::ALL {
            fs::write(artifact_path(cache, artifact), artifact.name()).unwrap();
        }
    }

    #[test]
    fn a_prepared_firmware_is_reused() {
        let dir = TempDir::new("reuse");
        let cache = cache(&dir.0);
        prepared_firmware(&cache);
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let mut last = None;
        let media = absent_firmware(&dir.0);
        let image = fw
            .prepare(
                &media,
                &cache,
                &mut |ev| {
                    if let PrepareEvent::Progress(p) = ev {
                        last = Some(p);
                    }
                },
                &Stop::default(),
            )
            .unwrap();
        assert_eq!(image.rootfs, cache.firmware.join("rootfs.ubifs"));
        assert_eq!(image.medium, artifact_path(&cache, Artifact::Medium));
        assert_eq!(image.maps, None);
        assert_eq!(image.version.as_deref(), Some("21.08"));
        assert_eq!(last.unwrap().fraction, 1.0);
    }

    #[test]
    fn a_missing_or_outdated_medium_is_prepared_from_the_package() {
        let dir = TempDir::new("no-medium");
        let cache = cache(&dir.0);
        prepared_firmware(&cache);
        fs::remove_file(artifact_path(&cache, Artifact::Medium)).unwrap();
        // A medium of another definition doesn't count.
        fs::write(cache.firmware.join("medium-00000000.img"), "old medium").unwrap();
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let media = absent_firmware(&dir.0);
        let error = fw.prepare(&media, &cache, &mut |_| {}, &Stop::default()).unwrap_err();
        assert!(
            matches!(&error, FirmwareError::Package { action, .. } if action == "reading"),
            "{error:?}"
        );
    }

    /// A map update that isn't there, of media `0023`.
    fn absent_maps(dir: &Path) -> MediaFile {
        MediaFile {
            media_id: Some("0023".into()),
            version: Some("28.0.0-r0".into()),
            ..MediaFile::new(dir.join("maps.tar"), FileKind::Maps)
        }
    }

    #[test]
    fn map_images_are_kept_by_map_update_and_reused() {
        let dir = TempDir::new("maps-reuse");
        let cache = cache(&dir.0);
        prepared_firmware(&cache);
        let image_path = cache.maps.join(image_file_name("0023"));
        fs::create_dir_all(&cache.maps).unwrap();
        fs::write(&image_path, "image").unwrap();
        let mut media = absent_firmware(&dir.0);
        media.add(absent_maps(&dir.0));
        // The image of another map update, which the one in use makes stale.
        let other = cache.maps.join(image_file_name("0024"));
        fs::write(&other, "other").unwrap();
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let image = fw.prepare(&media, &cache, &mut |_| {}, &Stop::default()).unwrap();
        assert_eq!(image.maps, Some(image_path));
        assert!(!other.exists());
    }

    #[test]
    fn the_map_cache_keeps_only_the_image_in_use() {
        let dir = TempDir::new("maps-prune");
        let file = |name: &str| {
            let path = dir.0.join(name);
            fs::write(&path, name).unwrap();
            path
        };
        let keep = file("maps-0023-0000000a.img");
        let stale = [
            file("maps-0023-0000000b.img"),
            file("maps-0024-0000000a.img"),
            file("maps-0023-0000000a.img.1234-0.partial"),
        ];
        let unrelated = file("notes.txt");
        fs::create_dir(dir.0.join("maps-folder.img")).unwrap();
        prune_map_cache(&keep);
        assert!(keep.exists() && unrelated.exists() && dir.0.join("maps-folder.img").is_dir());
        assert!(stale.iter().all(|path| !path.exists()));
    }

    /// On Windows, an image a running emulator has open can't be removed: it stays, and the
    /// rest goes.
    #[cfg(windows)]
    #[test]
    fn map_images_in_use_are_left_in_the_cache() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TempDir::new("maps-in-use");
        let keep = dir.0.join("maps-0023-0000000a.img");
        let in_use = dir.0.join("maps-0022-0000000a.img");
        let stale = dir.0.join("maps-0023-0000000a.img.1-0.partial");
        for path in [&keep, &in_use, &stale] {
            fs::write(path, "image").unwrap();
        }
        // Shared for reading only, as QEMU opens a read-only disk.
        let open = fs::OpenOptions::new().read(true).share_mode(1).open(&in_use).unwrap();
        prune_map_cache(&keep);
        assert!(in_use.exists() && !stale.exists());
        drop(open);
        prune_map_cache(&keep);
        assert!(!in_use.exists());
    }

    #[test]
    fn a_missing_map_image_is_made_from_the_map_update() {
        let dir = TempDir::new("maps-missing");
        let cache = cache(&dir.0);
        prepared_firmware(&cache);
        let mut media = absent_firmware(&dir.0);
        media.add(absent_maps(&dir.0));
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let mut stages = Vec::new();
        let error = fw
            .prepare(
                &media,
                &cache,
                &mut |ev| {
                    if let PrepareEvent::Progress(p) = ev {
                        stages.push(p.stage);
                    }
                },
                &Stop::default(),
            )
            .unwrap_err();
        assert!(
            matches!(&error, FirmwareError::Package { action, path, .. }
                if action == "reading" && path.ends_with("maps.tar")),
            "{error:?}"
        );
        assert_eq!(stages, ["Reading the map update"], "the firmware is ready");
    }

    #[test]
    fn unprepared_names_what_is_missing_from_the_cache() {
        let dir = TempDir::new("unprepared");
        let cache = cache(&dir.0);
        let fw = PackageFirmware::new(dir.0.join("keys"));
        let mut media = absent_firmware(&dir.0);
        assert_eq!(fw.unprepared(&MediaSet::default(), &cache), []);
        assert_eq!(fw.unprepared(&media, &cache), [FileKind::Firmware]);
        prepared_firmware(&cache);
        assert_eq!(fw.unprepared(&media, &cache), []);
        media.add(absent_maps(&dir.0));
        assert_eq!(fw.unprepared(&media, &cache), [FileKind::Maps]);
        fs::create_dir_all(&cache.maps).unwrap();
        fs::write(cache.maps.join(image_file_name("0023")), "image").unwrap();
        assert_eq!(fw.unprepared(&media, &cache), []);
    }
}
