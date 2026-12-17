//! The machine's initramfs: `nac-init` as `/init`, and the payload of guest files it installs
//! into the firmware's root filesystem at every boot.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use crate::cpio;

/// Where the payload lives in the initramfs (the contract with `nac-init`).
const PAYLOAD_DIR: &str = "payload";

/// A file for the guest's root filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFile {
    /// Absolute path in the guest, e.g. `/usr/lib/libwlxs-sw-output.so`.
    pub path: String,
    pub contents: Vec<u8>,
    /// Permission bits.
    pub mode: u32,
}

impl GuestFile {
    pub fn new(path: impl Into<String>, contents: impl Into<Vec<u8>>, mode: u32) -> Self {
        Self { path: path.into(), contents: contents.into(), mode }
    }

    /// A file read from the host.
    pub fn from_host(
        path: impl Into<String>,
        host: impl AsRef<Path>,
        mode: u32,
    ) -> io::Result<Self> {
        Ok(Self::new(path, std::fs::read(host)?, mode))
    }

    /// The path's components below `/`, if it is a plain absolute path.
    fn components(&self) -> io::Result<Vec<&str>> {
        let relative = self.path.strip_prefix('/').unwrap_or_default();
        let parts: Vec<&str> = relative.split('/').collect();
        if parts.iter().any(|p| matches!(*p, "" | "." | "..")) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{:?} is not a plain absolute guest path", self.path),
            ));
        }
        Ok(parts)
    }
}

/// Builds the initramfs image (an uncompressed newc cpio archive).
pub fn build(init: &[u8], payload: &[GuestFile]) -> io::Result<Vec<u8>> {
    let mut cpio = cpio::Writer::new();
    // The kernel opens /dev/console as init's stdin, stdout and stderr before running it.
    cpio.dir("dev", 0o755).char_device("dev/console", 0o600, 5, 1).file("init", 0o755, init);

    let mut dirs = BTreeSet::new();
    let mut files = Vec::new();
    for file in payload {
        let parts = file.components()?;
        for depth in 0..parts.len() {
            dirs.insert([PAYLOAD_DIR].iter().chain(&parts[..depth]).copied().collect::<Vec<_>>());
        }
        files.push((format!("{PAYLOAD_DIR}/{}", parts.join("/")), file));
    }
    // Vectors of components sort parents first.
    for dir in dirs {
        cpio.dir(&dir.join("/"), 0o755);
    }
    for (name, file) in files {
        cpio.file(&name, file.mode, &file.contents);
    }
    Ok(cpio.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names in archive order, from the raw bytes (the cpio tests check the format itself).
    fn names(archive: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(archive);
        text.split("070701")
            .skip(1)
            .map(|entry| entry[104..].split('\0').next().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn carries_init_console_and_payload_with_parents() {
        let payload = [
            GuestFile::new("/usr/lib/libplugin.so", b"so".to_vec(), 0o755),
            GuestFile::new("/usr/lib/other.so", b"so".to_vec(), 0o644),
            GuestFile::new("/etc/x.conf", b"x".to_vec(), 0o644),
        ];
        let names = names(&build(b"elf", &payload).unwrap());
        assert_eq!(
            names,
            [
                "dev",
                "dev/console",
                "init",
                "payload",
                "payload/etc",
                "payload/usr",
                "payload/usr/lib",
                "payload/usr/lib/libplugin.so",
                "payload/usr/lib/other.so",
                "payload/etc/x.conf",
                "TRAILER!!!",
            ]
        );
    }

    #[test]
    fn rejects_paths_that_are_not_plain_and_absolute() {
        for path in ["usr/lib/x", "/usr/../etc/x", "/usr//x", "/"] {
            let file = GuestFile::new(path, Vec::new(), 0o644);
            assert!(build(b"", &[file]).is_err(), "{path}");
        }
    }
}
