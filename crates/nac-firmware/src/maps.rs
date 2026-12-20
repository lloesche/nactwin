//! The map image: a map update installed into the navigation folder, as the ext2 image the
//! emulated unit mounts (see `nac_image::maps`).
//!
//! The image holds what the unit's navigation folder holds once the update is installed:
//!
//! - the map packages (`*.ttpkg`, see [`crate::ttpkg`]) unpacked into
//!   `map/<package dir>/`, as GenKit does it, the folder named after the packages' id;
//! - `map/current`, which GenKit links to the folder holding the map's `.meta` file (the
//!   region's databases);
//! - the files of the update's `.ipk`, the map's version markers, which opkg installs into the
//!   navigation folder.
//!
//! Every payload is verified against `HashList.ini` as it streams into the image, and every
//! file of the map packages against the packages' list of files (`files.sha256sum`), as GenKit
//! does; nothing is unpacked anywhere first. What GenKit does beyond that (checking the list's
//! signature and the map's licence for the unit) is left to the navigation.
//!
//! The image is sized for its entries by a first pass over the packages, which reads only the
//! archives' headers and seeks past the files' data. That pass is trusted with nothing but the
//! image's size: should the second find other entries, it fails as an image too small does.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::Path;

use nac_image::ext2::{Ext2Builder, Metadata, Tally};
use nac_image::maps::{
    CURRENT_LINK, MAP_DIR, MARKER_PACKAGE, MARKER_VERSION, current_target, package_dir,
};
use sha2::{Digest, Sha256};
use tar::EntryType;

use crate::atomic::write_atomically;
use crate::error::{Error, Result};
use crate::extract::{Payload, Progress};
use crate::image::ImageSetup;
use crate::ipk;
use crate::media::Sha256Digest;
use crate::package::{Member, PackageKind, UpdatePackage};
use crate::ttpkg::TomTomPackage;

/// The image's file name, which changes with the map update and with how images are made.
pub use nac_image::maps::image_file_name;

/// The packages' own files are small; a larger one isn't what it claims to be.
const PACKAGE_ID_MAX: u64 = 256;
const FILE_LIST_MAX: u64 = 4 << 20;
/// The packages' list of files with their SHA-256, and its signature, which it doesn't list.
const FILE_LIST: &str = "files.sha256sum";
const FILE_LIST_SIGNATURE: &str = "files.sha256sum.p7s";
/// Where the update's `.ipk` puts its files: the navigation folder, below `/`.
const IPK_ROOT: &str = "media/datastore/nav";

/// What an image holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapImage {
    /// The map packages' id (`package.id`).
    pub package_id: String,
    /// The folder of the map's databases, relative to the map folder (`map/current`'s target).
    pub map_path: String,
    /// The files in the image.
    pub files: u64,
}

/// Writes the map image of a map update to `out`. `out` is written atomically: it is replaced
/// only by a complete image, whose every payload was verified. `progress` reports the bytes of
/// the package read, and can cancel as in [`Payload::decrypt_into`].
pub fn extract_maps(
    package: &UpdatePackage,
    out: &Path,
    mut progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<MapImage> {
    if package.kind() != PackageKind::Map {
        let update = &package.info().update_type;
        return Err(Error::malformed("map update", format!("{update} is no map update")));
    }
    let packages = package
        .map_packages()
        .map(|member| package.payload(member.path()))
        .collect::<Result<Vec<_>>>()?;
    if packages.is_empty() {
        return Err(Error::MissingMember("the map packages (*.ttpkg)".into()));
    }
    let ipk = package.payload_with_extension(".ipk")?;
    let total = packages.iter().map(Payload::stored_size).sum::<u64>() + ipk.stored_size();
    let mut markers = Vec::new();
    ipk.decrypt_into(None, &mut markers, |p| progress(Progress { done: p.done, total }))?;
    let control = ipk::control(&markers)?;
    let info = package.info();
    if control.package != info.update_type
        || control.version != info.version
        || nac_image::medium::plain_name(&control.package).is_err()
        || nac_image::medium::word(&control.version).is_err()
    {
        return Err(Error::malformed("map update", "unexpected marker package name or version"));
    }
    let version = format!("{} {}\n", control.package, control.version);

    let mut entries = tally(package, &packages, &markers)?;
    entries.add_file(MARKER_PACKAGE, markers.len() as u64);
    entries.add_file(MARKER_VERSION, version.len() as u64);
    let ImageSetup { options, folder } = ImageSetup::new(package, &entries, "nac-maps");
    write_atomically(out, |file| {
        let mut install = Install {
            image: Ext2Builder::new(file, options, folder)?,
            folder,
            package: None,
            map_path: None,
            files: 0,
            digests: BTreeMap::new(),
            file_list: None,
        };
        install.image.add_dir(MAP_DIR, folder)?;
        let mut read = ipk.stored_size();
        for payload in &packages {
            install
                .unpack_package(payload, |p| progress(Progress { done: read + p.done, total }))?;
            read += payload.stored_size();
        }
        install.verify_files()?;
        let (package_id, map_path) = install.link_current()?;
        install.add_markers(&markers)?;
        // The extracted files alone do not tell the unit's software inventory about the map.
        let meta = Metadata { mode: 0o644, ..folder };
        for (name, mut bytes) in
            [(MARKER_PACKAGE, markers.as_slice()), (MARKER_VERSION, version.as_bytes())]
        {
            install.add_file(name, meta, bytes.len() as u64, &mut bytes)?;
        }
        let files = install.files;
        install.image.finish()?;
        Ok(MapImage { package_id, map_path, files })
    })
}

/// An image being filled.
struct Install<W: Write + Seek> {
    image: Ext2Builder<W>,
    /// The folders the install makes itself; its links are theirs, open to all.
    folder: Metadata,
    /// The packages' id and what their `package.id` said, once seen.
    package: Option<(String, Option<String>)>,
    map_path: Option<String>,
    files: u64,
    /// The SHA-256 of every file of the packages, by its path in the packages.
    digests: BTreeMap<String, Sha256Digest>,
    /// The packages' `files.sha256sum`, once seen.
    file_list: Option<String>,
}

impl<W: Write + Seek + Send> Install<W> {
    /// Adds a file, and returns its SHA-256.
    fn add_file(
        &mut self,
        path: &str,
        meta: Metadata,
        size: u64,
        data: &mut impl Read,
    ) -> Result<Sha256Digest> {
        let mut hashing = HashingReader { inner: data, hasher: Sha256::new() };
        self.image.add_file(path, meta, size, &mut hashing)?;
        self.files += 1;
        Ok(hashing.hasher.into())
    }

    /// Unpacks a map package into its folder, verifying it on the way.
    fn unpack_package(
        &mut self,
        payload: &Payload<'_>,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<()> {
        let name = payload.path();
        payload.stream_into(
            None,
            |mut reader| {
                let package = TomTomPackage::open(&mut reader)?;
                let id = package.id().to_owned();
                match &self.package {
                    None => {
                        self.package = Some((id.clone(), None));
                        let folder = format!("{MAP_DIR}/{}", package_dir(&id));
                        self.image.add_dir(&folder, self.folder)?;
                    }
                    Some((first, _)) if *first != id => {
                        let reason = format!("{name} is of package {id}, the others of {first}");
                        return Err(Error::malformed("map update", reason));
                    }
                    Some(_) => {}
                }
                let folder = format!("{MAP_DIR}/{}", package_dir(&id));
                let mut archive = tar::Archive::new(package.into_archive());
                for entry in archive.entries()? {
                    self.add_entry(&folder, &mut entry?)?;
                }
                // What follows the archive's end (padding) is read too: the payload is verified
                // as a whole.
                io::copy(&mut archive.into_inner(), &mut io::sink())?;
                Ok(())
            },
            progress,
        )
    }

    /// Adds an entry of a package's archive below `folder`.
    fn add_entry(&mut self, folder: &str, entry: &mut tar::Entry<'_, impl Read>) -> Result<()> {
        let Some(path) = entry_path(&entry.path_bytes())? else { return Ok(()) };
        let (meta, kind) = (metadata(entry.header())?, entry.header().entry_type());
        let target = format!("{folder}/{path}");
        match kind {
            EntryType::Directory => self.image.add_dir(&target, meta)?,
            EntryType::Regular if path == "package.id" => {
                let id = read_small(entry, PACKAGE_ID_MAX, &path)?;
                let digest = self.add_file(&target, meta, id.len() as u64, &mut id.as_bytes())?;
                self.digests.insert(path, digest);
                if let Some((_, recorded)) = &mut self.package {
                    *recorded = Some(id.trim().to_owned());
                }
            }
            EntryType::Regular if path == FILE_LIST => {
                let list = read_small(entry, FILE_LIST_MAX, &path)?;
                self.add_file(&target, meta, list.len() as u64, &mut list.as_bytes())?;
                self.file_list = Some(list);
            }
            EntryType::Regular => {
                let size = entry.size();
                let digest = self.add_file(&target, meta, size, entry)?;
                self.digests.insert(path.clone(), digest);
                if self.map_path.is_none() {
                    self.map_path = map_path(folder, &path);
                }
            }
            EntryType::Symlink => {
                let link = entry.link_name_bytes().unwrap_or_default();
                let link = String::from_utf8(link.into_owned())
                    .map_err(|_| Error::malformed("map package", format!("{path}'s target")))?;
                self.image.add_symlink(&target, meta, &link)?;
            }
            other => {
                let reason = format!("{path} is of unsupported type {other:?}");
                return Err(Error::malformed("map package", reason));
            }
        }
        Ok(())
    }

    /// Checks every file of the packages against their list of files: each listed one must be
    /// there with its SHA-256, and each one there must be listed (but the list's signature).
    fn verify_files(&mut self) -> Result<()> {
        let list = self.file_list.take().ok_or_else(|| Error::MissingMember(FILE_LIST.into()))?;
        let malformed = |reason: String| Error::malformed("map package", reason);
        let mut listed = BTreeMap::new();
        for line in list.lines().filter(|line| !line.trim().is_empty()) {
            // `sha256sum`'s format: the digest, a space, and a space or `*`, then the path.
            let (digest, path) = line
                .split_once(' ')
                .map(|(digest, rest)| (digest, rest.trim_start_matches([' ', '*'])))
                .ok_or_else(|| malformed(format!("{FILE_LIST}: {line:?}")))?;
            let digest: Sha256Digest = digest.parse().map_err(malformed)?;
            listed.insert(path.to_owned(), digest);
        }
        for (path, expected) in &listed {
            let actual =
                *self.digests.get(path).ok_or_else(|| Error::MissingMember(path.clone()))?;
            if actual != *expected {
                return Err(malformed(format!(
                    "{path}: SHA-256 is {actual}, {FILE_LIST} lists {expected}"
                )));
            }
        }
        let unlisted = self
            .digests
            .keys()
            .find(|path| !listed.contains_key(*path) && path.as_str() != FILE_LIST_SIGNATURE);
        match unlisted {
            Some(path) => Err(malformed(format!("{path} is not in {FILE_LIST}"))),
            None => Ok(()),
        }
    }

    /// Links `map/current` to the map, after checking the packages' `package.id`. Returns the
    /// packages' id and the map's folder.
    fn link_current(&mut self) -> Result<(String, String)> {
        let malformed = |reason: &str| Error::malformed("map package", reason.to_owned());
        let Some((id, recorded)) = &self.package else { unreachable!("a package was read") };
        match recorded {
            Some(recorded) if recorded == id => {}
            Some(recorded) => return Err(malformed(&format!("package.id {recorded}, not {id}"))),
            None => return Err(malformed("no package.id")),
        }
        let map_path = self.map_path.clone().ok_or_else(|| malformed("no .meta file"))?;
        let link = Metadata { mode: 0o777, ..self.folder };
        self.image.add_symlink(CURRENT_LINK, link, &current_target(&map_path))?;
        Ok((id.clone(), map_path))
    }

    /// Adds the files of the update's `.ipk`, which go into the navigation folder.
    fn add_markers(&mut self, ipk: &[u8]) -> Result<()> {
        let mut archive = ipk::data_archive(ipk)?;
        for entry in archive.entries()? {
            let mut entry = entry?;
            let Some(path) = entry_path(&entry.path_bytes())? else { continue };
            let Some(name) = marker_target(&path)? else { continue };
            let (meta, kind) = (metadata(entry.header())?, entry.header().entry_type());
            match kind {
                EntryType::Directory => self.image.add_dir(name, meta)?,
                EntryType::Regular => {
                    let size = entry.size();
                    self.add_file(name, meta, size, &mut entry)?;
                }
                other => {
                    let reason = format!("{path} is of unsupported type {other:?}");
                    return Err(Error::malformed("map update's .ipk", reason));
                }
            }
        }
        Ok(())
    }
}

/// Counts what the image will hold: the map packages' entries, from their archives' headers
/// only, the markers, and what the install makes itself. Sizing is all this is good for: the
/// packages are verified as they are written, and only then.
fn tally(package: &UpdatePackage, payloads: &[Payload<'_>], markers: &[u8]) -> Result<Tally> {
    let mut tally = Tally::new();
    tally.add_dir(MAP_DIR);
    let mut map = None;
    for payload in payloads {
        // Map packages are stored whole and unencrypted, so their headers can be read in place.
        let [member] = payload.parts() else {
            let reason = format!("{} is stored in parts", payload.path());
            return Err(Error::malformed("map update", reason));
        };
        let package = TomTomPackage::open(MemberFile::open(package, member)?)?;
        let folder = format!("{MAP_DIR}/{}", package_dir(package.id()));
        tally.add_dir(&folder);
        let mut archive = tar::Archive::new(package.into_archive());
        for entry in archive.entries_with_seek()? {
            let entry = entry?;
            let Some(path) = entry_path(&entry.path_bytes())? else { continue };
            let target = format!("{folder}/{path}");
            match entry.header().entry_type() {
                EntryType::Directory => tally.add_dir(&target),
                EntryType::Regular => {
                    tally.add_file(&target, entry.size());
                    map = map.or_else(|| map_path(&folder, &path));
                }
                EntryType::Symlink => {
                    let link = entry.link_name_bytes().unwrap_or_default();
                    tally.add_symlink(&target, link.len());
                }
                // Refused when written.
                _ => {}
            }
        }
    }
    if let Some(map) = map {
        tally.add_symlink(CURRENT_LINK, current_target(&map).len());
    }
    let mut archive = ipk::data_archive(markers)?;
    for entry in archive.entries()? {
        let entry = entry?;
        let Some(path) = entry_path(&entry.path_bytes())? else { continue };
        let Some(name) = marker_target(&path)? else { continue };
        match entry.header().entry_type() {
            EntryType::Directory => tally.add_dir(name),
            _ => tally.add_file(name, entry.size()),
        }
    }
    Ok(tally)
}

/// A member of the update archive as a file of its own, to read and seek in.
struct MemberFile {
    file: File,
    /// Where the member starts in the archive.
    start: u64,
    len: u64,
    position: u64,
}

impl MemberFile {
    fn open(package: &UpdatePackage, member: &Member) -> Result<Self> {
        let window = package.read_member(member)?;
        let len = window.limit();
        let mut file = window.into_inner();
        let start = file.stream_position()?;
        Ok(MemberFile { file, start, len, position: 0 })
    }
}

impl Read for MemberFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.len.saturating_sub(self.position);
        let len = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let read = self.file.read(&mut buf[..len])?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for MemberFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        };
        let position = position.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "a seek before the member's start")
        })?;
        self.file.seek(SeekFrom::Start(self.start + position))?;
        self.position = position;
        Ok(position)
    }
}

/// GenKit's map: the folder holding the map's `.meta` file, relative to the map folder, if the
/// file at `path` of the package unpacked into `folder` is that.
fn map_path(folder: &str, path: &str) -> Option<String> {
    if !path.ends_with(".meta") {
        return None;
    }
    let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    let package_folder = folder.trim_start_matches(&format!("{MAP_DIR}/"));
    Some(format!("{package_folder}/{parent}"))
}

/// Where an entry of the update's `.ipk` goes in the image: the navigation folder is its root
/// (`""`), and the folders above that are no part of it (`None`).
fn marker_target(path: &str) -> Result<Option<&str>> {
    if path == IPK_ROOT {
        return Ok(Some(""));
    }
    if IPK_ROOT.starts_with(&format!("{path}/")) {
        return Ok(None);
    }
    let name = path.strip_prefix(IPK_ROOT).and_then(|rest| rest.strip_prefix('/'));
    let outside = || Error::malformed("map update's .ipk", format!("{path} is outside {IPK_ROOT}"));
    name.map(Some).ok_or_else(outside)
}

/// Reads a small file of a package whole.
fn read_small(entry: &mut impl Read, max: u64, path: &str) -> Result<String> {
    let mut content = String::new();
    entry.take(max + 1).read_to_string(&mut content)?;
    if content.len() as u64 > max {
        return Err(Error::malformed("map package", format!("{path} is over {max} bytes")));
    }
    Ok(content)
}

/// Hashes what is read through it.
struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.inner.read(buf)?;
        self.hasher.update(&buf[..len]);
        Ok(len)
    }
}

/// An archive entry's owner, permissions and date.
fn metadata(header: &tar::Header) -> Result<Metadata> {
    Ok(Metadata {
        uid: header.uid()? as u32,
        gid: header.gid()? as u32,
        mode: (header.mode()? & 0o7777) as u16,
        mtime: header.mtime()? as u32,
    })
}

/// An archive entry's path without `./` and a trailing `/`; `None` for the archive's root.
/// Paths leaving the archive are refused.
fn entry_path(bytes: &[u8]) -> Result<Option<String>> {
    let path = std::str::from_utf8(bytes)
        .map_err(|_| Error::malformed("map package", "a path is not UTF-8"))?;
    let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty() && *c != ".").collect();
    if path.starts_with('/') || components.contains(&"..") {
        return Err(Error::malformed("map package", format!("{path} leaves the archive")));
    }
    Ok((!components.is_empty()).then(|| components.join("/")))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use nac_image::ext2::{Ext2Reader, FileType};

    use super::*;
    use crate::testutil::{TempDir, TestPackage};
    use crate::{ipk, ttpkg};

    const ID: &str = "0158-ab";
    const NAME: &str = "0158-ab_1_arm";
    const DATA: &str = "0158-ab_1_arm_data";

    /// A tar archive of `entries`; a path ending in `/` is a folder.
    fn tar(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content) in entries {
            let mut header = tar::Header::new_gnu();
            let folder = path.ends_with('/');
            header.set_entry_type(if folder { EntryType::Directory } else { EntryType::Regular });
            header.set_mode(if folder { 0o755 } else { 0o644 });
            header.set_mtime(1_700_000_000);
            header.set_uid(0);
            header.set_gid(0);
            header.set_size(content.len() as u64);
            builder.append_data(&mut header, path, content.as_slice()).unwrap();
        }
        builder.into_inner().unwrap()
    }

    /// The parts of a map: database files in two packages, the package's own files in the last.
    struct Map {
        parts: Vec<Vec<(String, Vec<u8>)>>,
    }

    impl Map {
        fn new() -> Self {
            let file = |name: &str, content: Vec<u8>| (format!("{DATA}/Europe/{name}"), content);
            let big: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 253) as u8).collect();
            let first = vec![(format!("{DATA}/"), vec![]), (format!("{DATA}/Europe/"), vec![])];
            let mut part0 = first.clone();
            part0.push(file("cnode.dat", big));
            let mut part1 = first;
            part1.push(file("Europe-1.meta", b"meta".to_vec()));
            part1.push((format!("{DATA}/Europe/nds/"), vec![]));
            part1.push(file("nds/ROOT.NDS", b"root".to_vec()));
            Map { parts: vec![part0, part1] }
        }

        /// The packages, with `package.id` and the list of files (of `listed` files, as
        /// `adjust` leaves it) added to the last.
        fn packages(&self, package_id: &str, adjust: impl Fn(&mut Vec<String>)) -> Vec<Vec<u8>> {
            let mut parts = self.parts.clone();
            let own = vec![("package.id".to_owned(), package_id.as_bytes().to_vec())];
            let mut lines: Vec<String> = parts
                .iter()
                .flatten()
                .chain(&own)
                .filter(|(path, _)| !path.ends_with('/'))
                .map(|(path, content)| format!("{}  {path}", Sha256Digest::of(content)))
                .collect();
            adjust(&mut lines);
            let last = parts.last_mut().unwrap();
            last.extend(own);
            last.push((FILE_LIST.into(), (lines.join("\n") + "\n").into_bytes()));
            last.push((FILE_LIST_SIGNATURE.into(), b"signature".to_vec()));
            parts.iter().map(|part| ttpkg::tests::package(NAME, &tar(part))).collect()
        }
    }

    /// A map update of `packages` and an `.ipk` with the version markers.
    fn update(dir: &Path, packages: Vec<Vec<u8>>) -> UpdatePackage {
        UpdatePackage::open(test_package(packages).write(dir)).unwrap()
    }

    fn test_package(packages: Vec<Vec<u8>>) -> TestPackage {
        let mut test_package = TestPackage::map();
        let root = TestPackage::MEDIA_ROOT;
        test_package.files.clear();
        for (i, package) in packages.into_iter().enumerate() {
            test_package
                .files
                .push((format!("{root}/Data/data-pkg/NAV/MAP/MAP_{i}.ttpkg"), package));
        }
        let markers = ipk::tests::named_package(
            "map-eur",
            "28.0.0-r0",
            &[
                ("./", b""),
                ("./media/", b""),
                ("./media/datastore/", b""),
                ("./media/datastore/nav/", b""),
                ("./media/datastore/nav/eur-28.0.0", b""),
            ],
        );
        test_package.files.push((format!("{root}/Data/packages/map-eur.ipk"), markers));
        test_package.hashes = test_package
            .files
            .iter()
            .map(|(p, data)| (p.clone(), Sha256Digest::of(data)))
            .collect();
        test_package
    }

    fn extract(dir: &TempDir, packages: Vec<Vec<u8>>) -> (Result<MapImage>, std::path::PathBuf) {
        let package = update(dir.path(), packages);
        let out = dir.path().join("maps.img");
        (extract_maps(&package, &out, |_| ControlFlow::Continue(())), out)
    }

    #[test]
    fn a_marker_for_another_version_is_rejected_before_writing_the_image() {
        let dir = TempDir::new("maps-version");
        let mut package = test_package(Map::new().packages(ID, |_| {}));
        package.update_info = package.update_info.replace("28.0.0-r0", "29.0.0-r0");
        let update = UpdatePackage::open(package.write(dir.path())).unwrap();
        let out = dir.path().join("maps.img");
        let error = extract_maps(&update, &out, |_| ControlFlow::Continue(())).unwrap_err();
        assert!(error.to_string().contains("unexpected marker"), "{error}");
        assert!(!out.exists());
    }

    #[test]
    fn installs_the_packages_into_one_folder_with_current_linking_the_map() {
        let dir = TempDir::new("maps-image");
        let map = Map::new();
        let (image, out) = extract(&dir, map.packages(ID, |_| {}));
        let image = image.unwrap();
        assert_eq!(image.package_id, ID);
        assert_eq!(image.map_path, format!("0158ab/{DATA}/Europe"));
        // Six navigation files, a marker, the package and its identity.
        assert_eq!(image.files, 9);
        // Sized for what it holds: a few hundred kilobytes, and some room.
        let size = fs::metadata(&out).unwrap().len();
        assert!(size < 2 << 20, "{size} bytes");

        let mut fs = Ext2Reader::open(File::open(&out).unwrap()).unwrap();
        let europe = format!("map/0158ab/{DATA}/Europe");
        for (path, content) in map.parts.iter().flatten().filter(|(path, _)| !path.ends_with('/')) {
            assert_eq!(fs.read_file(&format!("map/0158ab/{path}")).unwrap(), *content, "{path}");
        }
        assert_eq!(fs.read_file("map/0158ab/package.id").unwrap(), ID.as_bytes());
        assert_eq!(fs.stat(&europe).unwrap().kind, FileType::Directory);
        let current = fs.read_link(CURRENT_LINK).unwrap();
        assert_eq!(current, format!("/media/datastore/nav/{europe}"));
        assert_eq!(fs.stat("eur-28.0.0").unwrap().kind, FileType::File);
        let root: Vec<_> = fs.read_dir("").unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(
            root,
            [".", "..", "lost+found", "map", "eur-28.0.0", MARKER_PACKAGE, MARKER_VERSION]
        );
        let control = ipk::control(&fs.read_file(MARKER_PACKAGE).unwrap()).unwrap();
        assert_eq!(control.package, "map-eur");
        assert_eq!(fs.read_file(MARKER_VERSION).unwrap(), b"map-eur 28.0.0-r0\n");
    }

    #[test]
    fn a_package_that_differs_from_the_hash_list_fails() {
        let dir = TempDir::new("maps-tampered");
        let mut test_package = test_package(Map::new().packages(ID, |_| {}));
        // In cnode.dat's data, which only the second pass reads.
        let first = &mut test_package.files[0].1;
        let at = first.len() / 2;
        first[at] ^= 0xFF;
        let package = UpdatePackage::open(test_package.write(dir.path())).unwrap();
        let out = dir.path().join("maps.img");
        let result = extract_maps(&package, &out, |_| ControlFlow::Continue(()));
        assert!(matches!(result, Err(Error::HashMismatch { .. })), "{result:?}");
        assert!(!out.exists());
    }

    #[test]
    fn every_file_must_match_the_list() {
        let dir = TempDir::new("maps-mismatch");
        let map = Map::new();
        let wrong = |lines: &mut Vec<String>| {
            lines[0] = format!("{}  {}", Sha256Digest::of(b"other"), map.parts[0][2].0);
        };
        let (result, out) = extract(&dir, map.packages(ID, wrong));
        assert!(matches!(result, Err(Error::Malformed { .. })), "{result:?}");
        assert!(!out.exists());

        let unlisted = |lines: &mut Vec<String>| {
            lines.retain(|line| !line.ends_with("ROOT.NDS"));
        };
        let (result, _) = extract(&dir, map.packages(ID, unlisted));
        assert!(
            matches!(&result, Err(Error::Malformed { reason, .. })
            if reason.contains("ROOT.NDS is not in")),
            "{result:?}"
        );

        let missing = |lines: &mut Vec<String>| {
            lines.push(format!("{}  {DATA}/Europe/absent.dat", Sha256Digest::of(b"")));
        };
        let (result, _) = extract(&dir, map.packages(ID, missing));
        assert!(matches!(&result, Err(Error::MissingMember(path)) if path.ends_with("absent.dat")));
    }

    #[test]
    fn the_package_id_must_be_the_packages() {
        let dir = TempDir::new("maps-id");
        let (result, _) = extract(&dir, Map::new().packages("9999-ff", |_| {}));
        assert!(
            matches!(&result, Err(Error::Malformed { reason, .. })
            if reason.contains("package.id")),
            "{result:?}"
        );
    }

    #[test]
    fn a_firmware_update_is_no_map_update() {
        let dir = TempDir::new("maps-firmware");
        let package =
            UpdatePackage::open(TestPackage::firmware(b"fs", 1).write(dir.path())).unwrap();
        let out = dir.path().join("maps.img");
        let result = extract_maps(&package, &out, |_| ControlFlow::Continue(()));
        assert!(matches!(result, Err(Error::Malformed { .. })), "{result:?}");
    }

    #[test]
    fn entry_paths_stay_in_the_archive() {
        assert_eq!(entry_path(b"./a/b/").unwrap().as_deref(), Some("a/b"));
        assert_eq!(entry_path(b"./").unwrap(), None);
        assert!(entry_path(b"a/../../etc").is_err());
        assert!(entry_path(b"/etc/passwd").is_err());
    }
}
