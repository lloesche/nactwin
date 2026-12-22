//! What the app needs from the firmware side: recognise dropped files and turn an update
//! package into something the emulator can boot.
//!
//! [`Firmware`] is what the app needs; [`PackageFirmware`] provides it with the `nac-firmware`
//! crate (update packages, decryption keys, extracting the root filesystem).

mod package;

use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};

use nac_image::theme::ThemeTable;
use nac_link::Stop;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use package::PackageFirmware;

/// What a dropped file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    /// A firmware update package (tarball with the update media).
    Firmware,
    /// A map update package.
    Maps,
    /// A key for decrypting an update package: either the package's own `enc-key` or a unit's
    /// device key (`ovip_rsa_2048.key`), decided by trying during preparation.
    Key,
    /// A unit's update license: the update key, encrypted for one particular head unit. When a
    /// matching device key is also dropped for the run, the license is opened in memory to obtain
    /// the package's `enc-key`; otherwise the app fetches the published key for the version.
    License,
}

impl fmt::Display for FileKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            FileKind::Firmware => "firmware update",
            FileKind::Maps => "map update",
            FileKind::Key => "key",
            FileKind::License => "unit license",
        })
    }
}

impl FileKind {
    pub const ALL: [FileKind; 4] =
        [FileKind::Firmware, FileKind::Maps, FileKind::Key, FileKind::License];
}

/// A recognised file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaFile {
    pub path: PathBuf,
    pub kind: FileKind,
    /// The update media's id (for keys: the media they belong to), if known.
    pub media_id: Option<String>,
    /// The package's version, if known.
    pub version: Option<String>,
    /// The SHA-256 of a file small enough to be read whole (a license), which tells it apart
    /// where it has no media and version.
    #[serde(default)]
    pub digest: Option<String>,
    /// A firmware update that may replace a newer firmware (see
    /// [`crate::installed::check_update`]).
    #[serde(default)]
    pub downgrades_allowed: bool,
}

impl MediaFile {
    /// A file of `kind` at `path`, nothing else known about it.
    pub fn new(path: impl Into<PathBuf>, kind: FileKind) -> Self {
        MediaFile {
            path: path.into(),
            kind,
            media_id: None,
            version: None,
            digest: None,
            downgrades_allowed: false,
        }
    }

    pub fn file_name(&self) -> String {
        file_name(&self.path)
    }

    /// Whether `other` is the same media: the same update media and version where they are
    /// known (a package copied elsewhere is still the same), else the same content where that
    /// is known, else the same file name.
    pub fn is_same_media(&self, other: &MediaFile) -> bool {
        let identity = |file: &MediaFile| {
            (file.media_id.is_some() || file.version.is_some())
                .then(|| (file.media_id.clone(), file.version.clone()))
        };
        self.kind == other.kind
            && match ((identity(self), &self.digest), (identity(other), &other.digest)) {
                ((Some(this), _), (Some(that), _)) => this == that,
                ((None, Some(this)), (None, Some(that))) => this == that,
                ((None, None), (None, None)) => self.file_name() == other.file_name(),
                _ => false,
            }
    }
}

/// What the file is, with its version (or media) where known: `firmware update 21.08.90.52`.
impl fmt::Display for MediaFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.version, &self.media_id) {
            (Some(version), _) => write!(f, "{} {version}", self.kind),
            (None, Some(id)) => write!(f, "{}, media {id}", self.kind),
            (None, None) => write!(f, "{}", self.kind),
        }
    }
}

/// A path's file name for display, or the whole path if it has none.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// A set of media, one file of each kind at most: the files given to the app, or what is
/// installed on a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaSet {
    pub firmware: Option<MediaFile>,
    pub maps: Option<MediaFile>,
    pub key: Option<MediaFile>,
    pub license: Option<MediaFile>,
}

impl MediaSet {
    /// Adds a file, replacing one of the same kind. Returns the replaced file.
    pub fn add(&mut self, file: MediaFile) -> Option<MediaFile> {
        self.slot(file.kind).replace(file)
    }

    /// Takes out the file of `kind`.
    pub fn remove(&mut self, kind: FileKind) -> Option<MediaFile> {
        self.slot(kind).take()
    }

    fn slot(&mut self, kind: FileKind) -> &mut Option<MediaFile> {
        match kind {
            FileKind::Firmware => &mut self.firmware,
            FileKind::Maps => &mut self.maps,
            FileKind::Key => &mut self.key,
            FileKind::License => &mut self.license,
        }
    }

    /// The files, in the order of [`FileKind::ALL`].
    pub fn files(&self) -> impl Iterator<Item = &MediaFile> {
        FileKind::ALL.into_iter().filter_map(|kind| self.get(kind))
    }

    /// These media with `over`'s files in place of theirs.
    pub fn overlaid(&self, over: &MediaSet) -> MediaSet {
        let mut set = self.clone();
        for file in over.files() {
            set.add(file.clone());
        }
        set
    }

    /// The file of `kind`, if given.
    pub fn get(&self, kind: FileKind) -> Option<&MediaFile> {
        match kind {
            FileKind::Firmware => self.firmware.as_ref(),
            FileKind::Maps => self.maps.as_ref(),
            FileKind::Key => self.key.as_ref(),
            FileKind::License => self.license.as_ref(),
        }
    }

    /// A stable name for the firmware's cache directory.
    pub fn cache_name(&self) -> Option<String> {
        let firmware = self.firmware.as_ref()?;
        let name = firmware
            .media_id
            .clone()
            .or_else(|| firmware.version.clone())
            .unwrap_or_else(|| firmware.file_name());
        Some(sanitize(&name))
    }
}

/// The files in a line: `firmware update 21.08.90.52, map update 28.0`.
impl fmt::Display for MediaSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, file) in self.files().enumerate() {
            write!(f, "{}{file}", if n == 0 { "" } else { ", " })?;
        }
        Ok(())
    }
}

/// Keeps a name usable as a directory name on every platform.
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' })
        .collect()
}

/// How far the preparation is.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    /// What is happening, e.g. "Decrypting the root filesystem".
    pub stage: String,
    /// Overall progress, 0 to 1.
    pub fraction: f32,
}

/// Live updates reported by [`Firmware::prepare`].
#[derive(Clone, Debug, PartialEq)]
pub enum PrepareEvent {
    /// How far preparation has reached.
    Progress(Progress),
    /// A user-facing note (e.g. how a dropped key and unit license were recognised).
    Notice(String),
}

/// Where prepared images are kept between runs, so a later boot can reuse earlier work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheDirs {
    /// The firmware's own folder: its root filesystem images and seeds.
    pub firmware: PathBuf,
    /// Map images, by map update: shared by every firmware.
    pub maps: PathBuf,
}

/// The result of preparing: what the machine boots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootImage {
    /// The firmware's production root filesystem image.
    pub rootfs: PathBuf,
    /// The test software's root filesystem image.
    pub test_software: PathBuf,
    /// The update system seed: what the machine boots to install the update.
    pub update_system: PathBuf,
    /// The update medium: the update's steps for the update system, with the datastore and
    /// the packages they install.
    pub medium: PathBuf,
    /// The persistence's resource package, which the factory installs on a new unit.
    pub resources: PathBuf,
    /// The map image, if a map update was given.
    pub maps: Option<PathBuf>,
    /// The firmware version, for display.
    pub version: Option<String>,
    /// Touchscreen colour-theme defining colours extracted once per prepared medium (`None` when
    /// absent or unavailable, leaving the cluster artwork's built-in palette unchanged).
    pub themes: Option<ThemeTable>,
}

impl BootImage {
    /// The files made from the firmware update.
    pub fn firmware_files(&self) -> [&PathBuf; 5] {
        [&self.rootfs, &self.test_software, &self.update_system, &self.medium, &self.resources]
    }
}

/// What went wrong recognising or preparing files. Causes are kept as sources: show the whole
/// chain to the user.
#[derive(Debug, Error)]
pub enum FirmwareError {
    #[error("{}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "{}: not a firmware update, map update, key, license, CarPlay key (PKCS#8, DER) or CarPlay \
         certificate (PKCS#7, DER)",
        path.display()
    )]
    Unrecognised { path: PathBuf },
    #[error("no firmware update loaded")]
    NoFirmware,
    #[error("cancelled")]
    Cancelled,
    #[error("device key opened the unit license, but its key does not open {version}")]
    LicenseKeyMismatch { version: String },
    /// Reading or extracting an update package failed; `action` says what was being done,
    /// e.g. "reading".
    #[error("{action} {}", file_name(path))]
    Package {
        action: Cow<'static, str>,
        path: PathBuf,
        #[source]
        source: Box<nac_firmware::Error>,
    },
}

/// The firmware side of the app.
pub trait Firmware: Send + Sync {
    /// Recognises a dropped file. Must be quick (reads headers, not whole packages).
    fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError>;

    /// Turns the media into a bootable image inside `cache` (the firmware's folder belongs to
    /// this firmware), which persists between runs (so a second boot can reuse earlier work).
    /// Runs on a worker thread; reports through `report` and stops early once `cancel` is set.
    fn prepare(
        &self,
        media: &MediaSet,
        cache: &CacheDirs,
        report: &mut dyn FnMut(PrepareEvent),
        cancel: &Stop,
    ) -> Result<BootImage, FirmwareError>;

    /// The media the boot needs prepared whose prepared form isn't (all) in `cache`:
    /// [`prepare`](Self::prepare) would read their packages. Quick: looks at the cache only.
    /// Media the boot doesn't need prepared are never listed. Empty when `media` boot from
    /// the cache alone, without their packages.
    fn unprepared(&self, media: &MediaSet, cache: &CacheDirs) -> Vec<FileKind>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(kind: FileKind, name: &str, media_id: Option<&str>) -> MediaFile {
        MediaFile { media_id: media_id.map(Into::into), ..MediaFile::new(name, kind) }
    }

    #[test]
    fn media_set_slots() {
        let mut set = MediaSet::default();
        assert_eq!(set.add(file(FileKind::Maps, "maps.tar", None)), None);
        assert_eq!(set.get(FileKind::Firmware), None);
        set.add(file(FileKind::Firmware, "a.tar", Some("0013")));
        assert_eq!(set.get(FileKind::Firmware).unwrap().file_name(), "a.tar");
        let old = set.add(file(FileKind::Firmware, "b.tar", Some("0014"))).unwrap();
        assert_eq!(old.file_name(), "a.tar");
        assert_eq!(set.cache_name().as_deref(), Some("0014"));
    }

    #[test]
    fn media_are_the_same_by_identity_then_content_then_name() {
        let firmware = |path: &str, version: &str| MediaFile {
            version: Some(version.into()),
            ..MediaFile::new(path, FileKind::Firmware)
        };
        assert!(firmware("a.tar", "21.08").is_same_media(&firmware("copy/b.tar", "21.08")));
        assert!(!firmware("a.tar", "21.08").is_same_media(&firmware("a.tar", "21.09")));
        let license = |path: &str, digest: &str| MediaFile {
            digest: Some(digest.into()),
            ..MediaFile::new(path, FileKind::License)
        };
        assert!(license("a.key", "11").is_same_media(&license("b.key", "11")));
        assert!(!license("a.key", "11").is_same_media(&license("a.key", "22")));
        let plain = |path: &str| MediaFile::new(path, FileKind::Key);
        assert!(plain("dir/a.key").is_same_media(&plain("a.key")));
        assert!(!plain("a.key").is_same_media(&license("a.key", "11")));
    }

    #[test]
    fn overlaid_media_replace_theirs_kind_by_kind() {
        let mut installed = MediaSet::default();
        installed.add(file(FileKind::Firmware, "a.tar", Some("0013")));
        installed.add(file(FileKind::Maps, "maps.tar", Some("0023")));
        let mut dropped = MediaSet::default();
        dropped.add(file(FileKind::Firmware, "b.tar", Some("0014")));
        let set = installed.overlaid(&dropped);
        assert_eq!(set.firmware.unwrap().file_name(), "b.tar");
        assert_eq!(set.maps.unwrap().file_name(), "maps.tar");
    }

    #[test]
    fn cache_name_falls_back_to_a_safe_file_name() {
        let mut set = MediaSet::default();
        set.add(file(FileKind::Firmware, "my update?.tar", None));
        assert_eq!(set.cache_name().as_deref(), Some("my_update_.tar"));
    }
}
