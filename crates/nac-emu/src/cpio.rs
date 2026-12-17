//! A writer for "newc" cpio archives, the format of Linux initramfs images
//! (`Documentation/driver-api/early-userspace/buffer-format.rst`).

/// File type bits of `st_mode`.
const S_IFMT: u32 = 0o170_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;
const S_IFCHR: u32 = 0o020_000;

const MAGIC: &str = "070701";
const TRAILER: &str = "TRAILER!!!";

/// An archive being written in memory. Entries are owned by root; names are relative paths
/// (`dev/console`), and a directory must be added before its contents.
#[derive(Debug, Clone, Default)]
pub struct Writer {
    out: Vec<u8>,
    next_inode: u32,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn dir(&mut self, name: &str, mode: u32) -> &mut Self {
        self.entry(name, S_IFDIR | mode, 0, 0, &[])
    }

    pub fn file(&mut self, name: &str, mode: u32, data: &[u8]) -> &mut Self {
        self.entry(name, S_IFREG | mode, 0, 0, data)
    }

    pub fn symlink(&mut self, name: &str, target: &str) -> &mut Self {
        self.entry(name, S_IFLNK | 0o777, 0, 0, target.as_bytes())
    }

    pub fn char_device(&mut self, name: &str, mode: u32, major: u32, minor: u32) -> &mut Self {
        self.entry(name, S_IFCHR | mode, major, minor, &[])
    }

    /// Ends the archive and returns its bytes.
    pub fn finish(mut self) -> Vec<u8> {
        self.header(TRAILER, 0, 0, 1, (0, 0), 0);
        self.out
    }

    fn entry(&mut self, name: &str, mode: u32, major: u32, minor: u32, data: &[u8]) -> &mut Self {
        self.next_inode += 1;
        let nlink = if mode & S_IFMT == S_IFDIR { 2 } else { 1 };
        self.header(name, self.next_inode, mode, nlink, (major, minor), data.len());
        self.out.extend_from_slice(data);
        self.pad();
        self
    }

    /// The 110-byte ASCII header, the NUL-terminated name and padding to 4 bytes.
    fn header(
        &mut self,
        name: &str,
        inode: u32,
        mode: u32,
        nlink: u32,
        (rdev_major, rdev_minor): (u32, u32),
        size: usize,
    ) {
        let fields = [
            inode,
            mode,
            0, // uid
            0, // gid
            nlink,
            0, // mtime: reproducible archives
            u32::try_from(size).expect("initramfs entries are smaller than 4 GiB"),
            0, // device major
            0, // device minor
            rdev_major,
            rdev_minor,
            name.len() as u32 + 1,
            0, // checksum, unused by newc
        ];
        self.out.extend_from_slice(MAGIC.as_bytes());
        for field in fields {
            self.out.extend_from_slice(format!("{field:08x}").as_bytes());
        }
        self.out.extend_from_slice(name.as_bytes());
        self.out.push(0);
        self.pad();
    }

    fn pad(&mut self) {
        while !self.out.len().is_multiple_of(4) {
            self.out.push(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parsed entry: name, mode, rdev and data.
    type Parsed = (String, u32, (u32, u32), Vec<u8>);

    fn parse(mut bytes: &[u8]) -> Vec<Parsed> {
        let mut entries = Vec::new();
        let total = bytes.len();
        loop {
            assert_eq!(&bytes[..6], MAGIC.as_bytes());
            let field = |i: usize| {
                let text = std::str::from_utf8(&bytes[6 + 8 * i..14 + 8 * i]).unwrap();
                u32::from_str_radix(text, 16).unwrap()
            };
            let (mode, size, rdev, name_len) =
                (field(1), field(6) as usize, (field(9), field(10)), field(11) as usize);
            let name = std::str::from_utf8(&bytes[110..110 + name_len - 1]).unwrap().to_owned();
            assert_eq!(bytes[110 + name_len - 1], 0);
            let data_start = (110 + name_len).next_multiple_of(4);
            let data = bytes[data_start..data_start + size].to_vec();
            let next = (data_start + size).next_multiple_of(4);
            assert_eq!((total - bytes.len() + next) % 4, 0);
            if name == TRAILER {
                assert_eq!(next, bytes.len());
                return entries;
            }
            entries.push((name, mode, rdev, data));
            bytes = &bytes[next..];
        }
    }

    #[test]
    fn writes_aligned_newc_entries() {
        let mut cpio = Writer::new();
        cpio.dir("dev", 0o755)
            .char_device("dev/console", 0o600, 5, 1)
            .file("init", 0o755, b"\x7fELF...")
            .symlink("sbin", "bin");
        let entries = parse(&cpio.finish());

        let names: Vec<&str> = entries.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(names, ["dev", "dev/console", "init", "sbin"]);
        assert_eq!(entries[0].1, 0o040_755);
        assert_eq!((entries[1].1, entries[1].2), (0o020_600, (5, 1)));
        assert_eq!((entries[2].1, entries[2].3.as_slice()), (0o100_755, &b"\x7fELF..."[..]));
        assert_eq!((entries[3].1, entries[3].3.as_slice()), (0o120_777, &b"bin"[..]));
    }

    #[test]
    fn an_empty_archive_is_just_the_trailer() {
        let bytes = Writer::new().finish();
        assert!(parse(&bytes).is_empty());
        assert_eq!(bytes.len() % 4, 0);
    }
}
