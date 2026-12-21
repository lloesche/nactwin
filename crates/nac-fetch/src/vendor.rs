//! The vendor folder: what is in it, and how an entry gets there.
//!
//! An entry is in the folder under its own name only once it is complete and its checksum is
//! right. Everything before that has another name (`.part`, `.new`), which the next run
//! overwrites.

use std::{
    error::Error,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::{
    manifest::{Entry, Unpack},
    unpack::unpack,
};

/// In an unpacked folder: what it was unpacked from, and how.
const STAMP: &str = ".fetched";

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

    /// Whether the folder has `entry` as the manifest pins it. A file is checked against its
    /// checksum; an unpacked folder only by its stamp, as it was checked before unpacking.
    pub fn has(&self, entry: &Entry) -> io::Result<bool> {
        let path = self.dir.join(&entry.path);
        let found = match &entry.unpack {
            Some(how) => {
                fs::read_to_string(path.join(STAMP)).map(|stamp| stamp == stamp_of(entry, how))
            }
            None => File::open(path)
                .and_then(|mut file| copy_hashed(&mut file, &mut io::sink()))
                .map(|digest| digest == entry.sha256),
        };
        match found {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            found => found,
        }
    }

    /// Fetches `entry`, checks it and puts it in place of what the folder had under its name.
    pub fn fetch(&self, entry: &Entry, open: Open) -> Result<(), Box<dyn Error>> {
        let path = self.dir.join(&entry.path);
        let part = self.dir.join(format!("{}.part", entry.path));
        let digest = copy_hashed(&mut open(&entry.url)?, &mut File::create(&part)?)?;
        if digest != entry.sha256 {
            fs::remove_file(&part)?;
            return Err(format!(
                "wrong checksum, not used: expected SHA-256 {}, got {digest}",
                entry.sha256
            )
            .into());
        }
        let Some(how) = &entry.unpack else {
            return Ok(fs::rename(part, path)?);
        };
        let new = self.dir.join(format!("{}.new", entry.path));
        remove_dir(&new)?;
        fs::create_dir(&new)?;
        unpack(how, &part, &new)?;
        fs::write(new.join(STAMP), stamp_of(entry, how))?;
        remove_dir(&path)?;
        fs::rename(new, path)?;
        Ok(fs::remove_file(part)?)
    }
}

fn stamp_of(entry: &Entry, how: &Unpack) -> String {
    format!("{}\n{}\n", entry.sha256, how.only.join("\n"))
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

fn remove_dir(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    /// A vendor folder of the test's own, deleted when it ends.
    struct Fixture {
        dir: PathBuf,
        vendor: Vendor,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nac-fetch-{name}-{}", std::process::id()));
            remove_dir(&dir).unwrap();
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
            sha256: HELLO.into(),
            group: "test".into(),
            hosts: None,
            path: "hello.txt".into(),
            unpack: None,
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
    fn a_wrong_download_is_refused_and_leaves_nothing() {
        let fixture = Fixture::new("wrong");
        let result = fixture.vendor.fetch(&hello(), &|_| Ok(Box::new(&b"hell"[..])));
        let error = result.unwrap_err().to_string();
        assert!(error.contains(HELLO), "{error}");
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
