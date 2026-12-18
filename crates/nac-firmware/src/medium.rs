//! The update medium: a firmware update's steps for the emulated unit's update system, with
//! their files, as an ext2 image (see `nac_image::medium`).
//!
//! The steps come from the update's own install script, `Firmware/FirmwareList.ini`, for the
//! emulated unit's codes. Each tarball a step unpacks goes below [`FILES`], streamed from the
//! update as it is decrypted and verified against `HashList.ini`; it must be the size the
//! script states. Each repository's folder gets its package index and the packages installed
//! from it, each found by its name, verified, and named by its own control file, whose version
//! the steps record.

use std::collections::HashMap;
use std::io::{self, Read, Seek, Write};
use std::ops::ControlFlow;
use std::path::Path;

use nac_image::ext2::{Ext2Builder, Metadata, Tally};
use nac_image::medium::{FILES, MediumStep, PACKAGE_INDEX, STEPS, StagePackage, Step, Unpack};
use nac_image::stamp::versioned_file_name;

use crate::atomic::write_atomically;
use crate::error::{Error, Result};
use crate::extract::{Payload, Progress};
use crate::image::ImageSetup;
use crate::ipk;
use crate::key::DecryptionKey;
use crate::package::UpdatePackage;
use crate::script::{Named, Tarball, UNIT, is_package_file};

const WHAT: &str = "update medium";

/// The version of how the medium is made; part of its [`image_file_name`].
const FORMAT: u32 = 2;

/// The medium's file name, `medium-<hash>.img`: the hash covers [`FORMAT`] and [`UNIT`], so a
/// medium made by another definition is never taken for this one.
pub fn image_file_name() -> String {
    let definition: [&[u8]; 4] =
        [b"medium", &FORMAT.to_le_bytes(), UNIT.hardware.as_bytes(), UNIT.project.as_bytes()];
    versioned_file_name("medium", &definition, "img")
}

/// A file of the medium, by its path in the image.
struct MediumFile<'a> {
    path: String,
    content: Content<'a>,
}

enum Content<'a> {
    /// Read, decrypted and verified already: the steps, the package indexes and packages.
    Read(Vec<u8>),
    /// Streamed into the image as it is decrypted and verified: a tarball, of the size the
    /// script states.
    Streamed(Payload<'a>, u64),
}

impl MediumFile<'_> {
    /// A file read already.
    fn small(path: String, data: Vec<u8>) -> Self {
        MediumFile { path, content: Content::Read(data) }
    }

    fn size(&self) -> u64 {
        match &self.content {
            Content::Read(data) => data.len() as u64,
            Content::Streamed(_, size) => *size,
        }
    }
}

/// Writes the update medium of a firmware update to `out`, atomically. Returns the number of
/// steps. `progress` reports the bytes of the package read, and can cancel as in
/// [`Payload::decrypt_into`].
pub fn extract_medium(
    package: &UpdatePackage,
    key: &DecryptionKey,
    out: &Path,
    mut progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<u64> {
    let read = |path: &str| package.payload(path)?.decrypt_to_vec(Some(key));
    // The small files are read and checked first; the tarballs stream into the image later.
    let mut small: Vec<MediumFile<'_>> = Vec::new();
    let mut tarballs: Vec<MediumFile<'_>> = Vec::new();
    let mut tarballs_by_name = HashMap::new();
    let mut medium_steps = Vec::new();
    for step in package.unit_steps()? {
        if let Step::Repository(folder) = &step {
            let path =
                package.repository_file(folder, |file| file == PACKAGE_INDEX).ok_or_else(|| {
                    Error::MissingMember(format!("/Firmware/AUTO/{folder}/{PACKAGE_INDEX}"))
                })?;
            small.push(MediumFile::small(format!("{folder}/{PACKAGE_INDEX}"), read(path)?));
        }
        let step: MediumStep = step.resolve(
            |Named { repository, name }| -> Result<StagePackage> {
                let path = package
                    .repository_file(&repository, |file| is_package_file(file, &name))
                    .ok_or_else(|| {
                        Error::MissingMember(format!("/Firmware/AUTO/{repository}/{name}_*.ipk"))
                    })?;
                let file = path.rsplit('/').next().unwrap_or(path).to_owned();
                let ipk = read(path)?;
                let control = ipk::control(&ipk)?;
                if control.package != name {
                    let reason = format!("{file} is package {}, not {name}", control.package);
                    return Err(Error::malformed(WHAT, reason));
                }
                let resolved = StagePackage::new(&repository, &name, &control.version, &file)
                    .map_err(|err| Error::malformed(WHAT, err.to_string()))?;
                small.push(MediumFile::small(format!("{repository}/{file}"), ipk));
                Ok(resolved)
            },
            |tarball: Tarball| -> Result<Unpack> {
                let file = tarball.file_name().to_owned();
                let unpack = Unpack::new(&tarball.target, &file)
                    .map_err(|err| Error::malformed(WHAT, err.to_string()))?;
                // The medium keeps a tarball by its file name: one name is one tarball.
                if let Some(first) = tarballs_by_name.get(&file) {
                    if *first != tarball.path {
                        let reason = format!(
                            "the tarballs {first} and {} have the same file name",
                            tarball.path
                        );
                        return Err(Error::malformed(WHAT, reason));
                    }
                } else {
                    tarballs_by_name.insert(file.clone(), tarball.path.clone());
                    let path = package
                        .hash_list()
                        .iter()
                        .map(|(path, _)| path)
                        .find(|path| path.trim_start_matches('/').ends_with(&tarball.path))
                        .ok_or_else(|| Error::MissingMember(tarball.path.clone()))?;
                    tarballs.push(MediumFile {
                        path: format!("{FILES}/{file}"),
                        content: Content::Streamed(package.payload(path)?, tarball.size),
                    });
                }
                Ok(unpack)
            },
        )?;
        medium_steps.push(step);
    }
    let list: String = medium_steps.iter().map(|step| format!("{step}\n")).collect();
    let files: Vec<MediumFile<'_>> = [MediumFile::small(STEPS.to_owned(), list.into_bytes())]
        .into_iter()
        .chain(small)
        .chain(tarballs)
        .collect();

    let mut folders: Vec<&str> = files
        .iter()
        .filter_map(|file| file.path.rsplit_once('/').map(|(folder, _)| folder))
        .chain([FILES])
        .collect();
    folders.sort_unstable();
    folders.dedup();
    let mut tally = Tally::new();
    for folder in &folders {
        tally.add_dir(folder);
    }
    for file in &files {
        tally.add_file(&file.path, file.size());
    }
    let ImageSetup { options, folder } = ImageSetup::new(package, &tally, "nac-medium");
    let meta = Metadata { mode: 0o644, ..folder };

    let total = files
        .iter()
        .map(|file| match &file.content {
            Content::Streamed(payload, _) => payload.stored_size(),
            Content::Read(_) => 0,
        })
        .sum();
    write_atomically(out, |image| {
        let mut image = Ext2Builder::new(image, options, folder)?;
        for dir in &folders {
            image.add_dir(dir, folder)?;
        }
        let mut read = 0;
        for file in &files {
            let (path, size) = (&file.path, file.size());
            match &file.content {
                Content::Read(data) => image.add_file(path, meta, size, &mut data.as_slice())?,
                Content::Streamed(payload, _) => {
                    payload.stream_into(
                        Some(key),
                        |reader| add_whole(&mut image, path, meta, size, reader),
                        |p| progress(Progress { done: read + p.done, total }),
                    )?;
                    read += payload.stored_size();
                }
            }
        }
        image.finish()?;
        Ok(medium_steps.len() as u64)
    })
}

/// Adds `reader`'s content as the file `path` of `size` bytes, which must be all of it.
fn add_whole<W: Write + Seek>(
    image: &mut Ext2Builder<W>,
    path: &str,
    meta: Metadata,
    size: u64,
    mut reader: impl Read,
) -> Result<()> {
    image.add_file(path, meta, size, &mut reader)?;
    if io::copy(&mut reader, &mut io::sink())? > 0 {
        let reason = format!("{path} is larger than the {size} bytes the script states");
        return Err(Error::malformed(WHAT, reason));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use nac_image::ext2::Ext2Reader;

    use super::*;
    use crate::ipk::tests::named_package;
    use crate::media::Sha256Digest;
    use crate::testutil::{self, LengthForm, TempDir, TestPackage};

    const ROOT: &str = TestPackage::MEDIA_ROOT;

    /// The install script: a `backup` repository installing and removing `bt`, a tarball onto
    /// the datastore, and a `packages` repository installing `example`.
    fn script(tarball_size: usize) -> String {
        format!(
            "[OrderingScript]\nCommands = \\\n101010e \\\n1010121 \\\n101010f\n\
            [101010e/*/*/UpdateScript]\nCommands = \\\n\
            CREATE_LOCAL_REPO $(MEDIA_ROOT)/{ROOT}/Firmware/AUTO/backup \\\n\
            INSTALL_PACKAGE 0x0 bt \\\nDROP_LOCAL_REPO \\\nREMOVE_PACKAGE 0x0 bt \\\nFINISHED_ECU\n\
            [1010121/*/*/UpdateScript]\nCommands = \\\nNODE_APPMODE_SWL \\\n\
            DELETE_FOLDER /mnt/mmc_ovip/media/datastore/radio \\\n\
            INSTALL_TAR_FROM_FILE /mnt/mmc_ovip {tarball_size} $(MEDIA_ROOT)/{ROOT}/Firmware/AUTO/1010121/OVIP/radio.tar.gz \\\n\
            FINISHED_ECU\n\
            [101010f/*/*/UpdateScript]\nCommands = \\\nNODE_APPMODE_SWL \\\n\
            CREATE_LOCAL_REPO $(MEDIA_ROOT)/{ROOT}/Firmware/AUTO/packages \\\n\
            INSTALL_PACKAGE 0x0 example \\\nDROP_LOCAL_REPO \\\nDELETE_FOLDER /var/swl \\\nFINISHED_ECU\n"
        )
    }

    /// The radio logos' tarball, bigger than a frame of the decryption.
    fn radio() -> Vec<u8> {
        (0..200_000u32).map(|i| (i * 13 % 251) as u8).collect()
    }

    /// A firmware package with `script` and its files, encrypted as on the media.
    fn test_package(script: &str) -> TestPackage {
        let mut package = TestPackage::firmware(b"fs", 1);
        package.add("Firmware/FirmwareList.ini", script.as_bytes(), false);
        for stage in ["backup", "packages"] {
            let index = format!("{stage} index").into_bytes();
            package.add(&format!("Firmware/AUTO/{stage}/Packages.gz"), &index, false);
        }
        package.add("Firmware/AUTO/1010121/OVIP/radio.tar.gz", &radio(), true);
        for (name, version, repository) in [
            ("bt", "1.0", "backup"),
            ("example", "2_NAC-r0", "packages"),
            ("unlisted", "1.0", "packages"),
        ] {
            let ipk = named_package(name, version, &[]);
            package.add(
                &format!("Firmware/AUTO/{repository}/{name}_{version}_armv7a.ipk"),
                &ipk,
                true,
            );
        }
        package
    }

    fn extract(dir: &TempDir, package: TestPackage) -> (Result<u64>, std::path::PathBuf) {
        let package = UpdatePackage::open(package.write(dir.path())).unwrap();
        let out = dir.path().join("medium.img");
        (extract_medium(&package, testutil::key(), &out, |_| ControlFlow::Continue(())), out)
    }

    #[test]
    fn the_medium_holds_the_updates_steps_and_their_files() {
        let dir = TempDir::new("medium");
        let (count, out) = extract(&dir, test_package(&script(radio().len())));
        assert_eq!(count.unwrap(), 10);
        let mut image = Ext2Reader::open(std::fs::File::open(&out).unwrap()).unwrap();
        assert_eq!(
            String::from_utf8(image.read_file("steps").unwrap()).unwrap(),
            "repository backup\ninstall backup bt 1.0 bt_1.0_armv7a.ipk\ndrop-repository\n\
             remove bt\ndelete-folder /mnt/mmc_ovip/media/datastore/radio\n\
             unpack /mnt/mmc_ovip radio.tar.gz\nrepository packages\n\
             install packages example 2_NAC-r0 example_2_NAC-r0_armv7a.ipk\n\
             drop-repository\ndelete-folder /var/swl\n"
        );
        assert_eq!(image.read_file("files/radio.tar.gz").unwrap(), radio(), "decrypted");
        assert_eq!(image.read_file("backup/Packages.gz").unwrap(), b"backup index");
        assert_eq!(
            image.read_file("packages/example_2_NAC-r0_armv7a.ipk").unwrap(),
            named_package("example", "2_NAC-r0", &[])
        );
        assert!(image.stat("packages/unlisted_1.0_armv7a.ipk").is_err());
    }

    #[test]
    fn a_tarball_must_be_the_size_the_script_states() {
        for size in [radio().len() - 1, radio().len() + 1] {
            let dir = TempDir::new("medium-size");
            let (result, out) = extract(&dir, test_package(&script(size)));
            assert!(result.is_err(), "{size}");
            assert!(!out.exists());
        }
    }

    #[test]
    fn a_named_package_must_be_there_verify_and_be_itself() {
        let script = script(radio().len());
        let dir = TempDir::new("medium-missing");
        let mut missing = test_package(&script);
        missing.files.retain(|(path, _)| !path.ends_with("bt_1.0_armv7a.ipk"));
        missing.hashes.retain(|(path, _)| !path.ends_with("bt_1.0_armv7a.ipk"));
        let (result, _) = extract(&dir, missing);
        assert!(matches!(&result, Err(Error::MissingMember(name)) if name.contains("bt_*.ipk")));

        let dir = TempDir::new("medium-mismatch");
        let mut wrong_hash = test_package(&script);
        let entry = wrong_hash.hashes.iter_mut().find(|(path, _)| path.contains("radio")).unwrap();
        entry.1 = Sha256Digest::of(b"other");
        let (result, out) = extract(&dir, wrong_hash);
        assert!(matches!(result, Err(Error::HashMismatch { .. })), "{result:?}");
        assert!(!out.exists());

        let dir = TempDir::new("medium-other");
        let mut other = test_package(&script);
        let impostor = named_package("impostor", "2", &[]);
        let path = format!("{ROOT}/Firmware/AUTO/packages/example_2_NAC-r0_armv7a.ipk");
        other.hashes.retain(|(p, _)| *p != path);
        other.hashes.push((path.clone(), Sha256Digest::of(&impostor)));
        let file = other.files.iter_mut().find(|(p, _)| *p == path).unwrap();
        file.1 = testutil::envelope(&impostor, LengthForm::FourBytes);
        let (result, _) = extract(&dir, other);
        assert!(
            matches!(&result, Err(Error::Malformed { reason, .. }) if reason.contains("impostor"))
        );
    }

    /// `script` with a fragment after the others unpacking `path` (below the media root).
    fn with_unpack(script: &str, path: &str) -> String {
        let script = script.replacen("101010f\n", "101010f \\\n1010122\n", 1);
        format!(
            "{script}[1010122/*/*/UpdateScript]\nCommands = \\\n\
            INSTALL_TAR_FROM_FILE /mnt/mmc_ovip {} $(MEDIA_ROOT)/{ROOT}/{path} \\\nFINISHED_ECU\n",
            radio().len()
        )
    }

    #[test]
    fn a_tarball_unpacked_twice_is_on_the_medium_once() {
        let script = with_unpack(&script(radio().len()), "Firmware/AUTO/1010121/OVIP/radio.tar.gz");
        let dir = TempDir::new("medium-twice");
        let (count, out) = extract(&dir, test_package(&script));
        assert_eq!(count.unwrap(), 11);
        let mut image = Ext2Reader::open(std::fs::File::open(&out).unwrap()).unwrap();
        let steps = String::from_utf8(image.read_file("steps").unwrap()).unwrap();
        assert_eq!(steps.matches("unpack /mnt/mmc_ovip radio.tar.gz\n").count(), 2);
        assert_eq!(image.read_file("files/radio.tar.gz").unwrap(), radio());
    }

    #[test]
    fn two_tarballs_may_not_share_a_file_name() {
        let other = "Firmware/AUTO/1010122/OVIP/radio.tar.gz";
        let mut package = test_package(&with_unpack(&script(radio().len()), other));
        package.add(other, &radio(), true);
        let dir = TempDir::new("medium-clash");
        let (result, out) = extract(&dir, package);
        assert!(
            matches!(&result, Err(Error::Malformed { reason, .. })
                if reason.contains("1010121/OVIP/radio.tar.gz") && reason.contains(other)),
            "{result:?}"
        );
        assert!(!out.exists());
    }

    #[test]
    fn the_script_must_have_steps() {
        let dir = TempDir::new("medium-none");
        let (result, _) = extract(&dir, test_package("[OrderingScript]\nCommands = \\\n1\n"));
        assert!(matches!(result, Err(Error::Malformed { .. })), "{result:?}");
    }
}
