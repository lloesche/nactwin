//! Reading an image back ([`Ext2Reader`]).

use std::io::{self, Read, Seek, SeekFrom, Write};

use super::{
    BLOCK_SIZE, DIRECT, Ext2Error, FileType, INODE_SIZE, MAGIC, Metadata, ROOT_INODE, get16, get32,
    record_len,
};

/// An entry of an image, as [`Ext2Reader`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub inode: u32,
    pub kind: FileType,
    pub meta: Metadata,
    pub size: u64,
    pub links: u16,
    /// Blocks used, data and indirect, in 512-byte units.
    pub sectors: u32,
}

/// An entry of a directory, as [`Ext2Reader::read_dir`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub inode: u32,
    /// `None` for a type unknown to this module.
    pub kind: Option<FileType>,
}

/// Reads an image back: used by tests, diagnostics, and host-side theme extraction.
///
/// It reads what this module writes (4 KiB blocks, block maps with indirect blocks) and resolves
/// paths through directories, but checks the image only as far as it needs to read it: it is
/// no `e2fsck`.
pub struct Ext2Reader<R> {
    pub(super) inner: R,
    blocks_count: u32,
    inodes_per_group: u32,
    inode_size: u64,
}

impl<R: Read + Seek> Ext2Reader<R> {
    /// Reads the superblock of the image `inner` holds.
    pub fn open(mut inner: R) -> Result<Self, Ext2Error> {
        let mut superblock = [0; 1024];
        inner.seek(SeekFrom::Start(1024))?;
        inner.read_exact(&mut superblock)?;
        if get16(&superblock, 56) != MAGIC {
            return Err(Ext2Error::Unreadable("no ext2 superblock".into()));
        }
        let log_block_size = get32(&superblock, 24);
        if 1024u64.checked_shl(log_block_size) != Some(BLOCK_SIZE) {
            return Err(Ext2Error::Unreadable(format!("blocks of 2^{log_block_size} KiB")));
        }
        let inode_size = match get32(&superblock, 76) {
            0 => 128,
            _ => u64::from(get16(&superblock, 88)),
        };
        let file_blocks = inner.seek(SeekFrom::End(0))? / BLOCK_SIZE;
        let blocks_count = u64::from(get32(&superblock, 4)).min(file_blocks) as u32;
        Ok(Ext2Reader { inner, blocks_count, inodes_per_group: get32(&superblock, 40), inode_size })
    }

    /// The entry at `path`, relative to the root (`""`). Symbolic links on the way are not
    /// followed.
    pub fn stat(&mut self, path: &str) -> Result<Stat, Ext2Error> {
        let mut stat = self.inode(ROOT_INODE)?.0;
        for name in path.split('/').filter(|name| !name.is_empty()) {
            if stat.kind != FileType::Directory {
                return Err(Ext2Error::NotFound(path.to_owned()));
            }
            let entry = self.entries(stat.inode)?.into_iter().find(|e| e.name == name);
            let entry = entry.ok_or_else(|| Ext2Error::NotFound(path.to_owned()))?;
            stat = self.inode(entry.inode)?.0;
        }
        Ok(stat)
    }

    /// The entries of the directory at `path`, in their order on disk, `.` and `..` included.
    pub fn read_dir(&mut self, path: &str) -> Result<Vec<DirEntry>, Ext2Error> {
        let stat = self.expect(path, FileType::Directory)?;
        self.entries(stat.inode)
    }

    /// The content of the file at `path`.
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>, Ext2Error> {
        let mut content = Vec::new();
        self.copy_file(path, &mut content)?;
        Ok(content)
    }

    /// Copies the content of the file at `path` to `out`, and returns its size: for files too
    /// large to read whole.
    pub fn copy_file(&mut self, path: &str, out: &mut impl Write) -> Result<u64, Ext2Error> {
        let stat = self.expect(path, FileType::File)?;
        self.copy_data(stat.inode, out)
    }

    /// Opens the file at `path` for streaming reads without buffering its whole content in memory.
    pub fn open_file(&mut self, path: &str) -> Result<Ext2File<'_, R>, Ext2Error> {
        let stat = self.expect(path, FileType::File)?;
        self.open_inode(stat.inode)
    }

    /// The target of the symbolic link at `path`.
    pub fn read_link(&mut self, path: &str) -> Result<String, Ext2Error> {
        let stat = self.expect(path, FileType::Symlink)?;
        let (_, i_block) = self.inode(stat.inode)?;
        let target = if stat.sectors == 0 {
            // A fast link: the target is in the inode.
            i_block.get(..stat.size as usize).map(<[u8]>::to_vec).ok_or_else(|| {
                Ext2Error::Unreadable(format!("{path}: a link of {} bytes", stat.size))
            })?
        } else {
            let mut target = Vec::new();
            self.copy_data(stat.inode, &mut target)?;
            target
        };
        String::from_utf8(target).map_err(|_| Ext2Error::Unreadable(format!("{path}'s target")))
    }

    /// The blocks of the file or directory at `path`'s data, in order (without the indirect
    /// blocks that map them).
    pub fn data_blocks(&mut self, path: &str) -> Result<Vec<u64>, Ext2Error> {
        let stat = self.stat(path)?;
        let (_, i_block) = self.inode(stat.inode)?;
        self.block_map(&i_block, stat.size.div_ceil(BLOCK_SIZE))
    }

    /// The entry at `path`, which must be of type `expected`.
    fn expect(&mut self, path: &str, expected: FileType) -> Result<Stat, Ext2Error> {
        let stat = self.stat(path)?;
        if stat.kind != expected {
            return Err(Ext2Error::WrongType { path: path.to_owned(), expected });
        }
        Ok(stat)
    }

    /// Inode `ino` and its `i_block`.
    fn inode(&mut self, ino: u32) -> Result<(Stat, [u8; 60]), Ext2Error> {
        let index = ino.checked_sub(1).filter(|_| self.inodes_per_group > 0);
        let index = index.ok_or_else(|| Ext2Error::Unreadable(format!("inode {ino}")))?;
        let group = u64::from(index / self.inodes_per_group);
        let mut descriptor = [0; 32];
        self.inner.seek(SeekFrom::Start(BLOCK_SIZE + group * 32))?;
        self.inner.read_exact(&mut descriptor)?;
        let table = u64::from(get32(&descriptor, 8));
        let at = table * BLOCK_SIZE + u64::from(index % self.inodes_per_group) * self.inode_size;
        let mut raw = [0; INODE_SIZE as usize];
        self.inner.seek(SeekFrom::Start(at))?;
        self.inner.read_exact(&mut raw)?;
        let mode = get16(&raw, 0);
        let kind = FileType::from_mode(mode)
            .ok_or_else(|| Ext2Error::Unreadable(format!("inode {ino} of mode {mode:o}")))?;
        let stat = Stat {
            inode: ino,
            kind,
            meta: Metadata {
                uid: u32::from(get16(&raw, 2)) | u32::from(get16(&raw, 120)) << 16,
                gid: u32::from(get16(&raw, 24)) | u32::from(get16(&raw, 122)) << 16,
                mode: mode & 0o7777,
                mtime: get32(&raw, 16),
            },
            size: u64::from(get32(&raw, 4)) | u64::from(get32(&raw, 108)) << 32,
            links: get16(&raw, 26),
            sectors: get32(&raw, 28),
        };
        Ok((stat, raw[40..100].try_into().expect("60 bytes")))
    }

    /// The entries of directory `ino`.
    fn entries(&mut self, ino: u32) -> Result<Vec<DirEntry>, Ext2Error> {
        let unreadable = |what: &str| Ext2Error::Unreadable(format!("directory {ino}: {what}"));
        let mut data = Vec::new();
        self.copy_data(ino, &mut data)?;
        let mut entries = Vec::new();
        let mut at = 0;
        while at + 8 <= data.len() {
            let (len, name_len) = (usize::from(get16(&data, at + 4)), usize::from(data[at + 6]));
            if len < record_len(name_len) || at % BLOCK_SIZE as usize + len > BLOCK_SIZE as usize {
                return Err(unreadable("a record crosses its block"));
            }
            let inode = get32(&data, at);
            if inode != 0 {
                let name = String::from_utf8(data[at + 8..at + 8 + name_len].to_vec())
                    .map_err(|_| unreadable("a name is not UTF-8"))?;
                entries.push(DirEntry { name, inode, kind: FileType::from_code(data[at + 7]) });
            }
            at += len;
        }
        Ok(entries)
    }

    /// Opens inode `ino` for streaming reads.
    fn open_inode(&mut self, ino: u32) -> Result<Ext2File<'_, R>, Ext2Error> {
        let (stat, i_block) = self.inode(ino)?;
        let blocks = self.block_map(&i_block, stat.size.div_ceil(BLOCK_SIZE))?;
        Ok(Ext2File {
            reader: self,
            blocks,
            block_index: 0,
            remaining: stat.size,
            buf: vec![0; BLOCK_SIZE as usize],
            pos: 0,
            valid: 0,
        })
    }

    /// Copies the data of inode `ino` to `out`, and returns its size.
    fn copy_data(&mut self, ino: u32, out: &mut impl Write) -> Result<u64, Ext2Error> {
        let mut file = self.open_inode(ino)?;
        Ok(io::copy(&mut file, out)?)
    }

    /// The first `count` data blocks that `i_block` maps.
    fn block_map(&mut self, i_block: &[u8; 60], count: u64) -> Result<Vec<u64>, Ext2Error> {
        if count > u64::from(self.blocks_count) {
            return Err(Ext2Error::Unreadable(format!(
                "block map of {count} blocks exceeds filesystem size ({})",
                self.blocks_count
            )));
        }
        let mut blocks = Vec::with_capacity(count.min(4096) as usize);
        let roots: Vec<u64> = (0..15).map(|i| u64::from(get32(i_block, i * 4))).collect();
        for (i, &root) in roots.iter().enumerate() {
            if blocks.len() as u64 == count {
                break;
            }
            match i.checked_sub(DIRECT as usize) {
                None => blocks.push(root),
                Some(level) => self.walk(root, level + 1, count, &mut blocks)?,
            }
        }
        if blocks.len() as u64 != count || blocks.contains(&0) {
            return Err(Ext2Error::Unreadable(format!("a block map of {count} blocks")));
        }
        Ok(blocks)
    }

    /// Adds the data blocks below the indirect block `block`, `depth` levels above them, until
    /// there are `count`.
    fn walk(
        &mut self,
        block: u64,
        depth: usize,
        count: u64,
        blocks: &mut Vec<u64>,
    ) -> Result<(), Ext2Error> {
        if block == 0 {
            return Err(Ext2Error::Unreadable("a hole in a block map".into()));
        }
        let mut pointers = vec![0; BLOCK_SIZE as usize];
        self.read_block(block, &mut pointers)?;
        for pointer in pointers.as_chunks::<4>().0.iter().map(|p| u64::from(u32::from_le_bytes(*p)))
        {
            if blocks.len() as u64 == count {
                break;
            }
            match depth {
                1 => blocks.push(pointer),
                _ => self.walk(pointer, depth - 1, count, blocks)?,
            }
        }
        Ok(())
    }

    fn read_block(&mut self, number: u64, block: &mut [u8]) -> io::Result<()> {
        self.inner.seek(SeekFrom::Start(number * BLOCK_SIZE))?;
        self.inner.read_exact(block)
    }
}

/// Streaming reader over one regular file inside an [`Ext2Reader`].
pub struct Ext2File<'a, R> {
    reader: &'a mut Ext2Reader<R>,
    blocks: Vec<u64>,
    block_index: usize,
    remaining: u64,
    buf: Vec<u8>,
    pos: usize,
    valid: usize,
}

impl<R: Read + Seek> Read for Ext2File<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.valid {
            if self.remaining == 0 || self.block_index >= self.blocks.len() {
                return Ok(0);
            }
            let block = self.blocks[self.block_index];
            self.reader.read_block(block, &mut self.buf)?;
            self.block_index += 1;
            self.valid = self.remaining.min(BLOCK_SIZE) as usize;
            self.remaining -= self.valid as u64;
            self.pos = 0;
        }
        let n = (self.valid - self.pos).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}
