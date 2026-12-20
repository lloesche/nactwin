//! [`Firmware`] on top of the `nac-firmware` crate: real update packages, real keys, the root
//! filesystem images, the update system seed, the update medium and the persistence's resource
//! package decrypted into the firmware's cache directory, and the map image of a map update into
//! the maps' one.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};

use nac_firmware::{
    Artifact, DecryptionKey, KeySource, PackageKind, Sha256Digest, UpdatePackage, smime,
};
use nac_image::maps::{image_file_name, is_image_file};
use nac_image::theme::{self, ThemeTable};
use nac_link::Stop;

use super::{
    BootImage, CacheDirs, FileKind, Firmware, FirmwareError, MediaFile, MediaSet, Progress,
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
        cache: &CacheDirs,
        progress: &mut dyn FnMut(Progress),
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
            let mut progress = scaled(progress, 0.0..split);
            self.prepare_firmware(
                firmware,
                media.key.as_ref(),
                &missing.firmware,
                cache,
                &mut progress,
                cancel,
            )?;
        }
        if let (Some(maps), Some(path), true) = (&media.maps, &image.maps, missing.maps) {
            let mut progress = scaled(progress, split..1.0);
            prepare_maps(maps, path, &mut progress, cancel)?;
        }
        if let Some(maps) = &image.maps {
            prune_map_cache(maps);
        }
        image.themes = load_cached_themes(&image.medium, cache, cancel)?;
        let stage = if missing.is_empty() { "Using the prepared firmware" } else { "Ready" };
        progress(Progress { stage: stage.into(), fraction: 1.0 });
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
    /// Extracts the firmware's `artifacts` into the cache.
    fn prepare_firmware(
        &self,
        firmware: &MediaFile,
        key: Option<&MediaFile>,
        artifacts: &[Artifact],
        cache: &CacheDirs,
        progress: &mut dyn FnMut(Progress),
        cancel: &Stop,
    ) -> Result<(), FirmwareError> {
        let stage = |stage: &str, fraction| Progress { stage: stage.into(), fraction };
        progress(stage("Reading the update package", 0.0));
        let package = UpdatePackage::open(&firmware.path)
            .map_err(package_error("reading", &firmware.path))?;
        check(cancel)?;

        progress(stage("Loading the decryption key", 0.02));
        let source = match key {
            Some(key) => KeySource::File(key.path.clone()),
            None => KeySource::Upstream { cache_dir: self.key_cache.clone() },
        };
        let key = source
            .load(package.info())
            .map_err(package_error("loading the decryption key for", &firmware.path))?;
        check(cancel)?;

        std::fs::create_dir_all(&cache.firmware)
            .map_err(|source| FirmwareError::Io { path: cache.firmware.clone(), source })?;
        let total: f32 = artifacts.iter().map(|artifact| artifact.share()).sum();
        let mut start = 0.05;
        for &artifact in artifacts {
            let end = start + 0.95 * artifact.share() / total.max(f32::EPSILON);
            let stage = format!("Decrypting {}", artifact.description());
            let report = reporter(progress, cancel, stage, start..end.min(1.0));
            artifact.extract(&package, &key, &artifact_path(cache, artifact), report).map_err(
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

/// `progress` with its fractions mapped onto `span`.
fn scaled<'a>(
    progress: &'a mut dyn FnMut(Progress),
    span: Range<f32>,
) -> impl FnMut(Progress) + 'a {
    move |p: Progress| {
        let fraction = span.start + (span.end - span.start) * p.fraction;
        progress(Progress { stage: p.stage, fraction });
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
) -> impl FnOnce(nac_firmware::Error) -> FirmwareError {
    let action = action.into();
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
        let image = fw.prepare(&media, &cache, &mut |p| last = Some(p), &Stop::default()).unwrap();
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
            .prepare(&media, &cache, &mut |p| stages.push(p.stage), &Stop::default())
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
