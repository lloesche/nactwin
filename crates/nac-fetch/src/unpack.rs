//! Unpacking the archives of our prebuilt parts.

use std::{
    error::Error,
    fs::{self, File},
    io::{BufReader, Read},
    path::{Component, Path, PathBuf},
};

use lzma_rust2::XzReader;

/// Unpacks a tar archive compressed with xz, whose files are all in one folder, without that
/// folder.
pub fn tar_xz(archive: &Path, out: &Path) -> Result<(), Box<dyn Error>> {
    tar(XzReader::new(BufReader::new(File::open(archive)?), true), out)
}

/// There are only files and folders in the archives we make, so a link or a path that leads
/// elsewhere is refused.
fn tar(archive: impl Read, out: &Path) -> Result<(), Box<dyn Error>> {
    for entry in tar::Archive::new(archive).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let kind = entry.header().entry_type();
        let inside = path.components().all(|part| matches!(part, Component::Normal(_)));
        if !inside || !(kind.is_file() || kind.is_dir()) {
            return Err(format!("the archive has an unexpected entry: {}", path.display()).into());
        }
        let target = out.join(path.components().skip(1).collect::<PathBuf>());
        if kind.is_dir() {
            fs::create_dir_all(target)?;
        } else {
            fs::create_dir_all(target.parent().unwrap_or(out))?;
            entry.unpack(target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use std::io::Write;

    use lzma_rust2::{XzOptions, XzWriter};

    use super::*;

    /// An archive of files, given by path and contents, and of a link if `link` names one.
    fn archive(files: &[(&str, &str)], link: Option<&str>) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, contents) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            // Not `append_data`, which refuses the paths the test is about.
            header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
            header.set_cksum();
            builder.append(&header, contents.as_bytes()).unwrap();
        }
        if let Some(path) = link {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            builder.append_link(&mut header, path, "/etc/passwd").unwrap();
        }
        builder.into_inner().unwrap()
    }

    /// Writes such an archive of files, compressed.
    pub fn write_tar_xz(place: &Path, files: &[(&str, &str)]) {
        let mut writer = XzWriter::new(File::create(place).unwrap(), XzOptions::default()).unwrap();
        writer.write_all(&archive(files, None)).unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn an_archive_loses_its_top_folder() {
        let out = std::env::temp_dir().join(format!("nac-fetch-tar-{}", std::process::id()));
        fs::create_dir_all(&out).unwrap();
        write_tar_xz(&out.join("xz"), &[("part/kernel", "k"), ("part/modules/a.ko", "m")]);
        tar_xz(&out.join("xz"), &out).unwrap();
        assert_eq!(fs::read_to_string(out.join("kernel")).unwrap(), "k");
        assert_eq!(fs::read_to_string(out.join("modules/a.ko")).unwrap(), "m");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(out.join("kernel")).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        for bad in [archive(&[("part/../../x", "")], None), archive(&[], Some("part/link"))] {
            assert!(tar(&bad[..], &out).unwrap_err().to_string().contains("unexpected"));
        }
        fs::remove_dir_all(out).unwrap();
    }
}
