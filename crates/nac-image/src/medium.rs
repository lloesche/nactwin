//! The update medium: what the update system installs from the firmware update, and how the
//! emulated unit's update system gets it.
//!
//! A firmware update's install script (`Firmware/FirmwareList.ini`) gives each fragment an
//! update script, chosen by the unit's hardware and project codes. Some install images (the
//! kernels, the root filesystems): those the emulated unit has, the host installs (see
//! [`crate::volumes`]). The others work with files, and the update system runs them as
//! `swl-manager` does, in the update's order:
//!
//! - the datastore: tarballs unpacked onto the eMMC's partitions or the persistence
//!   (`INSTALL_TAR_FROM_FILE /mnt/mmc_ovip …`), after deleting what they replace
//!   (`DELETE_FOLDER`, `DELETE_FILE`): the HMI's resources and display universe, radio logos,
//!   speech data;
//! - the package stage: a folder of the update made a local opkg repository
//!   (`CREATE_LOCAL_REPO …/Firmware/AUTO/packages`), packages installed from it by name
//!   (`INSTALL_PACKAGE`), the repository dropped, the helper packages removed again
//!   (`REMOVE_PACKAGE`). opkg runs each package's `postinst` in the update system; they turn the
//!   freshly written production root filesystem into a working unit:
//!   `ovip-int-core-emb-registry-ids-swl` installs the persistence's resources (every
//!   application's resource configuration table and its default data), others take the
//!   persistence group's id from the new root filesystem, link the HMI's display universe in
//!   it and the map's `current` link, and register the firmware's version.
//!
//! The host turns those scripts into the *update medium* (`nac-firmware`'s `extract_medium`, which
//! also reads the scripts), an ext2 image: the [`STEPS`] file, the scripts' commands as
//! [`MediumStep`]s, each package resolved to its file and the version its own control file states;
//! the tarballs below [`FILES`]; and each repository's folder (its package index and the
//! packages installed from it), all decrypted and verified. `nac-emu` attaches it read-only
//! ([`crate::boot::UPDATE_MEDIUM_DISK_SERIAL`]) and the update system mounts it at
//! [`MOUNT_POINT`], as the unit mounts its update stick.

use std::fmt;

/// The medium's list of its steps, in the update's order, one [`MediumStep`] a line.
pub const STEPS: &str = "steps";

/// The medium's folder of the tarballs the steps unpack.
pub const FILES: &str = "files";

/// A repository's package index, in its folder.
pub const PACKAGE_INDEX: &str = "Packages.gz";

/// Where the update system mounts the medium.
pub const MOUNT_POINT: &str = "/mnt/nac-emu-medium";

/// The package database of the software update (`swl-manager`'s `swl-package-db`).
pub const PACKAGE_DB: &str = "/Data/mnt-wt/opkg";

/// A step of the update system. `I` is what an install names and `X` what an unpacking does:
/// in the update's script, the repository and the package's name and the tarball's path and
/// size (see `nac-firmware`'s `script`); on the medium, the package resolved to its file
/// ([`StagePackage`]) and the tarball's file below [`FILES`] ([`Unpack`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step<I, X> {
    /// Delete a folder of the unit (`DELETE_FOLDER`).
    DeleteFolder(String),
    /// Delete a file of the unit (`DELETE_FILE`).
    DeleteFile(String),
    /// Unpack a tarball (`INSTALL_TAR_FROM_FILE`).
    Unpack(X),
    /// Use a folder of the update as the local package repository (`CREATE_LOCAL_REPO`).
    Repository(String),
    /// Install a package from it (`INSTALL_PACKAGE`).
    Install(I),
    /// Stop using it (`DROP_LOCAL_REPO`).
    DropRepository,
    /// Remove the installed packages matching a pattern (`REMOVE_PACKAGE`).
    Remove(String),
}

/// A package to install, resolved: its repository's folder, its name and version (from its own
/// control file) and its file in the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagePackage {
    pub repository: String,
    pub name: String,
    pub version: String,
    pub file: String,
}

/// A tarball to unpack from the medium: its target folder and its file below [`FILES`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpack {
    pub target: String,
    pub file: String,
}

/// A step as the medium states it.
pub type MediumStep = Step<StagePackage, Unpack>;

/// What can't be a word of a [`MediumStep`]'s line: the update system reads the lines by their
/// blank-separated words.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} can't be a word of a step (empty, blank, or not the path it must be)")]
pub struct InvalidWord(pub String);

impl<I, X> Step<I, X> {
    /// The step with its install and its unpacking resolved.
    pub fn resolve<J, Y, E>(
        self,
        install: impl FnOnce(I) -> Result<J, E>,
        unpack: impl FnOnce(X) -> Result<Y, E>,
    ) -> Result<Step<J, Y>, E> {
        Ok(match self {
            Step::DeleteFolder(path) => Step::DeleteFolder(path),
            Step::DeleteFile(path) => Step::DeleteFile(path),
            Step::Unpack(tarball) => Step::Unpack(unpack(tarball)?),
            Step::Repository(folder) => Step::Repository(folder),
            Step::Install(package) => Step::Install(install(package)?),
            Step::DropRepository => Step::DropRepository,
            Step::Remove(pattern) => Step::Remove(pattern),
        })
    }
}

/// A single word: no blanks, not empty.
pub fn word(value: &str) -> Result<String, InvalidWord> {
    let valid = !value.is_empty() && !value.contains(char::is_whitespace);
    valid.then(|| value.to_owned()).ok_or_else(|| InvalidWord(value.to_owned()))
}

/// A name in a folder: a word that is no path.
pub fn plain_name(value: &str) -> Result<String, InvalidWord> {
    let plain = !value.contains(['/', '\\']) && value != "." && value != "..";
    let value = word(value)?;
    if plain { Ok(value) } else { Err(InvalidWord(value)) }
}

/// An absolute path without `..`, as one word.
pub fn absolute_path(value: &str) -> Result<String, InvalidWord> {
    let valid = value.starts_with('/') && !value.split('/').any(|part| part == "..");
    let value = word(value)?;
    if valid { Ok(value) } else { Err(InvalidWord(value)) }
}

impl StagePackage {
    /// A resolved package; every field a single word, the folder and file plain names.
    pub fn new(
        repository: &str,
        package: &str,
        version: &str,
        file: &str,
    ) -> Result<Self, InvalidWord> {
        Ok(Self {
            repository: plain_name(repository)?,
            name: plain_name(package)?,
            version: word(version)?,
            file: plain_name(file)?,
        })
    }
}

impl Unpack {
    pub fn new(target: &str, file: &str) -> Result<Self, InvalidWord> {
        Ok(Self { target: absolute_path(target)?, file: plain_name(file)? })
    }
}

impl fmt::Display for MediumStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::DeleteFolder(path) => write!(f, "delete-folder {path}"),
            Step::DeleteFile(path) => write!(f, "delete-file {path}"),
            Step::Unpack(u) => write!(f, "unpack {} {}", u.target, u.file),
            Step::Repository(folder) => write!(f, "repository {folder}"),
            Step::Install(p) => {
                write!(f, "install {} {} {} {}", p.repository, p.name, p.version, p.file)
            }
            Step::DropRepository => f.write_str("drop-repository"),
            Step::Remove(pattern) => write!(f, "remove {pattern}"),
        }
    }
}

impl MediumStep {
    /// A line of the [`STEPS`] file, as [`Display`](fmt::Display) writes it. (The update
    /// system reads the lines itself, by their words; this pins their format.)
    pub fn parse(line: &str) -> Option<Self> {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["delete-folder", path] => absolute_path(path).ok().map(Step::DeleteFolder),
            ["delete-file", path] => absolute_path(path).ok().map(Step::DeleteFile),
            ["unpack", target, file] => Unpack::new(target, file).ok().map(Step::Unpack),
            ["repository", folder] => plain_name(folder).ok().map(Step::Repository),
            ["install", repository, package, version, file] => {
                StagePackage::new(repository, package, version, file).ok().map(Step::Install)
            }
            ["drop-repository"] => Some(Step::DropRepository),
            ["remove", pattern] => word(pattern).ok().map(Step::Remove),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_read_back() {
        let package =
            StagePackage::new("packages", "ovip-x", "21.08_NAC-r0", "ovip-x_21.08_armv7a.ipk")
                .unwrap();
        for step in [
            Step::DeleteFolder("/var/swl".into()),
            Step::DeleteFile("/var/swl/x.db".into()),
            Step::Unpack(Unpack::new("/mnt/mmc_ovip", "radio.tar.gz").unwrap()),
            Step::Repository("packages".into()),
            Step::Install(package),
            Step::DropRepository,
            Step::Remove("ovip-patch-*".into()),
        ] {
            assert_eq!(MediumStep::parse(&step.to_string()), Some(step));
        }
        assert_eq!(MediumStep::parse("install packages ovip-x 1.0"), None);
        assert_eq!(MediumStep::parse("delete-folder var/swl"), None);
        assert_eq!(MediumStep::parse("unpack /mnt ../x.tar.gz"), None);
    }

    #[test]
    fn words_are_checked() {
        assert_eq!(word("a b"), Err(InvalidWord("a b".into())));
        assert_eq!(plain_name("a/b"), Err(InvalidWord("a/b".into())));
        assert_eq!(plain_name(".."), Err(InvalidWord("..".into())));
        assert_eq!(absolute_path("/var/../etc"), Err(InvalidWord("/var/../etc".into())));
        assert_eq!(absolute_path("/var/swl"), Ok("/var/swl".into()));
    }
}
