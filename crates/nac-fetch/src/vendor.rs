//! The vendor folder: what is in it, and how an entry gets there.
//!
//! An entry is in the folder under its own name only once it is complete and its checksum is
//! right. Everything else has another name: `.part` (the download), `.new` (being unpacked),
//! `.old` (the folder it replaced). The next fetch clears them or, a complete download, uses it.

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
        match &entry.unpack {
            Some(how) => if_found(
                fs::read_to_string(path.join(STAMP)).map(|stamp| stamp == stamp_of(entry, how)),
            ),
            None => is_pinned(entry, &path),
        }
    }

    /// Fetches `entry`, checks it and puts it in place of what the folder had under its name.
    pub fn fetch(&self, entry: &Entry, open: Open) -> Result<(), Box<dyn Error>> {
        let part = self.beside(entry, "part");
        // A complete download is there if unpacking it failed.
        if !is_pinned(entry, &part)? {
            let digest = copy_hashed(&mut open(&entry.url)?, &mut File::create(&part)?)?;
            if digest != entry.sha256 {
                fs::remove_file(&part)?;
                return Err(format!(
                    "wrong checksum, not used: expected SHA-256 {}, got {digest}",
                    entry.sha256
                )
                .into());
            }
        }
        let Some(how) = &entry.unpack else {
            return Ok(fs::rename(part, self.dir.join(&entry.path))?);
        };
        let new = self.beside(entry, "new");
        remove_dir(&new)?;
        fs::create_dir(&new)?;
        unpack(how, &part, &new)?;
        fs::write(new.join(STAMP), stamp_of(entry, how))?;
        self.replace_folder(entry)?;
        Ok(fs::remove_file(part)?)
    }

    /// Puts the `.new` folder in place. The one it replaces is moved away whole or, if a program
    /// in it is running, stays as it is.
    fn replace_folder(&self, entry: &Entry) -> io::Result<()> {
        let path = self.dir.join(&entry.path);
        let old = self.beside(entry, "old");
        remove_dir(&old)?;
        if_found(fs::rename(&path, &old).map(|()| true)).map_err(|error| {
            let path = path.display();
            io::Error::new(error.kind(), format!("can't replace {path}, is it in use? {error}"))
        })?;
        fs::rename(self.beside(entry, "new"), &path)?;
        remove_dir(&old)
    }

    /// The path next to `entry`'s with this extension added.
    fn beside(&self, entry: &Entry, extension: &str) -> PathBuf {
        self.dir.join(format!("{}.{extension}", entry.path))
    }
}

/// Whether there is a file at `path` with the checksum `entry` pins.
fn is_pinned(entry: &Entry, path: &Path) -> io::Result<bool> {
    let digest = File::open(path).and_then(|mut file| copy_hashed(&mut file, &mut io::sink()));
    if_found(digest.map(|digest| digest == entry.sha256))
}

/// `result`, or false if it failed because there is no such file.
fn if_found(result: io::Result<bool>) -> io::Result<bool> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result,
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
    if_found(fs::remove_dir_all(path).map(|()| true)).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Format;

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

    /// An entry whose archive, "hello", is no installer: unpacking it fails.
    fn folder(only: &[&str]) -> Entry {
        let only = only.iter().map(ToString::to_string).collect();
        let unpack = Some(Unpack { format: Format::Nsis, only });
        Entry { path: "hello".into(), unpack, ..hello() }
    }

    impl Fixture {
        /// Puts a folder with one file in place, as if just unpacked.
        fn place(&self, entry: &Entry, file: &str) {
            let new = self.dir.join("hello.new");
            fs::create_dir(&new).unwrap();
            fs::write(new.join(file), "").unwrap();
            fs::write(new.join(STAMP), stamp_of(entry, entry.unpack.as_ref().unwrap())).unwrap();
            self.vendor.replace_folder(entry).unwrap();
        }
    }

    #[test]
    fn a_folder_counts_only_as_it_was_unpacked() {
        let fixture = Fixture::new("stamp");
        let entry = folder(&["a"]);
        assert!(!fixture.vendor.has(&entry).unwrap());
        fixture.place(&entry, "a");
        assert!(fixture.vendor.has(&entry).unwrap());
        assert!(!fixture.vendor.has(&folder(&["a", "b"])).unwrap());
        let other = Entry { sha256: "0".repeat(64), ..entry };
        assert!(!fixture.vendor.has(&other).unwrap());
    }

    #[test]
    fn a_folder_is_replaced_whole() {
        let fixture = Fixture::new("replace");
        fixture.place(&folder(&["a"]), "a");
        // What an interrupted replacement leaves behind.
        fs::create_dir(fixture.dir.join("hello.old")).unwrap();
        fs::write(fixture.dir.join("hello.old/z"), "").unwrap();
        fixture.place(&folder(&["b"]), "b");
        assert!(fixture.vendor.has(&folder(&["b"])).unwrap());
        assert!(fixture.dir.join("hello/b").exists());
        assert!(!fixture.dir.join("hello/a").exists());
        assert!(!fixture.dir.join("hello.old").exists());
        assert!(!fixture.dir.join("hello.new").exists());
    }

    #[test]
    fn a_download_that_failed_to_unpack_is_kept() {
        let fixture = Fixture::new("kept");
        let entry = folder(&["a"]);
        assert!(fixture.vendor.fetch(&entry, &|_| Ok(Box::new(&b"hello"[..]))).is_err());
        assert!(fixture.vendor.fetch(&entry, &|_| panic!("downloads it again")).is_err());
        assert!(!fixture.vendor.has(&entry).unwrap());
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
