//! What the app needs from the firmware side: recognise dropped files and turn an update
//! package into something the emulator can boot.
//!
//! [`Firmware`] is what the app needs; [`PackageFirmware`] provides it with the `nac-firmware`
//! crate (update packages, decryption keys, extracting the root filesystem).

mod package;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use thiserror::Error;

pub use package::PackageFirmware;

/// What a dropped file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// A firmware update package (tarball with the update media).
    Firmware,
    /// A map update package.
    Maps,
    /// A key for decrypting an update package.
    Key,
    /// A unit's update license: the update key, encrypted for one particular head unit. Only
    /// that unit can open it, so the app shows it but fetches the key for the version instead.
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

/// A recognised file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaFile {
    pub path: PathBuf,
    pub kind: FileKind,
    /// The update media's id (for keys: the media they belong to), if known.
    pub media_id: Option<String>,
    /// The package's version, if known.
    pub version: Option<String>,
}

impl MediaFile {
    pub fn file_name(&self) -> String {
        file_name(&self.path)
    }
}

/// A path's file name for display, or the whole path if it has none.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// The files the user has given the app so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaSet {
    pub firmware: Option<MediaFile>,
    pub maps: Option<MediaFile>,
    pub key: Option<MediaFile>,
    pub license: Option<MediaFile>,
}

impl MediaSet {
    /// Adds a file, replacing one of the same kind. Returns the replaced file.
    pub fn add(&mut self, file: MediaFile) -> Option<MediaFile> {
        let slot = match file.kind {
            FileKind::Firmware => &mut self.firmware,
            FileKind::Maps => &mut self.maps,
            FileKind::Key => &mut self.key,
            FileKind::License => &mut self.license,
        };
        slot.replace(file)
    }

    /// Booting needs a firmware update; maps and key are optional (the key can be fetched for
    /// the firmware's version, navigation runs without maps).
    pub fn is_bootable(&self) -> bool {
        self.firmware.is_some()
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

/// The result of preparing: what the machine boots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootImage {
    /// The firmware's root filesystem image.
    pub rootfs: PathBuf,
    /// The firmware's datastore seed: what the update installs onto the unit's eMMC.
    pub datastore: PathBuf,
    /// The map data, if a map update was given.
    pub maps: Option<PathBuf>,
    /// The firmware version, for display.
    pub version: Option<String>,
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
    #[error("{}: not a firmware update, map update, key or license", path.display())]
    Unrecognised { path: PathBuf },
    #[error("no firmware update loaded")]
    NoFirmware,
    #[error("cancelled")]
    Cancelled,
    /// Reading or extracting an update package failed; `action` says what was being done,
    /// e.g. "reading".
    #[error("{action} {}", file_name(path))]
    Package {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: Box<nac_firmware::Error>,
    },
}

/// The firmware side of the app.
pub trait Firmware: Send + Sync {
    /// Recognises a dropped file. Must be quick (reads headers, not whole packages).
    fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError>;

    /// Turns the media into a bootable image inside `cache_dir`, which belongs to this firmware
    /// and persists between runs (so a second boot can reuse earlier work). Runs on a worker
    /// thread; reports through `progress` and stops early once `cancel` is set.
    fn prepare(
        &self,
        media: &MediaSet,
        cache_dir: &Path,
        progress: &mut dyn FnMut(Progress),
        cancel: &AtomicBool,
    ) -> Result<BootImage, FirmwareError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(kind: FileKind, name: &str, media_id: Option<&str>) -> MediaFile {
        MediaFile {
            path: PathBuf::from(name),
            kind,
            media_id: media_id.map(Into::into),
            version: None,
        }
    }

    #[test]
    fn media_set_slots() {
        let mut set = MediaSet::default();
        assert!(!set.is_bootable());
        assert_eq!(set.add(file(FileKind::Maps, "maps.tar", None)), None);
        assert!(!set.is_bootable());
        set.add(file(FileKind::Firmware, "a.tar", Some("0013")));
        assert!(set.is_bootable());
        let old = set.add(file(FileKind::Firmware, "b.tar", Some("0014"))).unwrap();
        assert_eq!(old.file_name(), "a.tar");
        assert_eq!(set.cache_name().as_deref(), Some("0014"));
    }

    #[test]
    fn cache_name_falls_back_to_a_safe_file_name() {
        let mut set = MediaSet::default();
        set.add(file(FileKind::Firmware, "my update?.tar", None));
        assert_eq!(set.cache_name().as_deref(), Some("my_update_.tar"));
    }
}
