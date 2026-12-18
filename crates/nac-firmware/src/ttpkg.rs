//! TomTom content packages (`.ttpkg`): the map databases of a map update.
//!
//! A package starts with `_unprot_` and a block of unprotected parameters (`version=CS-V1.0`)
//! and an 8-byte field. The rest is a sequence of frames, each a 32-byte digest followed by up
//! to 100 KiB of content (only the last frame is shorter). The content starts with the block of
//! protected parameters (`package=<id>_<version>_<arch>`); a parameter block is a count and a
//! length (32-bit little-endian) followed by that many NUL-terminated `key=value` strings. A
//! plain (GNU) tar archive follows, whose entries are below `<package>_data/` (the map's
//! databases, by region) plus the package's own files at its root: `package.id`, the list of the
//! files' SHA-256 (`files.sha256sum`) with its signature (`files.sha256sum.p7s`) and an `.ipk`
//! listing them.
//!
//! A large map comes in several packages of the same id, each a complete archive of a part of
//! the files; together they are installed into one folder.
//!
//! The frame digests are not checked here: the update's `HashList.ini` covers each package
//! whole, and the files' list each file (see [`crate::maps`]).

use std::io::{self, Read, Seek, SeekFrom};

use crate::error::{Error, Result};

const MAGIC: &[u8; 8] = b"_unprot_";
/// The only header version known.
const VERSION: &str = "version=CS-V1.0";
/// The field between the unprotected parameters and the first frame.
const FIELD: u64 = 8;
/// Content bytes per frame.
const FRAME: u64 = 100 << 10;
/// The digest that starts each frame.
const FRAME_DIGEST: usize = 32;
/// Parameter blocks are small; anything larger isn't a package.
const MAX_PARAMETERS_LEN: u32 = 64 << 10;

/// What a package's file is called in errors.
const WHAT: &str = "TomTom package";

/// An opened package: its name, and its archive to read.
pub struct TomTomPackage<R> {
    package: String,
    content: Content<R>,
}

impl<R: Read> TomTomPackage<R> {
    /// Reads the header of the package `reader` is at.
    pub fn open(mut reader: R) -> Result<Self> {
        let mut magic = [0; 8];
        reader.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(Error::malformed(WHAT, "no `_unprot_` header"));
        }
        let unprotected = read_parameters(&mut reader)?;
        if !unprotected.iter().any(|p| p == VERSION) {
            return Err(Error::malformed(WHAT, format!("not {VERSION}: {unprotected:?}")));
        }
        io::copy(&mut (&mut reader).take(FIELD), &mut io::sink())?;
        let mut content = Content { inner: reader, origin: 0, position: 0, left_in_frame: 0 };
        let protected = read_parameters(&mut content)?;
        content.origin = content.position;
        let package = protected
            .iter()
            .find_map(|p| p.strip_prefix("package="))
            .filter(|package| !package.is_empty())
            .ok_or_else(|| Error::malformed(WHAT, format!("no package id in {protected:?}")))?
            .to_owned();
        Ok(Self { package, content })
    }

    /// The package's name, `<id>_<version>_<arch>`; the archive's entries are below
    /// `<name>_data/`.
    pub fn name(&self) -> &str {
        &self.package
    }

    /// The package's id: its name up to the version.
    pub fn id(&self) -> &str {
        self.package.split('_').next().unwrap_or(&self.package)
    }

    /// The tar archive: read from where the header ended, seekable where `R` is.
    pub fn into_archive(self) -> Content<R> {
        self.content
    }
}

/// Reads a parameter block: a count, a length and the NUL-terminated strings.
fn read_parameters(reader: &mut impl Read) -> Result<Vec<String>> {
    let mut word = [0; 4];
    reader.read_exact(&mut word)?;
    let count = u32::from_le_bytes(word);
    reader.read_exact(&mut word)?;
    let len = u32::from_le_bytes(word);
    if len > MAX_PARAMETERS_LEN {
        return Err(Error::malformed(WHAT, format!("a parameter block of {len} bytes")));
    }
    let mut block = vec![0; len as usize];
    reader.read_exact(&mut block)?;
    let parameters: Vec<String> = block
        .split(|&byte| byte == 0)
        .filter(|parameter| !parameter.is_empty())
        .map(|parameter| String::from_utf8_lossy(parameter).into_owned())
        .collect();
    if parameters.len() != count as usize || block.last() != Some(&0) {
        return Err(Error::malformed(
            WHAT,
            format!("{count} parameters announced, {parameters:?} found"),
        ));
    }
    Ok(parameters)
}

/// The frames' content, without their digests, from the archive on: a package's archive.
///
/// Seeking maps offsets in the archive onto the package arithmetically, as every frame but the
/// last is full, so the archive's headers can be read without reading the data between.
pub struct Content<R> {
    inner: R,
    /// The offset in the content where the archive starts, past the protected parameters.
    origin: u64,
    /// The offset in the content, from the first frame's content on.
    position: u64,
    /// What is left of the current frame; 0 before its digest is read.
    left_in_frame: u64,
}

impl<R> Content<R> {
    /// Where content offset `position` is in the package, relative to the first frame: past
    /// the digest of its frame once that is read (always, but at the frame's start).
    fn raw_offset(position: u64, digest_read: bool) -> u64 {
        let (frame, within) = (position / FRAME, position % FRAME);
        let frame_start = frame * (FRAME_DIGEST as u64 + FRAME);
        if digest_read { frame_start + FRAME_DIGEST as u64 + within } else { frame_start }
    }
}

impl<R: Read + Seek> Seek for Content<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        // Where the first frame starts in the package.
        let base =
            self.inner.stream_position()? - Self::raw_offset(self.position, self.left_in_frame > 0);
        let target = match to {
            SeekFrom::Start(offset) => self.origin.checked_add(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => {
                // Every frame is full but the last.
                let frames = self.inner.seek(SeekFrom::End(0))? - base;
                let frame = FRAME_DIGEST as u64 + FRAME;
                let last = (frames % frame).saturating_sub(FRAME_DIGEST as u64);
                (frames / frame * FRAME + last).checked_add_signed(delta)
            }
        }
        .filter(|&target| target >= self.origin)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a seek before the start"))?;
        let within = target % FRAME;
        self.inner.seek(SeekFrom::Start(base + Self::raw_offset(target, within != 0)))?;
        self.position = target;
        self.left_in_frame = if within == 0 { 0 } else { FRAME - within };
        Ok(target - self.origin)
    }
}

impl<R: Read> Read for Content<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left_in_frame == 0 {
            // The next frame's digest, unless the package ends here.
            let mut digest = [0; FRAME_DIGEST];
            let mut got = 0;
            while got < FRAME_DIGEST {
                match self.inner.read(&mut digest[got..])? {
                    0 if got == 0 => return Ok(0),
                    0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                    n => got += n,
                }
            }
            self.left_in_frame = FRAME;
        }
        let len = buf.len().min(self.left_in_frame as usize);
        let read = self.inner.read(&mut buf[..len])?;
        self.left_in_frame -= read as u64;
        self.position += read as u64;
        Ok(read)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A package named `name` around `archive`, in frames as the real ones are.
    pub(crate) fn package(name: &str, archive: &[u8]) -> Vec<u8> {
        let block = |parameters: &[&str]| {
            let strings: Vec<u8> = parameters.iter().flat_map(|p| p.bytes().chain([0])).collect();
            let mut block = (parameters.len() as u32).to_le_bytes().to_vec();
            block.extend((strings.len() as u32).to_le_bytes());
            block.extend(strings);
            block
        };
        let mut package = MAGIC.to_vec();
        package.extend(block(&[VERSION]));
        package.extend([0xAB; FIELD as usize]);
        let mut content = block(&[&format!("package={name}")]);
        content.extend(archive);
        for (i, frame) in content.chunks(FRAME as usize).enumerate() {
            package.extend([i as u8; FRAME_DIGEST]);
            package.extend(frame);
        }
        package
    }

    fn unchunk(package: &[u8]) -> (String, Vec<u8>) {
        let package = TomTomPackage::open(package).unwrap();
        let name = package.name().to_owned();
        let mut archive = Vec::new();
        package.into_archive().read_to_end(&mut archive).unwrap();
        (name, archive)
    }

    #[test]
    fn reads_the_archive_without_the_frame_digests() {
        for len in [0, 10, FRAME as usize, FRAME as usize + 1, 3 * FRAME as usize + 77] {
            let archive: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let (name, read) = unchunk(&package("0158-ab_1_arm", &archive));
            assert_eq!(name, "0158-ab_1_arm");
            assert_eq!(read, archive, "{len} bytes");
        }
    }

    #[test]
    fn seeks_in_the_archive_across_frames() {
        let len = 3 * FRAME as usize + 77;
        let archive: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let package = package("0158-ab_1_arm", &archive);
        let mut content = TomTomPackage::open(io::Cursor::new(package)).unwrap().into_archive();
        let frame = FRAME as usize;
        // The archive starts mid-frame, past the protected parameters: offsets are its own.
        for at in [0, 1, frame - 30, frame - 1, frame, frame + 1, 2 * frame, len - 1, len] {
            assert_eq!(content.seek(SeekFrom::Start(at as u64)).unwrap(), at as u64);
            let mut read = vec![0; 200.min(len - at)];
            content.read_exact(&mut read).unwrap();
            assert_eq!(read, archive[at..at + read.len()], "at {at}");
            assert_eq!(content.stream_position().unwrap(), (at + read.len()) as u64);
        }
        content.seek(SeekFrom::Start(10)).unwrap();
        assert_eq!(content.seek(SeekFrom::Current(frame as i64)).unwrap(), 10 + FRAME);
        assert_eq!(content.seek(SeekFrom::End(-5)).unwrap(), len as u64 - 5);
        let mut rest = Vec::new();
        content.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, archive[len - 5..]);
        assert!(content.seek(SeekFrom::Current(-(len as i64) - 1)).is_err());
    }

    #[test]
    fn the_id_is_the_name_up_to_the_version() {
        let package = package("01580a3f-0ba2_1_arm", b"");
        assert_eq!(TomTomPackage::open(package.as_slice()).unwrap().id(), "01580a3f-0ba2");
    }

    #[test]
    fn rejects_what_is_no_package() {
        let malformed =
            |bytes: &[u8]| matches!(TomTomPackage::open(bytes), Err(Error::Malformed { .. }));
        assert!(malformed(b"_protected_and_more"));
        let mut other_version = package("x_1_arm", b"");
        other_version[16..31].copy_from_slice(b"version=CS-V2.0");
        assert!(malformed(&other_version));
        let mut no_id = package("x_1_arm", b"");
        let at = no_id.windows(8).position(|w| w == b"package=").unwrap();
        no_id[at..at + 8].copy_from_slice(b"pickage=");
        assert!(malformed(&no_id));
        assert!(matches!(TomTomPackage::open(&b"_unprot_"[..]), Err(Error::Io(_))));
    }

    #[test]
    fn a_digest_cut_short_is_an_error() {
        let archive = vec![1; FRAME as usize + 10];
        let mut package = package("x_1_arm", &archive);
        // Into the second frame's digest.
        let second_frame =
            8 + 8 + VERSION.len() + 1 + FIELD as usize + FRAME_DIGEST + FRAME as usize;
        package.truncate(second_frame + 5);
        let mut read = Vec::new();
        let err = TomTomPackage::open(package.as_slice())
            .unwrap()
            .into_archive()
            .read_to_end(&mut read)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }
}
