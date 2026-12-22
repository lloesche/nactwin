//! The vendor folder: what is in it, and how an entry gets there.
//!
//! An entry is in the folder under its own name only once it is complete and its checksum is
//! right. Until then the download has another name, with `.part` added. A prebuilt part is a
//! folder; `.new` (being unpacked) and `.old` (the one it replaced) are cleared by the next fetch.

use std::{
    error::Error,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::{manifest::Entry, unpack};

/// Opens a URL for reading.
pub type Open<'a> = &'a dyn Fn(&str) -> Result<Box<dyn Read>, Box<dyn Error>>;

pub struct Vendor {
    dir: PathBuf,
    /// Held while the folder is in use: parallel make targets fetch one after the other.
    _lock: File,
}

impl Vendor {
    pub fn open(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let lock = File::create(dir.join(".lock"))?;
        lock.lock()?;
        Ok(Self { dir: dir.to_owned(), _lock: lock })
    }

    /// Whether the folder has `entry` as the manifest pins it.
    pub fn has(&self, entry: &Entry) -> io::Result<bool> {
        is_pinned(entry, &self.dir.join(&entry.path))
    }

    /// Fetches `entry`, checks it and puts it in place of what the folder had under its name.
    /// Only an address that doesn't deliver is made up for by the next one. A file with the wrong
    /// checksum ends the fetch: that is no outage, and somebody should look at it.
    pub fn fetch(&self, entry: &Entry, open: Open) -> Result<(), Box<dyn Error>> {
        let part = self.dir.join(format!("{}.part", entry.path));
        let (url, digest) = download(entry, &part, open)?;
        if digest != entry.sha256 {
            fs::remove_file(&part)?;
            return Err(format!(
                "wrong checksum, not used: expected SHA-256 {}, got {digest} from {url}",
                entry.sha256
            )
            .into());
        }
        Ok(fs::rename(part, self.dir.join(&entry.path))?)
    }

    /// Unpacks an archive in the folder to `folder` beside it, replacing the one there, and
    /// deletes the archive. The old folder is moved away whole or, if a program in it is running,
    /// stays as it is.
    pub fn unpack(&self, archive: &str, folder: &str) -> Result<(), Box<dyn Error>> {
        let archive = self.dir.join(archive);
        let path = self.dir.join(folder);
        let new = self.dir.join(format!("{folder}.new"));
        let old = self.dir.join(format!("{folder}.old"));
        unless_missing(fs::remove_dir_all(&new))?;
        fs::create_dir(&new)?;
        unpack::tar_xz(&archive, &new)?;
        unless_missing(fs::remove_dir_all(&old))?;
        unless_missing(fs::rename(&path, &old))
            .map_err(|error| format!("can't replace {}, is it in use? {error}", path.display()))?;
        fs::rename(&new, &path)?;
        unless_missing(fs::remove_dir_all(&old))?;
        Ok(fs::remove_file(archive)?)
    }
}

/// Downloads `entry` to `part` from the first of its addresses that delivers a whole file. Returns
/// that address and the file's SHA-256; those that failed are reported.
fn download<'a>(
    entry: &'a Entry,
    part: &Path,
    open: Open,
) -> Result<(&'a str, String), Box<dyn Error>> {
    for url in entry.addresses() {
        let mut file = File::create(part)?;
        match open(url).and_then(|mut from| Ok(copy_hashed(&mut from, &mut file)?)) {
            Ok(digest) => return Ok((url, digest)),
            Err(error) => eprintln!("nac-fetch: {url}: {error}"),
        }
    }
    Err("no address delivered it".into())
}

/// `result`, but no error if it is that there is no such file.
fn unless_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Whether there is a file at `path` with the checksum `entry` pins.
fn is_pinned(entry: &Entry, path: &Path) -> io::Result<bool> {
    match File::open(path) {
        Ok(mut file) => Ok(copy_hashed(&mut file, &mut io::sink())? == entry.sha256),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Copies all of `from` and returns its SHA-256 in lower-case hex.
fn copy_hashed(from: &mut dyn Read, to: &mut dyn Write) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(format!("{:x}", hash.finalize())),
            Ok(count) => {
                hash.update(&buffer[..count]);
                to.write_all(&buffer[..count])?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unpack::tests::write_tar_xz;

    const HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    /// A vendor folder of the test's own, deleted when it ends.
    struct Fixture {
        dir: PathBuf,
        vendor: Vendor,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nac-fetch-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let vendor = Vendor::open(&dir).unwrap();
            Self { dir, vendor }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn hello() -> Entry {
        Entry {
            name: "hello".into(),
            version: "1".into(),
            licence: "MIT".into(),
            url: "https://example.com/hello".into(),
            mirrors: vec!["https://example.org/hello".into()],
            sha256: HELLO.into(),
            group: "test".into(),
            hosts: None,
            path: "hello.txt".into(),
        }
    }

    #[test]
    fn a_fetched_file_is_there_until_it_changes() {
        let fixture = Fixture::new("present");
        let (vendor, file) = (&fixture.vendor, fixture.dir.join("hello.txt"));
        assert!(!vendor.has(&hello()).unwrap());
        vendor.fetch(&hello(), &|_| Ok(Box::new(&b"hello"[..]))).unwrap();
        assert!(vendor.has(&hello()).unwrap());
        fs::write(&file, "hellO").unwrap();
        assert!(!vendor.has(&hello()).unwrap());
        vendor.fetch(&hello(), &|_| Ok(Box::new(&b"hello"[..]))).unwrap();
        assert_eq!(fs::read(file).unwrap(), b"hello");
    }

    #[test]
    fn an_unpacked_folder_replaces_the_old_one_whole() {
        let fixture = Fixture::new("folder");
        let (vendor, dir) = (&fixture.vendor, &fixture.dir);
        for file in ["old", "new"] {
            write_tar_xz(&dir.join("part.tar.xz"), &[(&format!("part/{file}"), file)]);
            vendor.unpack("part.tar.xz", "part").unwrap();
            assert_eq!(fs::read_to_string(dir.join("part").join(file)).unwrap(), file);
        }
        assert!(!dir.join("part/old").exists());
        // A broken archive leaves the folder alone.
        fs::write(dir.join("part.tar.xz"), "hello").unwrap();
        assert!(vendor.unpack("part.tar.xz", "part").is_err());
        assert!(dir.join("part/new").exists());
    }

    #[test]
    fn a_dead_address_is_survived() {
        let fixture = Fixture::new("mirror");
        let open = |url: &str| -> Result<Box<dyn Read>, Box<dyn Error>> {
            match url {
                "https://example.org/hello" => Ok(Box::new(&b"hello"[..])),
                _ => Err("timeout".into()),
            }
        };
        fixture.vendor.fetch(&hello(), &open).unwrap();
        assert!(fixture.vendor.has(&hello()).unwrap());
        assert!(fixture.vendor.fetch(&hello(), &|_| Err("timeout".into())).is_err());
    }

    #[test]
    fn a_wrong_download_is_refused_and_leaves_nothing() {
        let fixture = Fixture::new("wrong");
        // The mirror's right file doesn't make up for it.
        let result = fixture.vendor.fetch(&hello(), &|url| match url {
            "https://example.com/hello" => Ok(Box::new(&b"hell"[..])),
            _ => Ok(Box::new(&b"hello"[..])),
        });
        let error = result.unwrap_err().to_string();
        assert!(error.contains(HELLO) && error.contains("example.com"), "{error}");
        assert!(!fixture.dir.join("hello.txt").exists());
        assert!(!fixture.dir.join("hello.txt.part").exists());
    }

    #[test]
    fn an_interrupted_download_does_not_count() {
        struct Cut;
        impl Read for Cut {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::ConnectionReset.into())
            }
        }
        let fixture = Fixture::new("cut");
        let vendor = &fixture.vendor;
        assert!(vendor.fetch(&hello(), &|_| Ok(Box::new((&b"hello"[..]).chain(Cut)))).is_err());
        assert!(!vendor.has(&hello()).unwrap());
        vendor.fetch(&hello(), &|_| Ok(Box::new(&b"hello"[..]))).unwrap();
        assert!(vendor.has(&hello()).unwrap());
    }
}
