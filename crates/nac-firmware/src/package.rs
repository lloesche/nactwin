//! An update package: the tar archive of a USB-stick update medium.
//!
//! ```text
//! UpdateInfo.xml                          identity, for PC-side tools
//! SWL/<media ID>/MediaHeader/MediaVersion.ini
//! SWL/<media ID>/HashList.ini
//! SWL/<media ID>/Firmware/…               firmware payloads, or
//! SWL/<media ID>/Data/…                   data payloads such as maps
//! ```

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::media::{HashList, MediaVersion, Sha256Digest};

/// What a package updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    /// The head unit's software (`ovip-int-firmware-version`).
    Firmware,
    /// Navigation maps (`map-<region>`).
    Map,
    /// Any other update type.
    Other,
}

/// The package's `UpdateInfo.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// E.g. `ovip-int-firmware-version` or `map-eur`.
    pub update_type: String,
    /// E.g. `21.08.90.52_NAC-r0`.
    pub version: String,
    /// E.g. `CONTINENTAL` or `TOMTOM`.
    pub provider: String,
    /// The head units the update is for, e.g. `NAC_EUR_WAVE2`.
    pub ecu_types: Vec<String>,
    /// The media ID: the package's files are below `SWL/<media ID>/`.
    pub media_id: String,
}

impl UpdateInfo {
    const FILE: &str = "UpdateInfo.xml";

    pub fn parse(xml: &str) -> Result<Self> {
        let malformed = |reason: String| Error::malformed(Self::FILE, reason);
        let document = roxmltree::Document::parse(xml).map_err(|e| malformed(e.to_string()))?;
        let root = document.root_element();
        if !root.has_tag_name("UpdateInfo") {
            return Err(malformed(format!("root element is <{}>", root.tag_name().name())));
        }
        let text = |name: &str| {
            root.children()
                .find(|node| node.has_tag_name(name))
                .and_then(|node| node.text())
                .map(|text| text.trim().to_owned())
                .ok_or_else(|| malformed(format!("<{name}> is missing")))
        };
        let ecu_types = root
            .children()
            .filter(|node| node.has_tag_name("EcuCompatibilityList"))
            .flat_map(|list| list.children().filter(|node| node.has_tag_name("EcuType")))
            .filter_map(|node| node.text().map(|text| text.trim().to_owned()))
            .collect();
        Ok(UpdateInfo {
            update_type: text("UpdateType")?,
            version: text("UpdateVersion")?,
            provider: text("UpdateProvider")?,
            ecu_types,
            media_id: text("UpdateID")?,
        })
    }

    pub fn kind(&self) -> PackageKind {
        match self.update_type.as_str() {
            "ovip-int-firmware-version" => PackageKind::Firmware,
            t if t.starts_with("map-") => PackageKind::Map,
            _ => PackageKind::Other,
        }
    }
}

/// A file in the package archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    path: String,
    /// Where the file's data starts in the archive.
    offset: u64,
    size: u64,
}

impl Member {
    /// The path in the archive, e.g. `SWL/<media ID>/HashList.ini`.
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn size(&self) -> u64 {
        self.size
    }
}

/// An opened update package: its identity, metadata and an index of its files.
///
/// Opening reads only the tar headers and the small metadata files; payloads are read on demand
/// with [`UpdatePackage::read_member`].
#[derive(Debug)]
pub struct UpdatePackage {
    path: PathBuf,
    info: UpdateInfo,
    media_version: MediaVersion,
    hash_list: HashList,
    members: BTreeMap<String, Member>,
}

impl UpdatePackage {
    /// Metadata files are read into memory; anything larger is not metadata.
    const MAX_METADATA_LEN: u64 = 1 << 20;

    /// Opens a package, indexes its files and reads its metadata.
    ///
    /// Fails if `UpdateInfo.xml`, `MediaVersion.ini` or `HashList.ini` is missing or malformed,
    /// or if `HashList.ini` doesn't match its checksum in `MediaVersion.ini`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        let members = index(File::open(&path)?)?;
        let read = |name: &str| -> Result<Vec<u8>> {
            let member = members.get(name).ok_or_else(|| Error::MissingMember(name.to_owned()))?;
            if member.size > Self::MAX_METADATA_LEN {
                return Err(Error::malformed(
                    "package archive",
                    format!("{name} is {} bytes", member.size),
                ));
            }
            let mut data = Vec::new();
            open_member(&path, member)?.read_to_end(&mut data)?;
            Ok(data)
        };
        let text = |name: &'static str, data: Vec<u8>| {
            String::from_utf8(data).map_err(|_| Error::malformed(name, "not UTF-8"))
        };

        let info = UpdateInfo::parse(&text(UpdateInfo::FILE, read(UpdateInfo::FILE)?)?)?;
        let media_root = format!("SWL/{}", info.media_id);
        let media_version =
            MediaVersion::parse(&read(&format!("{media_root}/MediaHeader/MediaVersion.ini"))?)?;
        let hash_list = read(&format!("{media_root}/HashList.ini"))?;
        if Sha256Digest::of(&hash_list) != media_version.hash_list_checksum {
            return Err(Error::HashListChecksum);
        }
        let hash_list = HashList::parse(&text("HashList.ini", hash_list)?)?;
        Ok(UpdatePackage { path, info, media_version, hash_list, members })
    }

    /// The archive's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn info(&self) -> &UpdateInfo {
        &self.info
    }

    pub fn kind(&self) -> PackageKind {
        self.info.kind()
    }

    pub fn media_version(&self) -> &MediaVersion {
        &self.media_version
    }

    pub fn hash_list(&self) -> &HashList {
        &self.hash_list
    }

    /// All regular files, sorted by path.
    pub fn members(&self) -> impl Iterator<Item = &Member> {
        self.members.values()
    }

    pub fn member(&self, path: &str) -> Option<&Member> {
        self.members.get(path)
    }

    /// Whether the firmware update may replace a newer firmware: its install script
    /// (`Firmware/FirmwareList.ini`) allows downgrades (`ALLOW_DOWNGRADES`). The unit's
    /// `swl-manager` refuses an older firmware otherwise. False for packages without a script.
    pub fn allows_downgrades(&self) -> Result<bool> {
        let name = format!("SWL/{}/Firmware/FirmwareList.ini", self.info.media_id);
        let Some(member) = self.members.get(&name) else { return Ok(false) };
        if member.size > Self::MAX_METADATA_LEN {
            return Err(Error::malformed("FirmwareList.ini", format!("{} bytes", member.size)));
        }
        let mut script = Vec::new();
        self.read_member(member)?.read_to_end(&mut script)?;
        Ok(ordering_commands(&String::from_utf8_lossy(&script)).any(|c| c == "ALLOW_DOWNGRADES"))
    }

    /// The map databases of a map package (`*.ttpkg`), sorted by path.
    pub fn map_packages(&self) -> impl Iterator<Item = &Member> {
        self.members().filter(|member| member.path.ends_with(".ttpkg"))
    }

    /// A reader of the member's data, straight from the archive.
    pub fn read_member(&self, member: &Member) -> Result<io::Take<File>> {
        open_member(&self.path, member)
    }
}

/// The commands of an install script's `[OrderingScript]` section: its `Commands` value, a
/// list continued over lines with backslashes.
fn ordering_commands(script: &str) -> impl Iterator<Item = &str> {
    let section = script
        .split_once("[OrderingScript]")
        .map_or("", |(_, rest)| rest.split_once("\n[").map_or(rest, |(section, _)| section));
    let commands = section.split_once("Commands").map_or("", |(_, rest)| rest);
    commands
        .trim_start()
        .strip_prefix('=')
        .unwrap_or("")
        .split(|c: char| c.is_whitespace() || c == '\\')
        .filter(|command| !command.is_empty())
}

fn open_member(archive: &Path, member: &Member) -> Result<io::Take<File>> {
    let mut file = File::open(archive)?;
    file.seek(SeekFrom::Start(member.offset))?;
    Ok(file.take(member.size))
}

/// Indexes the regular files of a tar archive, seeking past their data.
fn index(archive: File) -> Result<BTreeMap<String, Member>> {
    let mut archive = tar::Archive::new(archive);
    let mut members = BTreeMap::new();
    for entry in archive.entries_with_seek()? {
        let entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = String::from_utf8(entry.path_bytes().into_owned())
            .map_err(|_| Error::malformed("package archive", "a file name is not UTF-8"))?;
        let member =
            Member { path: path.clone(), offset: entry.raw_file_position(), size: entry.size() };
        members.insert(path, member);
    }
    Ok(members)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{TempDir, TestPackage, write_tar};

    #[test]
    fn update_info() {
        let xml = "<?xml version=\"1.0\"?><UpdateInfo>\n  <UpdateType>map-eur</UpdateType>\n  \
                   <UpdateVersion>28.0.0-r0</UpdateVersion><UpdateProvider>TOMTOM</UpdateProvider>\n  \
                   <EcuCompatibilityList><EcuType>A</EcuType><EcuType> B </EcuType></EcuCompatibilityList>\n\
                   <UpdateID>0002</UpdateID></UpdateInfo>";
        let info = UpdateInfo::parse(xml).unwrap();
        assert_eq!(info.update_type, "map-eur");
        assert_eq!(info.version, "28.0.0-r0");
        assert_eq!(info.provider, "TOMTOM");
        assert_eq!(info.ecu_types, ["A", "B"]);
        assert_eq!(info.media_id, "0002");
        assert_eq!(info.kind(), PackageKind::Map);
    }

    #[test]
    fn ordering_script_commands() {
        let script = "[Common]\r\nFirmwareVersion = 1.2\r\n\r\n[OrderingScript]\r\nCommands =  \\\r\n\
                      ALLOW_SAMEGRADES \\\r\nSET_SESSION_STATE 2 \\\r\n1010107\r\n\r\n[1010107]\r\n\
                      Commands = ALLOW_DOWNGRADES\r\n";
        let commands: Vec<_> = ordering_commands(script).collect();
        assert_eq!(commands, ["ALLOW_SAMEGRADES", "SET_SESSION_STATE", "2", "1010107"]);
        assert_eq!(ordering_commands("no script").count(), 0);
    }

    #[test]
    fn update_info_needs_its_fields() {
        assert!(matches!(UpdateInfo::parse("<UpdateInfo/>"), Err(Error::Malformed { .. })));
        assert!(matches!(UpdateInfo::parse("<Other/>"), Err(Error::Malformed { .. })));
        assert!(matches!(UpdateInfo::parse("not xml"), Err(Error::Malformed { .. })));
    }

    #[test]
    fn opens_firmware_packages() {
        let dir = TempDir::new("package-firmware");
        let package =
            UpdatePackage::open(TestPackage::firmware(&[1; 100], 3).write(dir.path())).unwrap();
        assert_eq!(package.kind(), PackageKind::Firmware);
        assert_eq!(package.info().version, "1.2.3.4_NAC-r0");
        assert_eq!(package.media_version().media_version, "0001");
        assert_eq!(package.hash_list().iter().count(), 2);
        assert_eq!(package.members().count(), 7, "files only, no directories");
        assert_eq!(package.map_packages().count(), 0);

        let member = package.member(TestPackage::PLAIN_PAYLOAD).unwrap();
        let mut data = Vec::new();
        package.read_member(member).unwrap().read_to_end(&mut data).unwrap();
        assert_eq!(data, TestPackage::PLAIN_CONTENT);
    }

    #[test]
    fn lists_map_databases() {
        let dir = TempDir::new("package-map");
        let package = UpdatePackage::open(TestPackage::map().write(dir.path())).unwrap();
        assert_eq!(package.kind(), PackageKind::Map);
        assert!(!package.media_version().is_encrypted());
        let maps: Vec<_> = package
            .map_packages()
            .map(|m| (m.path().rsplit('/').next().unwrap(), m.size()))
            .collect();
        assert_eq!(maps, [("MAP_0.ttpkg", 11), ("MAP_1.ttpkg", 11)]);
    }

    #[test]
    fn rejects_tampered_hash_lists() {
        let dir = TempDir::new("package-tampered");
        let mut members = TestPackage::map().members();
        let (_, hash_list) =
            members.iter_mut().find(|(name, _)| name.ends_with("HashList.ini")).unwrap();
        hash_list.extend_from_slice(b"\n");
        let path = write_tar(&dir.path().join("tampered.tar"), &members);
        assert!(matches!(UpdatePackage::open(path), Err(Error::HashListChecksum)));
    }

    #[test]
    fn requires_metadata() {
        let dir = TempDir::new("package-incomplete");
        let mut members = TestPackage::map().members();
        members.retain(|(name, _)| !name.ends_with("MediaVersion.ini"));
        let path = write_tar(&dir.path().join("incomplete.tar"), &members);
        let err = UpdatePackage::open(path).unwrap_err();
        assert!(
            matches!(err, Error::MissingMember(name) if name == "SWL/0001/MediaHeader/MediaVersion.ini")
        );
    }
}
