//! Identities of the files the host makes for the emulator: a cheap one of a disk image the
//! guest copies from ([`Stamp`]), recorded next to the copy so the copy is redone only when the
//! image changes, and the names of the files the host derives from the firmware
//! ([`versioned_file_name`]), which change with how the files are made.

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

/// An image's size and a hash of its first and last MiB.
///
/// For the root filesystem image the head holds the UBIFS superblock (with the filesystem's UUID)
/// and master nodes, which differ between any two images. Hashing all of an image would cost
/// seconds of emulated CPU at every boot. Displayed as the line that is recorded, e.g. `size=…
/// fnv1a64=…`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub hash: u64,
}

impl Stamp {
    /// Bytes hashed at either end of the image.
    const SPAN: u64 = 1 << 20;

    /// The stamp of `image` (read from its start to its end).
    pub fn of(image: &mut (impl Read + Seek)) -> io::Result<Self> {
        let size = image.seek(SeekFrom::End(0))?;
        let mut hash = Fnv1a::default();
        let mut buffer = vec![0; Self::SPAN.min(size) as usize];
        for start in [0, size.saturating_sub(Self::SPAN)] {
            image.seek(SeekFrom::Start(start))?;
            image.read_exact(&mut buffer)?;
            hash.update(&buffer);
        }
        Ok(Self { size, hash: hash.0 })
    }

    /// Reads the size and hash written by the display implementation.
    pub fn parse(line: &str) -> Option<Self> {
        let (size, hash) = line.strip_prefix("size=")?.split_once(" fnv1a64=")?;
        let stamp = Self { size: size.parse().ok()?, hash: u64::from_str_radix(hash, 16).ok()? };
        (stamp.to_string() == line).then_some(stamp)
    }

    /// Whether `recorded` (as written by [`Display`](fmt::Display), surrounding whitespace
    /// ignored) is this stamp.
    pub fn matches(&self, recorded: &str) -> bool {
        recorded.trim() == self.to_string()
    }
}

impl fmt::Display for Stamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "size={} fnv1a64={:016x}", self.size, self.hash)
    }
}

/// The name `<stem>-<hash>.<extension>` of a file the host derives from the firmware (an image,
/// an archive), the hash covering `definition`: what decides the file's content besides its
/// source, such as the version of how it is made. A file of another definition has another
/// name, so it is never taken for this one.
pub fn versioned_file_name(stem: &str, definition: &[&[u8]], extension: &str) -> String {
    let mut hash = Fnv1a::default();
    for part in definition {
        hash.update(part);
    }
    format!("{stem}-{:08x}.{extension}", hash.0 as u32)
}

/// 64-bit FNV-1a: an identity check, not a security measure.
pub(crate) struct Fnv1a(pub(crate) u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv1a {
    pub(crate) fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn fnv1a(bytes: &[u8]) -> u64 {
        let mut hash = Fnv1a::default();
        hash.update(bytes);
        hash.0
    }

    #[test]
    fn fnv1a_matches_the_reference_values() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn a_small_image_is_hashed_twice_whole() {
        let stamp = Stamp::of(&mut Cursor::new(b"ab")).unwrap();
        assert_eq!(stamp, Stamp { size: 2, hash: fnv1a(b"abab") });
        assert_eq!(stamp.to_string(), format!("size=2 fnv1a64={:016x}", fnv1a(b"abab")));
    }

    #[test]
    fn covers_head_and_tail_but_not_the_middle() {
        let size = 3 << 20;
        let image = |at: usize| {
            let mut bytes = vec![0u8; size];
            bytes[at] = 1;
            Stamp::of(&mut Cursor::new(bytes)).unwrap()
        };
        let plain = Stamp::of(&mut Cursor::new(vec![0u8; size])).unwrap();
        assert_ne!(image(10), plain, "a change in the first MiB");
        assert_ne!(image(size - 10), plain, "a change in the last MiB");
        assert_eq!(image(size / 2), plain, "the middle isn't read");
        assert_ne!(Stamp::of(&mut Cursor::new(vec![0u8; size + 1])).unwrap(), plain, "the size");
    }

    #[test]
    fn versioned_names_follow_their_definition() {
        let name = versioned_file_name("medium", &[b"a", b"bc"], "img");
        assert_eq!(name, format!("medium-{:08x}.img", fnv1a(b"abc") as u32));
        assert_ne!(name, versioned_file_name("medium", &[b"a", b"bd"], "img"));
    }

    #[test]
    fn matches_its_recorded_line() {
        let stamp = Stamp { size: 7, hash: 0xabc };
        assert!(stamp.matches("size=7 fnv1a64=0000000000000abc\n"));
        assert!(!stamp.matches("size=8 fnv1a64=0000000000000abc"));
        assert!(!stamp.matches(""));
    }
}
