//! The datastore seed: the update's datastore payloads as one archive for the emulated unit.
//!
//! The payloads the emulator installs onto the eMMC ([`nac_image::datastore::PAYLOADS`]) are
//! gzip-compressed tarballs with paths relative to a partition's mount point. The seed holds the
//! entries of all of them in one plain tar archive, in the update's order, each by its path on
//! the unit (`mnt/mmc_ovip/media/…`) and with owner, mode and date as in the payload. Links stay
//! links: symbolic links point where they did, hard links to the renamed entry they share data
//! with. The guest unpacks the seed into the eMMC's partitions without decompressing anything.

use std::io::{self, BufReader, Read, Write};
use std::ops::ControlFlow;
use std::path::Path;

use flate2::read::GzDecoder;
use nac_image::datastore::{self, PAYLOADS};
use tar::EntryType;

use crate::atomic::write_atomically;
use crate::error::{Error, Result};
use crate::extract::{Payload, Progress};
use crate::key::DecryptionKey;
use crate::package::UpdatePackage;

/// The seed's file name, which changes with what goes into it: a cached seed of that name is
/// current.
pub use nac_image::datastore::seed_file_name;

/// Writes the datastore seed of a firmware package to `out`, decrypting and verifying each
/// payload on the way. Returns the number of entries.
///
/// `out` is written atomically: it is replaced only by a complete seed, whose every payload
/// was verified. `progress` reports the bytes of the package read, and can cancel like in
/// [`Payload::decrypt_into`].
pub fn extract_datastore(
    package: &UpdatePackage,
    key: &DecryptionKey,
    out: &Path,
    mut progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<u64> {
    let payloads = PAYLOADS
        .iter()
        .map(|wanted| Ok((wanted, package.payload_named(wanted.file_name)?)))
        .collect::<Result<Vec<_>>>()?;
    let total = payloads.iter().map(|(_, payload)| payload.stored_size()).sum();
    write_atomically(out, |file| {
        let mut seed = tar::Builder::new(file);
        let (mut read, mut entries) = (0, 0);
        for (wanted, payload) in &payloads {
            entries += merge_payload(&mut seed, wanted, payload, key, |p| {
                progress(Progress { done: read + p.done, total })
            })?;
            read += payload.stored_size();
        }
        seed.finish()?;
        Ok(entries)
    })
}

/// Streams a payload into `seed`: decrypted on this thread into a pipe, from which another
/// thread unpacks it and appends its entries. Returns how many. A payload that fails to verify
/// fails the call after its entries went into `seed`: the seed is then to be discarded.
fn merge_payload<W: Write + Send>(
    seed: &mut tar::Builder<W>,
    wanted: &datastore::Payload,
    payload: &Payload<'_>,
    key: &DecryptionKey,
    progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<u64> {
    let (reader, mut writer) = io::pipe()?;
    std::thread::scope(|scope| {
        let merging = scope
            .spawn(move || append_payload(seed, wanted, BufReader::with_capacity(1 << 16, reader)));
        let decrypted = payload.decrypt_into(Some(key), &mut writer, progress);
        drop(writer);
        let merged = merging.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        match (decrypted, merged) {
            // The merge stopped reading: its error is the cause.
            (Err(Error::Io(err)), Err(merge)) if err.kind() == io::ErrorKind::BrokenPipe => {
                Err(merge)
            }
            (Err(err), _) => Err(err),
            (Ok(_), merged) => merged,
        }
    })
}

/// Appends the entries of a payload's gzip-compressed tarball to `seed`, by their path on the
/// unit, and reads the tarball to its end. Returns how many.
fn append_payload(
    seed: &mut tar::Builder<impl Write>,
    payload: &datastore::Payload,
    tarball: impl Read,
) -> Result<u64> {
    let malformed = |reason: String| Error::malformed(payload.file_name, reason);
    let install_path = |entry: &[u8]| {
        let entry = std::str::from_utf8(entry)
            .map_err(|_| malformed(format!("{} is not UTF-8", String::from_utf8_lossy(entry))))?;
        payload.install_path(entry).map_err(|err| malformed(err.to_string()))
    };
    let mut archive = tar::Archive::new(GzDecoder::new(tarball));
    let mut count = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let Some(path) = install_path(&entry.path_bytes())? else { continue };
        let mut header = entry.header().clone();
        let link = || {
            let target = entry.link_name_bytes().map(|name| name.into_owned());
            target.ok_or_else(|| malformed(format!("the link {path} has no target")))
        };
        match header.entry_type() {
            EntryType::Regular | EntryType::Directory => {
                seed.append_data(&mut header, &path, &mut entry)?;
            }
            EntryType::Symlink => {
                let target = link()?;
                let target = std::str::from_utf8(&target)
                    .map_err(|_| malformed(format!("the target of {path} is not UTF-8")))?;
                seed.append_link(&mut header, &path, target)?;
            }
            EntryType::Link => {
                let target = install_path(&link()?)?
                    .ok_or_else(|| malformed(format!("{path} is a hard link to the root")))?;
                seed.append_link(&mut header, &path, target)?;
            }
            other => return Err(malformed(format!("{path} is of unsupported type {other:?}"))),
        }
        count += 1;
    }
    // The decrypting side writes all of the payload: take what follows the archive's end.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use nac_image::emmc::Partition;

    use super::*;
    use crate::media::Sha256Digest;
    use crate::testutil::{self, LengthForm, TempDir, TestPackage};

    /// What a tarball entry is.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Node {
        Dir,
        File(Vec<u8>),
        Symlink(String),
        HardLink(String),
    }

    /// A gzip-compressed tarball of `entries`, owned by 1001:1004 like the update's.
    fn tarball(entries: &[(&str, Node)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (path, node) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_uid(1001);
            header.set_gid(1004);
            header.set_mtime(1_664_800_000);
            header.set_mode(0o644);
            header.set_size(0);
            match node {
                Node::Dir => {
                    header.set_entry_type(EntryType::Directory);
                    header.set_mode(0o755);
                    builder.append_data(&mut header, path, std::io::empty()).unwrap();
                }
                Node::File(data) if path.contains("..") => {
                    // `tar` refuses to write such names, as a careful writer would.
                    header.set_size(data.len() as u64);
                    header.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
                    header.set_cksum();
                    builder.append(&header, data.as_slice()).unwrap();
                }
                Node::File(data) => {
                    header.set_size(data.len() as u64);
                    builder.append_data(&mut header, path, data.as_slice()).unwrap();
                }
                Node::Symlink(target) | Node::HardLink(target) => {
                    let kind = match node {
                        Node::Symlink(_) => EntryType::Symlink,
                        _ => EntryType::Link,
                    };
                    header.set_entry_type(kind);
                    builder.append_link(&mut header, path, target).unwrap();
                }
            }
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    /// The entries of an uncompressed tar archive, with owner and mode.
    fn entries(archive: &[u8]) -> BTreeMap<String, (Node, u64, u64, u32)> {
        let mut archive = tar::Archive::new(archive);
        let mut entries = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let header = entry.header().clone();
            let link = || String::from_utf8(entry.link_name_bytes().unwrap().into_owned()).unwrap();
            let node = match header.entry_type() {
                EntryType::Directory => Node::Dir,
                EntryType::Symlink => Node::Symlink(link()),
                EntryType::Link => Node::HardLink(link()),
                _ => {
                    let mut data = Vec::new();
                    entry.read_to_end(&mut data).unwrap();
                    Node::File(data)
                }
            };
            let path = String::from_utf8(entry.path_bytes().into_owned()).unwrap();
            let owner = (header.uid().unwrap(), header.gid().unwrap(), header.mode().unwrap());
            entries.insert(path, (node, owner.0, owner.1, owner.2));
        }
        entries
    }

    /// The last datastore payload, which [`package`] adds the extra entries to.
    const LAST: datastore::Payload = PAYLOADS[PAYLOADS.len() - 1];

    /// A firmware package with an encrypted tarball for every datastore payload, each holding a
    /// file named after it; the [`LAST`] one also holds `extra`.
    fn package(dir: &Path, extra: &[(&str, Node)]) -> UpdatePackage {
        UpdatePackage::open(test_package(extra).write(dir)).unwrap()
    }

    fn test_package(extra: &[(&str, Node)]) -> TestPackage {
        let mut test_package = TestPackage::firmware(b"fs", 1);
        for (i, payload) in PAYLOADS.iter().enumerate() {
            let mut content = vec![("./", Node::Dir), ("./media/", Node::Dir)];
            let marker = format!("./media/{}", payload.file_name);
            content.push((&marker, Node::File(payload.file_name.as_bytes().to_vec())));
            if *payload == LAST {
                content.extend(extra.iter().cloned());
            }
            let tarball = tarball(&content);
            let path =
                format!("{}/Firmware/AUTO/{i}/OVIP/{}", TestPackage::MEDIA_ROOT, payload.file_name);
            test_package.hashes.push((path.clone(), Sha256Digest::of(&tarball)));
            test_package.files.push((path, testutil::envelope(&tarball, LengthForm::FourBytes)));
        }
        test_package
    }

    #[test]
    fn the_seed_holds_every_entry_by_its_path_on_the_unit() {
        let dir = TempDir::new("datastore-seed");
        let long = format!("./media/datastore/{}/default.qm", "d".repeat(120));
        let package = package(
            dir.path(),
            &[
                ("./media/datastore/", Node::Dir),
                (&long, Node::File(b"qm".to_vec())),
                ("./media/datastore/lang", Node::Symlink("/usr/share/lang".into())),
                ("./media/datastore/again.qm", Node::HardLink(long.clone())),
            ],
        );
        let out = dir.path().join("datastore.tar");
        let mut last = None;
        let count = extract_datastore(&package, testutil::key(), &out, |p| {
            last = Some(p);
            ControlFlow::Continue(())
        })
        .unwrap();

        let archive = fs::read(&out).unwrap();
        let listed = tar::Archive::new(archive.as_slice()).entries().unwrap().count();
        // The read-only payloads' `./media/` is listed by each of them; nothing else twice.
        let read_only = PAYLOADS.iter().filter(|p| p.partition == Partition::DATASTORE).count();
        let seed = entries(&archive);
        assert_eq!((count, seed.len()), (listed as u64, listed - (read_only - 1)));
        let long_path = format!("mnt/mmc_ovip{}", &long[1..]);
        let ro = |path: &str| seed[&format!("mnt/mmc_ovip/media/{path}")].0.clone();
        assert_eq!(seed[&long_path], (Node::File(b"qm".to_vec()), 1001, 1004, 0o644));
        assert_eq!(ro("datastore/lang"), Node::Symlink("/usr/share/lang".into()));
        assert_eq!(ro("datastore/again.qm"), Node::HardLink(long_path));
        assert_eq!(seed["mnt/mmc_ovip/media"].0, Node::Dir);
        let rw = "mnt/mmc_ovip_rw/media/datastore_rw-app-data-resource.tar.gz";
        assert_eq!(seed[rw].0, Node::File(b"datastore_rw-app-data-resource.tar.gz".to_vec()));
        assert!(!seed.contains_key("mnt/mmc_ovip"), "the tarball's root is the mount point");

        let total = package.payloads().map(|p| p.unwrap().stored_size()).sum::<u64>()
            - package.rootfs().unwrap().stored_size()
            - package.payload(TestPackage::PLAIN_PAYLOAD).unwrap().stored_size();
        assert_eq!(last, Some(Progress { done: total, total }));
        let files: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files.len(), 2, "the package and the seed, nothing else: {files:?}");
    }

    #[test]
    fn entries_outside_their_partition_fail_the_seed() {
        let dir = TempDir::new("datastore-escape");
        let package = package(dir.path(), &[("./../etc/passwd", Node::File(b"x".to_vec()))]);
        let out = dir.path().join("datastore.tar");
        let err = extract_datastore(&package, testutil::key(), &out, |_| ControlFlow::Continue(()))
            .unwrap_err();
        assert!(matches!(&err, Error::Malformed { what, .. } if *what == LAST.file_name), "{err}");
        assert!(!out.exists());
    }

    #[test]
    fn a_payload_that_fails_to_verify_fails_the_seed() {
        let dir = TempDir::new("datastore-mismatch");
        let mut test_package = test_package(&[]);
        test_package.hashes.last_mut().unwrap().1 = Sha256Digest::of(b"other");
        let package = UpdatePackage::open(test_package.write(dir.path())).unwrap();
        let out = dir.path().join("datastore.tar");
        let err = extract_datastore(&package, testutil::key(), &out, |_| ControlFlow::Continue(()))
            .unwrap_err();
        assert!(matches!(err, Error::HashMismatch { .. }), "{err}");
        assert!(!out.exists());
    }

    #[test]
    fn cancelling_leaves_no_seed() {
        let dir = TempDir::new("datastore-cancel");
        let package = package(dir.path(), &[]);
        let out = dir.path().join("datastore.tar");
        let err = extract_datastore(&package, testutil::key(), &out, |_| ControlFlow::Break(()))
            .unwrap_err();
        assert!(matches!(err, Error::Cancelled), "{err}");
        assert!(!out.exists());
    }

    #[test]
    fn a_package_without_the_datastore_is_reported() {
        let dir = TempDir::new("datastore-missing");
        let package =
            UpdatePackage::open(TestPackage::firmware(b"fs", 1).write(dir.path())).unwrap();
        let out = dir.path().join("datastore.tar");
        let err = extract_datastore(&package, testutil::key(), &out, |_| ControlFlow::Continue(()))
            .unwrap_err();
        assert!(matches!(err, Error::MissingMember(name) if name == PAYLOADS[0].file_name));
    }
}
