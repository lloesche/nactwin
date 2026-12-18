//! What a machine has installed, as the car's head unit has it: a firmware, maps and the unit
//! license. The machine's [`Record`] (`installed.json` in its folder) names them once the unit
//! has installed them. With it, the machine boots what is installed from the firmware cache,
//! without the update packages; dropped packages are updates.
//!
//! The record names media, not the files prepared from them: whether the cache still holds
//! those is the firmware side's to say ([`Firmware::unprepared`](crate::firmware::Firmware)),
//! so a cache made another way (an older or newer app) is prepared again, never half-used.
//! [`plan`] decides what the next boot does; [`check_update`] refuses what the unit would.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::firmware::{FileKind, MediaFile, MediaSet};

/// What the next boot does. Booting needs a firmware; maps are optional (navigation runs
/// without), and so is a key (one is fetched for the firmware's version).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing is installed and no firmware update was dropped.
    NoFirmware,
    /// The cache no longer holds what the boot needs prepared of these installed media, and
    /// their packages aren't where they were installed from: they have to be dropped again.
    PackagesNeeded(Vec<MediaFile>),
    /// Boots `media`: what is installed, with the dropped files in place of the installed ones.
    /// Once the unit has installed them, `media` (without the key) is what is installed.
    Boot { media: Box<MediaSet> },
}

/// The next boot, for what is `installed` and what was `dropped`. `unprepared` says which of
/// a media set's packages preparing it would read (see
/// [`Firmware::unprepared`](crate::firmware::Firmware)), `exists` whether a package is still
/// there.
pub fn plan(
    installed: &MediaSet,
    dropped: &MediaSet,
    unprepared: impl Fn(&MediaSet) -> Vec<FileKind>,
    exists: impl Fn(&Path) -> bool,
) -> Plan {
    let media = installed.overlaid(dropped);
    if media.firmware.is_none() {
        return Plan::NoFirmware;
    }
    let needed: Vec<MediaFile> = unprepared(&media)
        .into_iter()
        .filter_map(|kind| media.get(kind).cloned())
        .filter(|file| !exists(&file.path))
        .collect();
    if needed.is_empty() {
        Plan::Boot { media: Box::new(media) }
    } else {
        Plan::PackagesNeeded(needed)
    }
}

/// Whether `file` was dropped as an update: it isn't what is installed.
pub fn is_update(installed: &MediaSet, file: &MediaFile) -> bool {
    installed.get(file.kind).is_none_or(|current| !current.is_same_media(file))
}

/// Why a dropped update is refused.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum Refused {
    /// The unit's update system (`swl-manager`) refuses to install a firmware older than the
    /// installed one, unless the update's install script allows downgrades.
    #[error(
        "{update} is older than the installed {installed}: the head unit refuses it, as its \
         update doesn't allow downgrades"
    )]
    Downgrade { update: String, installed: String },
}

/// Refuses `file` as an update of what is `installed` where the unit would: a firmware older
/// than the installed one, unless its update allows downgrades. Firmware versions are
/// compared by their release numbers (`21.08.90.52` of `21.08.90.52_NAC-r0`); one without
/// them isn't refused.
pub fn check_update(installed: &MediaSet, file: &MediaFile) -> Result<(), Refused> {
    let Some(current) = installed.get(file.kind).filter(|_| file.kind == FileKind::Firmware) else {
        return Ok(());
    };
    let release = |file: &MediaFile| file.version.as_deref().and_then(release);
    match (release(file), release(current)) {
        (Some(update), Some(installed)) if update < installed && !file.downgrades_allowed => {
            Err(Refused::Downgrade { update: file.to_string(), installed: current.to_string() })
        }
        _ => Ok(()),
    }
}

/// The release numbers of a firmware version: `21.08.90.52_NAC-r0` → `[21, 8, 90, 52]`.
fn release(version: &str) -> Option<Vec<u32>> {
    let numbers = version.split('_').next()?;
    numbers.split('.').map(|number| number.parse().ok()).collect()
}

/// A machine's record of what is installed on it: `installed.json` in its folder, and the
/// unit license's copy.
#[derive(Clone, Debug)]
pub struct Record {
    dir: PathBuf,
}

/// The record's file in the machine's folder.
const RECORD: &str = "installed.json";
/// Where the unit license is kept in the machine's folder, under its own name.
const LICENSE_DIR: &str = "license";
/// The record's format; a record of another one is not read (its machine's firmware has to be
/// dropped again).
const FORMAT: u32 = 2;

/// The record as written: its format, then what is installed.
#[derive(Serialize, Deserialize)]
struct Stored {
    format: u32,
    installed: MediaSet,
}

/// Only the format, to tell it before reading the rest.
#[derive(Deserialize)]
struct Header {
    format: u32,
}

#[derive(Debug, Error)]
pub enum RecordError {
    #[error("{}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}: not a record of what is installed", path.display())]
    Invalid {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(
        "{}: written by another version of nactwin (record format {found}, this one reads \
         {FORMAT}); drop the firmware update again",
        path.display()
    )]
    Format { path: PathBuf, found: u32 },
}

impl Record {
    /// The record of the machine whose folder is `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Record { dir: dir.into() }
    }

    fn path(&self) -> PathBuf {
        self.dir.join(RECORD)
    }

    /// What is installed; nothing for a machine without a record.
    pub fn load(&self) -> Result<MediaSet, RecordError> {
        let path = self.path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(MediaSet::default()),
            Err(source) => return Err(RecordError::Io { path, source }),
        };
        let invalid = |source| RecordError::Invalid { path: path.clone(), source };
        let Header { format } = serde_json::from_str(&text).map_err(invalid)?;
        if format != FORMAT {
            return Err(RecordError::Format { path, found: format });
        }
        let stored: Stored = serde_json::from_str(&text).map_err(invalid)?;
        Ok(stored.installed)
    }

    /// Records `installed` (its key left out: keys aren't installed) and returns it as
    /// recorded, with the unit license copied into the machine's folder. Each file is written
    /// under a temporary name, synced and renamed into place, the record last: an interrupted
    /// store leaves the previous record. Earlier licenses are removed once the record is in
    /// place.
    pub fn store(&self, installed: &MediaSet) -> Result<MediaSet, RecordError> {
        let mut installed = installed.clone();
        installed.remove(FileKind::Key);
        fs::create_dir_all(&self.dir).map_err(io_error(&self.dir))?;
        let license = match installed.remove(FileKind::License) {
            Some(license) => Some(self.keep_license(license)?),
            None => None,
        };
        if let Some(license) = &license {
            installed.add(license.clone());
        }
        let path = self.path();
        let stored = Stored { format: FORMAT, installed };
        let json = serde_json::to_vec_pretty(&stored)
            .map_err(|source| RecordError::Invalid { path: path.clone(), source })?;
        write_atomically(&path, |file| file.write_all(&json))?;
        self.prune_licenses(license.as_ref().map(|license| license.path.as_path()));
        Ok(stored.installed)
    }

    /// Copies `license` into the machine's folder; returns it there.
    fn keep_license(&self, license: MediaFile) -> Result<MediaFile, RecordError> {
        let folder = self.dir.join(LICENSE_DIR);
        let copy = folder.join(license.path.file_name().unwrap_or(LICENSE_DIR.as_ref()));
        if license.path != copy {
            fs::create_dir_all(&folder).map_err(io_error(&folder))?;
            let mut source = File::open(&license.path).map_err(io_error(&license.path))?;
            write_atomically(&copy, |file| io::copy(&mut source, file).map(drop))?;
        }
        Ok(MediaFile { path: copy, ..license })
    }

    /// Removes the licenses in the machine's folder but `keep`.
    fn prune_licenses(&self, keep: Option<&Path>) {
        let Ok(entries) = fs::read_dir(self.dir.join(LICENSE_DIR)) else { return };
        for path in entries.flatten().map(|entry| entry.path()) {
            if Some(path.as_path()) != keep
                && let Err(error) = fs::remove_file(&path)
            {
                log::warn!("removing the earlier license {}: {error}", path.display());
            }
        }
    }
}

/// Writes `path` by `write`ing a temporary file next to it, syncing it and renaming it into
/// place.
fn write_atomically(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<(), RecordError> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let written = File::create(&partial).and_then(|mut file| {
        write(&mut file)?;
        file.sync_all()
    });
    written.map_err(io_error(&partial))?;
    fs::rename(&partial, path).map_err(io_error(path))
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> RecordError {
    let path = path.to_owned();
    move |source| RecordError::Io { path, source }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(kind: FileKind, path: &str, version: &str) -> MediaFile {
        MediaFile {
            media_id: Some(format!("media-{path}")),
            version: Some(version.into()),
            ..MediaFile::new(path, kind)
        }
    }

    fn firmware(version: &str) -> MediaFile {
        MediaFile { media_id: Some("0013".into()), ..file(FileKind::Firmware, "fw.tar", version) }
    }

    fn set(files: impl IntoIterator<Item = MediaFile>) -> MediaSet {
        let mut set = MediaSet::default();
        for file in files {
            set.add(file);
        }
        set
    }

    fn installed() -> MediaSet {
        set([firmware("21.08.90.52_NAC-r0"), file(FileKind::Maps, "maps.tar", "28.0")])
    }

    /// Everything is in the cache.
    fn prepared(_: &MediaSet) -> Vec<FileKind> {
        Vec::new()
    }

    fn gone(_: &Path) -> bool {
        false
    }

    #[test]
    fn nothing_installed_nothing_dropped_waits_for_a_firmware() {
        let none = MediaSet::default();
        let maps_alone = set([file(FileKind::Maps, "maps.tar", "28.0")]);
        assert_eq!(plan(&none, &none, prepared, gone), Plan::NoFirmware);
        assert_eq!(plan(&none, &maps_alone, prepared, gone), Plan::NoFirmware);
    }

    #[test]
    fn the_installed_firmware_boots_from_the_cache_without_its_packages() {
        let installed = installed();
        let plan = plan(&installed, &MediaSet::default(), prepared, gone);
        assert_eq!(plan, Plan::Boot { media: Box::new(installed) });
    }

    #[test]
    fn dropped_updates_replace_what_is_installed() {
        let installed = installed();
        let update = firmware("21.09.00.00_NAC-r0");
        let license = MediaFile::new("license_0013.key", FileKind::License);
        let dropped = set([update.clone(), license.clone()]);
        let Plan::Boot { media } = plan(&installed, &dropped, prepared, gone) else {
            panic!("an update boots")
        };
        assert_eq!(media.firmware, Some(update));
        assert_eq!(media.maps, installed.maps, "the maps stay");
        assert_eq!(media.license, Some(license));
    }

    #[test]
    fn a_cache_without_the_packages_asks_for_them() {
        let installed = installed();
        let firmware_gone = |_: &MediaSet| vec![FileKind::Firmware];
        let plan_without = |dropped: &MediaSet, exists: &dyn Fn(&Path) -> bool| {
            plan(&installed, dropped, firmware_gone, exists)
        };
        assert_eq!(
            plan_without(&MediaSet::default(), &gone),
            Plan::PackagesNeeded(vec![installed.firmware.clone().unwrap()])
        );
        // The package still where it was installed from prepares the cache again.
        assert!(matches!(plan_without(&MediaSet::default(), &|_| true), Plan::Boot { .. }));
        // So does the same package dropped again, from wherever it is now.
        let again = MediaFile { path: "elsewhere/fw.tar".into(), ..firmware("21.08.90.52_NAC-r0") };
        let exists = |path: &Path| path == again.path;
        assert!(matches!(plan_without(&set([again.clone()]), &exists), Plan::Boot { .. }));
    }

    #[test]
    fn the_same_version_dropped_again_is_no_update() {
        let installed = installed();
        let again = MediaFile { path: "copy/fw.tar".into(), ..firmware("21.08.90.52_NAC-r0") };
        assert!(!is_update(&installed, &again));
        assert!(is_update(&installed, &firmware("21.09.00.00_NAC-r0")));
        assert!(is_update(&MediaSet::default(), &again));
        let license = MediaFile::new("license_0013.key", FileKind::License);
        assert!(is_update(&installed, &license), "no license installed yet");
    }

    #[test]
    fn older_firmware_is_refused_unless_its_update_allows_downgrades() {
        let installed = installed();
        let older = firmware("21.07.12.30_NAC-r0");
        assert!(matches!(check_update(&installed, &older), Err(Refused::Downgrade { .. })));
        let allowed = MediaFile { downgrades_allowed: true, ..older };
        assert_eq!(check_update(&installed, &allowed), Ok(()));
        assert_eq!(check_update(&installed, &firmware("21.08.90.52_NAC-r0")), Ok(()));
        assert_eq!(check_update(&installed, &firmware("21.08.90.60_NAC-r0")), Ok(()));
        assert_eq!(check_update(&installed, &firmware("custom")), Ok(()), "no release numbers");
        assert_eq!(check_update(&MediaSet::default(), &firmware("1.0.0.0_NAC-r0")), Ok(()));
        let maps = file(FileKind::Maps, "maps.tar", "27.0");
        assert_eq!(check_update(&installed, &maps), Ok(()), "maps aren't checked");
        assert_eq!(release("21.08.90.52_NAC-r0"), Some(vec![21, 8, 90, 52]));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nactwin-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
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
    fn the_record_keeps_what_is_installed_and_a_copy_of_the_license() {
        let dir = TempDir::new("record");
        let record = Record::new(dir.0.join("machine"));
        assert_eq!(record.load().unwrap(), MediaSet::default(), "nothing installed yet");

        let license_path = dir.0.join("license_0013.key");
        fs::write(&license_path, "MIME-Version: 1.0\n").unwrap();
        let mut installed = installed();
        installed.add(MediaFile::new(&license_path, FileKind::License));
        installed.add(MediaFile::new("decryption.pem", FileKind::Key));
        let stored = record.store(&installed).unwrap();
        assert_eq!(stored.key, None, "keys aren't installed");
        let copy = dir.0.join("machine/license/license_0013.key");
        assert_eq!(stored.license.as_ref().unwrap().path, copy);
        fs::remove_file(&license_path).unwrap();
        assert_eq!(fs::read_to_string(&copy).unwrap(), "MIME-Version: 1.0\n");
        assert_eq!(record.load().unwrap(), stored);

        // Storing it again keeps the copy; another license replaces it.
        assert_eq!(record.store(&stored).unwrap(), stored);
        let other = dir.0.join("license_0014.key");
        fs::write(&other, "MIME-Version: 1.0\n").unwrap();
        installed.add(MediaFile::new(other, FileKind::License));
        record.store(&installed).unwrap();
        assert!(!copy.exists() && dir.0.join("machine/license/license_0014.key").exists());
        let names: Vec<_> = fs::read_dir(dir.0.join("machine")).unwrap().flatten().collect();
        assert_eq!(names.len(), 2, "the record and the license folder, no partial files");
    }

    #[test]
    fn records_of_another_format_or_broken_ones_are_not_read() {
        let dir = TempDir::new("record-format");
        let record = Record::new(&dir.0);
        fs::write(dir.0.join(RECORD), r#"{"format": 1, "firmware": "fw.tar"}"#).unwrap();
        let error = record.load().unwrap_err();
        assert!(matches!(error, RecordError::Format { found: 1, .. }), "{error:?}");
        fs::write(dir.0.join(RECORD), "{").unwrap();
        assert!(matches!(record.load(), Err(RecordError::Invalid { .. })));
    }
}
