//! Extracting payloads: decrypting, re-joining split parts and verifying against `HashList.ini`.
//!
//! A payload is an entry of `HashList.ini`. Large ones are stored in parts — `rootfs.fsn`,
//! `rootfs.fsn01`, … — each encrypted on its own; the listed SHA-256 is that of the joined
//! plaintext. Small text and package files are stored unencrypted.

use std::io::{self, BufReader, PipeReader, Read, Write};
use std::ops::ControlFlow;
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

    /// The payloads of all file entries of `HashList.ini`, sorted by path.
    ///
    /// Directory entries (paths ending in `/`, as the map media's list has one) are skipped. A
    /// file entry without its archive member is an incomplete package and yields
    /// [`Error::MissingMember`].
    pub fn payloads(&self) -> impl Iterator<Item = Result<Payload<'_>>> {
        self.hash_list()
            .iter()
            .filter(|(path, _)| !path.ends_with('/'))
            .map(|(path, _)| self.payload(path))
    }

    /// The payload whose path ends in the file name `name`, e.g. `rootfs.fsn`. Fails with
    /// [`Error::MissingMember`] if there is none, and with [`Error::Malformed`] if more than one
    /// has that name.
    pub fn payload_named(&self, name: &str) -> Result<Payload<'_>> {
        let mut paths =
            self.hash_list().iter().map(|(path, _)| path).filter(|path| file_name(path) == name);
        let path = paths.next().ok_or_else(|| Error::MissingMember(name.to_owned()))?;
        if paths.next().is_some() {
            return Err(Error::malformed("HashList.ini", format!("{name} is listed twice")));
        }
        self.payload(path)
    }

    /// The one payload whose path ends in `extension`, e.g. `.ipk`. Fails with
    /// [`Error::MissingMember`] if there is none, and with [`Error::Malformed`] if there are
    /// several.
    pub fn payload_with_extension(&self, extension: &str) -> Result<Payload<'_>> {
        let mut paths =
            self.hash_list().iter().map(|(path, _)| path).filter(|path| path.ends_with(extension));
        let path = paths.next().ok_or_else(|| Error::MissingMember(format!("*{extension}")))?;
        if paths.next().is_some() {
            let reason = format!("more than one {extension} is listed");
            return Err(Error::malformed("HashList.ini", reason));
        }
        self.payload(path)
    }

    /// The production system's root filesystem image, `rootfs.fsn` (a UBIFS image).
    pub fn rootfs(&self) -> Result<Payload<'_>> {
        self.payload_named("rootfs.fsn")
    }

    /// The test software's root filesystem image, `tsw.fsn` (a UBIFS image).
    pub fn test_software(&self) -> Result<Payload<'_>> {
        self.payload_named("tsw.fsn")
    }

    /// Whether `key` opens this package's encrypted payloads.
    ///
    /// Probes only the CMS envelope header of the first encrypted payload without decrypting the
    /// ciphertext. Returns `Ok(false)` if `key` is the wrong key or the package has no encrypted
    /// payloads.
    pub fn key_opens(&self, key: &DecryptionKey) -> Result<bool> {
        for payload in self.payloads() {
            let payload = payload?;
            let Some(first) = payload.parts().first() else { continue };
            let mut reader = BufReader::new(self.read_member(first)?);
            if !smime::is_mime_message(&mut reader)? {
                continue;
            }
            return match Envelope::open(reader, key) {
                Ok(_) => Ok(true),
                Err(Error::WrongKey) => Ok(false),
                Err(err) => Err(err),
            };
        }
        Ok(false)
    }
}

/// The last component of a payload's path.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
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

    /// Decrypts (if encrypted) and joins the parts into the file `out`, verifying the SHA-256;
    /// see [`decrypt_into`](Self::decrypt_into). `out` is written atomically: it is replaced
    /// only by a complete, verified payload, and left as it was on any error.
    pub fn extract_to(
        &self,
        key: Option<&DecryptionKey>,
        out: &Path,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<u64> {
        write_atomically(out, |file| self.decrypt_into(key, file, progress))
    }

    /// Decrypts (if encrypted) and joins the parts into memory, verifying the SHA-256: for the
    /// small payloads (scripts, package indexes, packages), see
    /// [`decrypt_into`](Self::decrypt_into).
    pub fn decrypt_to_vec(&self, key: Option<&DecryptionKey>) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.decrypt_into(key, &mut data, |_| ControlFlow::Continue(()))?;
        Ok(data)
    }

    /// Decrypts (if encrypted) and joins the parts into `out` as they are read, and verifies
    /// the SHA-256 at the end: on an error, what was written is not the payload. `key` is
    /// needed for encrypted payloads. Returns the payload's size.
    ///
    /// `progress` is called after every read from the package (at most 64 KiB). Returning
    /// [`ControlFlow::Break`] from it stops the extraction: the call then fails with
    /// [`Error::Cancelled`].
    pub fn decrypt_into(
        &self,
        key: Option<&DecryptionKey>,
        out: &mut impl Write,
        mut progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<u64> {
        let mut progress = ProgressTracker {
            done: 0,
            total: self.stored_size(),
            report: &mut progress,
            cancelled: false,
        };
        let mut out = HashingWriter { inner: out, hasher: Sha256::new(), len: 0 };
        let result = (|| -> Result<()> {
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
            out.flush()?;
            Ok(())
        })();
        // The reader fails once cancelled; whatever error that became on its way up, the
        // extraction was cancelled.
        if progress.cancelled {
            return Err(Error::Cancelled);
        }
        result?;
        let actual = Sha256Digest::from(out.hasher);
        if actual != self.digest {
            return Err(Error::HashMismatch {
                path: self.path.to_owned(),
                expected: self.digest,
                actual,
            });
        }
        Ok(out.len)
    }

    /// Streams the payload, decrypted on this thread as in [`decrypt_into`](Self::decrypt_into),
    /// through `consume` on another, which reads it from a pipe and must read it to its end.
    /// The payload's SHA-256 is verified only once `consume` has seen all of it: on a mismatch
    /// the call fails, and whatever `consume` made of the payload is to be discarded.
    pub(crate) fn stream_into<T: Send>(
        &self,
        key: Option<&DecryptionKey>,
        consume: impl FnOnce(BufReader<PipeReader>) -> Result<T> + Send,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<T> {
        let (reader, mut writer) = io::pipe()?;
        std::thread::scope(|scope| {
            let consuming = scope.spawn(move || consume(BufReader::with_capacity(1 << 16, reader)));
            let decrypted = self.decrypt_into(key, &mut writer, progress);
            drop(writer);
            let consumed =
                consuming.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            match (decrypted, consumed) {
                // The consumer stopped reading: its error is the cause.
                (Err(Error::Io(err)), Err(consumer)) if err.kind() == io::ErrorKind::BrokenPipe => {
                    Err(consumer)
                }
                (Err(err), _) => Err(err),
                (Ok(_), consumed) => consumed,
            }
        })
    }
}

/// Extracts the root filesystem image of a firmware package to `out`; see
/// [`Payload::extract_to`].
pub fn extract_rootfs(
    package: &UpdatePackage,
    key: &DecryptionKey,
    out: &Path,
    progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<u64> {
    package.rootfs()?.extract_to(Some(key), out, progress)
}

/// Extracts the test software's root filesystem image of a firmware package to `out`; see
/// [`Payload::extract_to`].
pub fn extract_test_software(
    package: &UpdatePackage,
    key: &DecryptionKey,
    out: &Path,
    progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<u64> {
    package.test_software()?.extract_to(Some(key), out, progress)
}

struct ProgressTracker<'a> {
    done: u64,
    total: u64,
    report: &'a mut dyn FnMut(Progress) -> ControlFlow<()>,
    /// The callback asked to stop.
    cancelled: bool,
}

/// Reports the bytes read from the package, and fails every read once the callback asked to
/// stop.
struct ProgressReader<'a, 'b, R> {
    inner: R,
    tracker: &'a mut ProgressTracker<'b>,
}

impl<R: Read> Read for ProgressReader<'_, '_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let tracker = &mut *self.tracker;
        if tracker.cancelled {
            return Err(io::Error::other("extraction cancelled"));
        }
        let len = self.inner.read(buf)?;
        tracker.done += len as u64;
        let progress = Progress { done: tracker.done, total: tracker.total };
        if (tracker.report)(progress).is_break() {
            tracker.cancelled = true;
            return Err(io::Error::other("extraction cancelled"));
        }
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
        let len = extract_rootfs(&package, testutil::key(), &out, |p| {
            last = Some(p);
            ControlFlow::Continue(())
        })
        .unwrap();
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
            .extract_to(None, &out, |_| ControlFlow::Continue(()))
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
        assert!(matches!(
            rootfs.extract_to(None, &out, |_| ControlFlow::Continue(())),
            Err(Error::KeyRequired(_))
        ));
        assert!(matches!(
            rootfs.extract_to(Some(testutil::other_key()), &out, |_| ControlFlow::Continue(())),
            Err(Error::WrongKey)
        ));
        assert!(!out.exists());
    }

    #[test]
    fn cancelling_leaves_no_output() {
        let dir = TempDir::new("extract-cancel");
        let rootfs: Vec<u8> = (0..250_000u32).map(|i| (i * 13 % 256) as u8).collect();
        let package = TestPackage::firmware(&rootfs, 3).write(dir.path());
        let package = UpdatePackage::open(package).unwrap();
        let out = dir.path().join("rootfs.ubifs");
        let total = package.rootfs().unwrap().stored_size();
        let mut calls = 0;
        let err = extract_rootfs(&package, testutil::key(), &out, |p| {
            calls += 1;
            if p.done > total / 2 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        })
        .unwrap_err();
        assert!(matches!(err, Error::Cancelled), "{err:?}");
        assert!(calls > 1, "cancelled mid-way, not at the start");
        // Only the package itself: no output, no partial file.
        let files: Vec<_> =
            std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files, [package.path()]);
    }

    #[test]
    fn hash_mismatch_leaves_no_output() {
        let dir = TempDir::new("extract-mismatch");
        let mut test_package = TestPackage::firmware(b"real content", 2);
        test_package.hashes[0].1 = Sha256Digest::of(b"other content");
        let package = UpdatePackage::open(test_package.write(dir.path())).unwrap();
        let out = dir.path().join("rootfs.ubifs");
        let err = extract_rootfs(&package, testutil::key(), &out, |_| ControlFlow::Continue(()))
            .unwrap_err();
        assert!(matches!(err, Error::HashMismatch { .. }));
        assert!(!out.exists());
    }

    #[test]
    fn unknown_payloads() {
        let dir = TempDir::new("extract-unknown");
        let package =
            UpdatePackage::open(TestPackage::firmware(b"fs", 1).write(dir.path())).unwrap();
        assert!(matches!(package.payload("SWL/none"), Err(Error::NoHash(_))));
        let paths: Vec<_> = package.payloads().map(|p| p.unwrap().path().to_owned()).collect();
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn payloads_by_file_name() {
        let dir = TempDir::new("extract-named");
        let mut test_package = TestPackage::firmware(b"fs", 1);
        let named = named_payload_path(&test_package, dir.path(), "installList.inst").unwrap();
        assert_eq!(named, TestPackage::PLAIN_PAYLOAD);
        let missing = named_payload_path(&test_package, dir.path(), "List.inst");
        assert!(matches!(missing, Err(Error::MissingMember(name)) if name == "List.inst"));

        let twin = format!("{}/Firmware/AUTO/backup/installList.inst", TestPackage::MEDIA_ROOT);
        test_package.files.push((twin.clone(), TestPackage::PLAIN_CONTENT.to_vec()));
        test_package.hashes.push((twin, Sha256Digest::of(TestPackage::PLAIN_CONTENT)));
        let twice = named_payload_path(&test_package, dir.path(), "installList.inst");
        assert!(matches!(twice, Err(Error::Malformed { .. })), "{twice:?}");
    }

    /// The path of the payload named `name` in `package`, written to `dir`.
    fn named_payload_path(package: &TestPackage, dir: &Path, name: &str) -> Result<String> {
        let package = UpdatePackage::open(package.write(dir)).unwrap();
        package.payload_named(name).map(|payload| payload.path().to_owned())
    }

    #[test]
    fn payloads_skip_directories_and_report_missing_files() {
        let dir = TempDir::new("extract-listed");
        let mut test_package = TestPackage::map();
        let listed =
            |name: &str| (format!("{}/{name}", TestPackage::MEDIA_ROOT), Sha256Digest::of(b""));
        test_package.hashes.push(listed("Data/data-pkg/NAV/MAP/"));
        test_package.hashes.push(listed("Data/absent.ttpkg"));
        let package = UpdatePackage::open(test_package.write(dir.path())).unwrap();
        let payloads: Vec<_> = package.payloads().collect();
        assert_eq!(payloads.len(), 3);
        let missing: Vec<_> = payloads.iter().filter_map(|p| p.as_ref().err()).collect();
        assert!(
            matches!(missing[..], [Error::MissingMember(path)] if path.ends_with("absent.ttpkg"))
        );
    }

    #[test]
    fn key_opens_checks_encrypted_payloads() {
        let dir = TempDir::new("key-opens");
        let firmware =
            UpdatePackage::open(TestPackage::firmware(b"rootfs bytes", 2).write(dir.path()))
                .unwrap();
        assert!(firmware.key_opens(testutil::key()).unwrap());
        assert!(!firmware.key_opens(testutil::other_key()).unwrap());
        assert!(!firmware.key_opens(testutil::device_key()).unwrap());

        let map = UpdatePackage::open(TestPackage::map().write(dir.path())).unwrap();
        assert!(!map.key_opens(testutil::key()).unwrap());
    }
}
