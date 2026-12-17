//! Extracting payloads: decrypting, re-joining split parts and verifying against `HashList.ini`.
//!
//! A payload is an entry of `HashList.ini`. Large ones are stored in parts — `rootfs.fsn`,
//! `rootfs.fsn01`, … — each encrypted on its own; the listed SHA-256 is that of the joined
//! plaintext. Small text and package files are stored unencrypted.

use std::io::{self, BufReader, Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::atomic::write_atomically;
use crate::error::{Error, Result};
use crate::key::DecryptionKey;
use crate::media::Sha256Digest;
use crate::package::{Member, UpdatePackage};
use crate::smime::{self, Envelope};

/// How far an extraction is, in bytes of the package read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// A payload of a package, ready to extract.
#[derive(Debug, Clone)]
pub struct Payload<'a> {
    package: &'a UpdatePackage,
    path: &'a str,
    parts: Vec<&'a Member>,
    digest: Sha256Digest,
}

impl UpdatePackage {
    /// The payload listed in `HashList.ini` under `path`, with all its parts.
    pub fn payload(&self, path: &str) -> Result<Payload<'_>> {
        let digest = self.hash_list().get(path).ok_or_else(|| Error::NoHash(path.to_owned()))?;
        let first = self.member(path).ok_or_else(|| Error::MissingMember(path.to_owned()))?;
        let mut parts: Vec<(u32, &Member)> = self
            .members()
            .filter_map(|member| Some((part_number(member.path().strip_prefix(path)?)?, member)))
            .collect();
        parts.sort_by_key(|&(number, _)| number);
        let parts =
            std::iter::once(first).chain(parts.into_iter().map(|(_, member)| member)).collect();
        Ok(Payload { package: self, path: first.path(), parts, digest })
    }

    /// The payloads of all `HashList.ini` entries that are files of the package, sorted by path.
    pub fn payloads(&self) -> impl Iterator<Item = Payload<'_>> {
        self.hash_list().iter().filter_map(|(path, _)| self.payload(path).ok())
    }

    /// The main root filesystem image, `rootfs.fsn` (a UBIFS image).
    pub fn rootfs(&self) -> Result<Payload<'_>> {
        let path = self
            .hash_list()
            .iter()
            .map(|(path, _)| path)
            .find(|path| path.ends_with("/rootfs.fsn"));
        self.payload(path.ok_or_else(|| Error::MissingMember("rootfs.fsn".into()))?)
    }
}

/// The number of a split part from the suffix after the first part's name (`01`, `02`, …).
fn part_number(suffix: &str) -> Option<u32> {
    if suffix.len() < 2 || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse().ok()
}

impl Payload<'_> {
    /// The path in `HashList.ini` and of the first part.
    pub fn path(&self) -> &str {
        self.path
    }

    /// The archive members holding the payload, in order.
    pub fn parts(&self) -> &[&Member] {
        &self.parts
    }

    /// The SHA-256 of the plaintext, from `HashList.ini`.
    pub fn digest(&self) -> Sha256Digest {
        self.digest
    }

    /// The stored size of all parts (encrypted parts are larger than their plaintext).
    pub fn stored_size(&self) -> u64 {
        self.parts.iter().map(|part| part.size()).sum()
    }

    /// Decrypts (if encrypted) and joins the parts into `out`, verifying the SHA-256.
    ///
    /// `out` is written atomically: it is replaced only by a complete, verified payload.
    /// `key` is needed for encrypted payloads. `progress` is called as the parts are read.
    /// Returns the payload's size.
    pub fn extract_to(
        &self,
        key: Option<&DecryptionKey>,
        out: &Path,
        mut progress: impl FnMut(Progress),
    ) -> Result<u64> {
        let mut progress =
            ProgressTracker { done: 0, total: self.stored_size(), report: &mut progress };
        write_atomically(out, |file| {
            let mut out = HashingWriter { inner: file, hasher: Sha256::new(), len: 0 };
            for part in &self.parts {
                let reader = ProgressReader {
                    inner: self.package.read_member(part)?,
                    tracker: &mut progress,
                };
                let mut input = BufReader::with_capacity(1 << 16, reader);
                if smime::is_mime_message(&mut input)? {
                    let key = key.ok_or_else(|| Error::KeyRequired(self.path.to_owned()))?;
                    Envelope::open(input, key)?.decrypt_to(&mut out)?;
                } else {
                    io::copy(&mut input, &mut out)?;
                }
            }
            let actual = Sha256Digest::from(out.hasher);
            if actual != self.digest {
                return Err(Error::HashMismatch {
                    path: self.path.to_owned(),
                    expected: self.digest,
                    actual,
                });
            }
            Ok(out.len)
        })
    }
}

/// Extracts the root filesystem image of a firmware package to `out`; see
/// [`Payload::extract_to`].
pub fn extract_rootfs(
    package: &UpdatePackage,
    key: &DecryptionKey,
    out: &Path,
    progress: impl FnMut(Progress),
) -> Result<u64> {
    package.rootfs()?.extract_to(Some(key), out, progress)
}

struct ProgressTracker<'a> {
    done: u64,
    total: u64,
    report: &'a mut dyn FnMut(Progress),
}

/// Reports the bytes read from the package.
struct ProgressReader<'a, 'b, R> {
    inner: R,
    tracker: &'a mut ProgressTracker<'b>,
}

impl<R: Read> Read for ProgressReader<'_, '_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.inner.read(buf)?;
        let tracker = &mut *self.tracker;
        tracker.done += len as u64;
        (tracker.report)(Progress { done: tracker.done, total: tracker.total });
        Ok(len)
    }
}

/// Hashes and counts what is written through it.
struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
    len: u64,
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = self.inner.write(buf)?;
        self.hasher.update(&buf[..len]);
        self.len += len as u64;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{self, TempDir, TestPackage};

    #[test]
    fn part_numbers() {
        assert_eq!(part_number("01"), Some(1));
        assert_eq!(part_number("12"), Some(12));
        assert_eq!(part_number(""), None);
        assert_eq!(part_number("1"), None);
        assert_eq!(part_number(".sig"), None);
    }

    #[test]
    fn extracts_split_encrypted_rootfs() {
        let dir = TempDir::new("extract-rootfs");
        let rootfs: Vec<u8> = (0..250_000u32).map(|i| (i * 7 % 256) as u8).collect();
        let package = TestPackage::firmware(&rootfs, 4).write(dir.path());
        let package = UpdatePackage::open(package).unwrap();

        let payload = package.rootfs().unwrap();
        let names: Vec<_> =
            payload.parts().iter().map(|p| p.path().rsplit('/').next().unwrap()).collect();
        assert_eq!(names, ["rootfs.fsn", "rootfs.fsn01", "rootfs.fsn02", "rootfs.fsn03"]);

        let out = dir.path().join("rootfs.ubifs");
        let mut last = None;
        let len = extract_rootfs(&package, testutil::key(), &out, |p| last = Some(p)).unwrap();
        assert_eq!(len, rootfs.len() as u64);
        assert_eq!(std::fs::read(&out).unwrap(), rootfs);
        let total = payload.stored_size();
        assert_eq!(last, Some(Progress { done: total, total }));
    }

    #[test]
    fn extracts_plaintext_payloads_without_a_key() {
        let dir = TempDir::new("extract-plain");
        let package =
            UpdatePackage::open(TestPackage::firmware(b"fs", 1).write(dir.path())).unwrap();
        let out = dir.path().join("list.inst");
        let len = package
            .payload(TestPackage::PLAIN_PAYLOAD)
            .unwrap()
            .extract_to(None, &out, |_| ())
            .unwrap();
        assert_eq!(len, TestPackage::PLAIN_CONTENT.len() as u64);
        assert_eq!(std::fs::read(&out).unwrap(), TestPackage::PLAIN_CONTENT);
    }

    #[test]
    fn encrypted_payloads_need_the_right_key() {
        let dir = TempDir::new("extract-keys");
        let package =
            UpdatePackage::open(TestPackage::firmware(b"fs", 1).write(dir.path())).unwrap();
        let out = dir.path().join("rootfs.ubifs");
        let rootfs = package.rootfs().unwrap();
        assert!(matches!(rootfs.extract_to(None, &out, |_| ()), Err(Error::KeyRequired(_))));
        assert!(matches!(
            rootfs.extract_to(Some(testutil::other_key()), &out, |_| ()),
            Err(Error::WrongKey)
        ));
        assert!(!out.exists());
    }

    #[test]
    fn hash_mismatch_leaves_no_output() {
        let dir = TempDir::new("extract-mismatch");
        let mut test_package = TestPackage::firmware(b"real content", 2);
        test_package.hashes[0].1 = Sha256Digest::of(b"other content");
        let package = UpdatePackage::open(test_package.write(dir.path())).unwrap();
        let out = dir.path().join("rootfs.ubifs");
        let err = extract_rootfs(&package, testutil::key(), &out, |_| ()).unwrap_err();
        assert!(matches!(err, Error::HashMismatch { .. }));
        assert!(!out.exists());
    }

    #[test]
    fn unknown_payloads() {
        let dir = TempDir::new("extract-unknown");
        let package =
            UpdatePackage::open(TestPackage::firmware(b"fs", 1).write(dir.path())).unwrap();
        assert!(matches!(package.payload("SWL/none"), Err(Error::NoHash(_))));
        let paths: Vec<_> = package.payloads().map(|p| p.path().to_owned()).collect();
        assert_eq!(paths.len(), 2);
    }
}
