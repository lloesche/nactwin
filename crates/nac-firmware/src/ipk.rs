//! opkg packages (`.ipk`) as the updates carry them: an `ar` archive of `debian-binary`,
//! `control.tar.gz` (the package's metadata and scripts) and `data.tar.gz` (its files, by their
//! path below `/`).

use std::io::Read;

use flate2::read::GzDecoder;

use crate::error::{Error, Result};

const MAGIC: &[u8] = b"!<arch>\n";
const HEADER_LEN: usize = 60;
const WHAT: &str = "opkg package";

/// What a package's control file says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control {
    pub package: String,
    pub version: String,
}

/// The control file of the package `ipk` (`control` in `control.tar.gz`).
pub fn control(ipk: &[u8]) -> Result<Control> {
    let mut archive = tar::Archive::new(GzDecoder::new(member(ipk, "control.tar.gz")?));
    for entry in archive.entries()? {
        let entry = entry?;
        let path = entry.path_bytes();
        let path = path.strip_prefix(b"./").unwrap_or(&path);
        if path != b"control" {
            continue;
        }
        let mut text = String::new();
        entry.take(64 << 10).read_to_string(&mut text)?;
        let field = |name: &str| {
            text.lines().find_map(|line| {
                line.strip_prefix(name)?.strip_prefix(':').map(|value| value.trim().to_owned())
            })
        };
        return match (field("Package"), field("Version")) {
            (Some(package), Some(version)) if !package.is_empty() && !version.is_empty() => {
                Ok(Control { package, version })
            }
            _ => Err(Error::malformed(WHAT, "a control file without its package and version")),
        };
    }
    Err(Error::malformed(WHAT, "no control file"))
}

/// The package's files: the tar archive `data.tar.gz` of the package `ipk`.
pub fn data_archive(ipk: &[u8]) -> Result<tar::Archive<GzDecoder<&[u8]>>> {
    let member = member(ipk, "data.tar.gz")?;
    Ok(tar::Archive::new(GzDecoder::new(member)))
}

/// The data of the `ar` member `name`.
fn member<'a>(ipk: &'a [u8], name: &str) -> Result<&'a [u8]> {
    let malformed = |reason: String| Error::malformed(WHAT, reason);
    let mut rest = ipk.strip_prefix(MAGIC).ok_or_else(|| malformed("not an ar archive".into()))?;
    while !rest.is_empty() {
        let header =
            rest.get(..HEADER_LEN).ok_or_else(|| malformed("a header cut short".into()))?;
        if &header[58..60] != b"`\n" {
            return Err(malformed("a header without its end marker".into()));
        }
        let field = |range: std::ops::Range<usize>| String::from_utf8_lossy(&header[range]);
        // GNU ar ends names with `/`.
        let member_name = field(0..16).trim_end().trim_end_matches('/').to_owned();
        let size: usize = field(48..58)
            .trim()
            .parse()
            .map_err(|_| malformed(format!("{member_name}: no size")))?;
        let data = rest
            .get(HEADER_LEN..HEADER_LEN + size)
            .ok_or_else(|| malformed(format!("{member_name} is cut short")))?;
        if member_name == name {
            return Ok(data);
        }
        // Members start at even offsets.
        rest = rest.get(HEADER_LEN + size.next_multiple_of(2)..).unwrap_or_default();
    }
    Err(malformed(format!("no {name}")))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Read;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    /// An `ar` archive of `members`, as GNU ar writes them.
    fn ar(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = MAGIC.to_vec();
        for (name, data) in members {
            let header = format!(
                "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
                format!("{name}/"),
                0,
                0,
                0,
                100644,
                data.len()
            );
            archive.extend(header.as_bytes());
            archive.extend(*data);
            if data.len() % 2 == 1 {
                archive.push(b'\n');
            }
        }
        archive
    }

    /// A gzipped tar archive of `files` (path and content; a path ending in `/` is a folder).
    fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_mode(if path.ends_with('/') { 0o755 } else { 0o644 });
            header.set_entry_type(if path.ends_with('/') {
                tar::EntryType::Directory
            } else {
                tar::EntryType::Regular
            });
            header.set_size(content.len() as u64);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(1_700_000_000);
            data.append_data(&mut header, path, *content).unwrap();
        }
        data.into_inner().unwrap().finish().unwrap()
    }

    /// A package whose `data.tar.gz` holds `files` (see [`tar_gz`]), of no particular name.
    pub(crate) fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
        named_package("example", "1.0-r0", files)
    }

    /// A package `name` in `version` whose `data.tar.gz` holds `files`.
    pub(crate) fn named_package(name: &str, version: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let control = format!("Package: {name}\nVersion: {version}\nArchitecture: armv7a\n");
        let control = tar_gz(&[("./", b""), ("./control", control.as_bytes())]);
        let data = tar_gz(files);
        ar(&[("debian-binary", b"2.0\n"), ("control.tar.gz", &control), ("data.tar.gz", &data)])
    }

    #[test]
    fn reads_the_control_file() {
        let ipk = named_package("ovip-x", "21.08_NAC-r0", &[]);
        let control = control(&ipk).unwrap();
        assert_eq!(control, Control { package: "ovip-x".into(), version: "21.08_NAC-r0".into() });
        let no_control = ar(&[("control.tar.gz", &tar_gz(&[("./postinst", b"")]))]);
        assert!(matches!(super::control(&no_control), Err(Error::Malformed { .. })));
    }

    #[test]
    fn reads_the_packages_files() {
        let ipk = package(&[("./media/", b""), ("./media/marker", b"x")]);
        let mut archive = data_archive(&ipk).unwrap();
        let mut found = Vec::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let mut content = Vec::new();
            entry.read_to_end(&mut content).unwrap();
            found.push((entry.path().unwrap().display().to_string(), content));
        }
        assert_eq!(found, [("media/".into(), vec![]), ("media/marker".into(), b"x".to_vec())]);
    }

    #[test]
    fn rejects_other_archives() {
        let malformed = |bytes: &[u8]| matches!(data_archive(bytes), Err(Error::Malformed { .. }));
        assert!(malformed(b"PK\x03\x04"));
        assert!(malformed(&ar(&[("debian-binary", b"2.0\n")])));
        let mut cut = package(&[("./a", b"a")]);
        cut.truncate(cut.len() - 5);
        assert!(malformed(&cut));
    }
}
