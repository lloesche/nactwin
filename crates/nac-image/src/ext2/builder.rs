//! Writing an image in one pass ([`Ext2Builder`]).

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom, Write};

use super::tally::Geometry;
use super::{
    BLOCK_SIZE, BLOCKS_PER_GROUP, DIRECT, Ext2Error, FAST_SYMLINK_MAX, FEATURE_INCOMPAT_FILETYPE,
    FEATURE_RO_COMPAT_LARGE_FILE, FEATURE_RO_COMPAT_SPARSE_SUPER, FIRST_INODE, FileType,
    INODE_SIZE, MAGIC, Metadata, Options, POINTERS, ROOT_INODE, put16, put32, record_len,
};

/// An inode, as far as it is known.
#[derive(Debug, Clone)]
struct Inode {
    kind: FileType,
    meta: Metadata,
    size: u64,
    links: u16,
    /// `i_block`: block pointers, or a fast symlink's target.
    i_block: [u8; 60],
    /// Blocks used, data and indirect, in 512-byte units.
    sectors: u64,
}

/// A directory being built: its parent and its entries, in the order they were added.
#[derive(Debug)]
struct Directory {
    parent: u32,
    entries: Vec<(String, u32, u8)>,
}

/// An indirect block: where it is, and the block numbers it holds so far.
#[derive(Debug)]
struct Indirect {
    block: u64,
    pointers: Vec<u32>,
}

/// The block map of a file being written.
#[derive(Debug, Default)]
struct BlockMap {
    i_block: [u32; 15],
    /// The indirect blocks on the path to the latest block, outermost first: `levels[0]` is the
    /// one `i_block` points to.
    levels: Vec<Indirect>,
    /// Blocks allocated, data and indirect.
    blocks: u64,
}

/// Builds an ext2 image into `out`, which starts empty. See the [module](super) documentation.
pub struct Ext2Builder<W: Write + Seek> {
    out: W,
    options: Options,
    geometry: Geometry,
    /// The next block to write; every block before it is written (data, metadata placeholders
    /// or indirect blocks awaiting their content).
    cursor: u64,
    /// Inode `n` is `inodes[n - 1]`; reserved inodes are `None`.
    inodes: Vec<Option<Inode>>,
    directories: HashMap<u32, Directory>,
    paths: HashMap<String, u32>,
    /// Indirect blocks whose content is complete, written by [`finish`](Self::finish).
    indirect: Vec<Indirect>,
    /// Directories per block group.
    used_dirs: Vec<u16>,
}

impl<W: Write + Seek> Ext2Builder<W> {
    /// Starts an image with an empty root directory of `root` and `lost+found`.
    pub fn new(out: W, options: Options, root: Metadata) -> Result<Self, Ext2Error> {
        let geometry = Geometry::new(options.size, options.inodes_per_group)?;
        let mut builder = Self {
            out,
            options,
            geometry,
            cursor: 0,
            inodes: vec![None; (FIRST_INODE - 1) as usize],
            directories: HashMap::new(),
            paths: HashMap::new(),
            indirect: Vec::new(),
            used_dirs: vec![0; geometry.groups as usize],
        };
        let root_inode = Inode { links: 2, ..Inode::new(FileType::Directory, root) };
        builder.inodes[(ROOT_INODE - 1) as usize] = Some(root_inode);
        builder.used_dirs[0] = 1;
        let root_dir = Directory { parent: ROOT_INODE, entries: Vec::new() };
        builder.directories.insert(ROOT_INODE, root_dir);
        builder.paths.insert(String::new(), ROOT_INODE);
        let lost_found = Metadata { uid: 0, gid: 0, mode: 0o700, mtime: builder.options.created };
        builder.add_dir("lost+found", lost_found)?;
        Ok(builder)
    }

    /// Adds a directory; a directory added before gets `meta` instead of its earlier metadata.
    /// The root is `""`.
    pub fn add_dir(&mut self, path: &str, meta: Metadata) -> Result<(), Ext2Error> {
        if let Some(&ino) = self.paths.get(path)
            && self.directories.contains_key(&ino)
        {
            self.inode_mut(ino).meta = meta;
            return Ok(());
        }
        let (ino, parent) =
            self.add_entry(path, Inode { links: 2, ..Inode::new(FileType::Directory, meta) })?;
        self.directories.insert(ino, Directory { parent, entries: Vec::new() });
        // The new directory's `..`.
        self.inode_mut(parent).links += 1;
        let group = self.group_of_inode(ino);
        self.used_dirs[group] += 1;
        Ok(())
    }

    /// Adds a regular file of `size` bytes, read from `data`.
    pub fn add_file(
        &mut self,
        path: &str,
        meta: Metadata,
        size: u64,
        data: &mut impl Read,
    ) -> Result<(), Ext2Error> {
        let (ino, _) =
            self.add_entry(path, Inode { links: 1, ..Inode::new(FileType::File, meta) })?;
        let mut read = 0;
        let map = self.write_blocks(size.div_ceil(BLOCK_SIZE), |_, block| {
            let len = (size - read).min(BLOCK_SIZE) as usize;
            data.read_exact(&mut block[..len]).map_err(|err| match err.kind() {
                io::ErrorKind::UnexpectedEof => {
                    Ext2Error::ShortData { path: path.to_owned(), read, size }
                }
                _ => err.into(),
            })?;
            read += len as u64;
            Ok(())
        })?;
        self.inode_mut(ino).set_data(size, map);
        Ok(())
    }

    /// Adds a symbolic link to `target`.
    pub fn add_symlink(
        &mut self,
        path: &str,
        meta: Metadata,
        target: &str,
    ) -> Result<(), Ext2Error> {
        let (ino, _) =
            self.add_entry(path, Inode { links: 1, ..Inode::new(FileType::Symlink, meta) })?;
        let target = target.as_bytes();
        if target.len() < FAST_SYMLINK_MAX {
            let inode = self.inode_mut(ino);
            inode.i_block[..target.len()].copy_from_slice(target);
            inode.size = target.len() as u64;
        } else {
            let map = self.write_data(target)?;
            self.inode_mut(ino).set_data(target.len() as u64, map);
        }
        Ok(())
    }

    /// Writes the directories and the filesystem's metadata, and returns the output, whose
    /// length is the image's size.
    pub fn finish(mut self) -> Result<W, Ext2Error> {
        let mut directories: Vec<_> = std::mem::take(&mut self.directories).into_iter().collect();
        directories.sort_by_key(|(ino, _)| *ino);
        for (ino, directory) in directories {
            let data = directory_blocks(ino, directory.parent, &directory.entries);
            let map = self.write_data(&data)?;
            self.inode_mut(ino).set_data(data.len() as u64, map);
        }
        // The rest is free space, zeros: the image ends with its last block, written or not.
        // (The metadata at the start of each group comes next.)
        let image_size = self.geometry.blocks * BLOCK_SIZE;
        if self.cursor < self.geometry.blocks {
            self.out.seek(SeekFrom::Start(image_size - 1))?;
            self.out.write_all(&[0])?;
        }
        for indirect in std::mem::take(&mut self.indirect) {
            let mut block = vec![0; BLOCK_SIZE as usize];
            for (i, pointer) in indirect.pointers.iter().enumerate() {
                put32(&mut block, i * 4, *pointer);
            }
            self.write_at(indirect.block, &block)?;
        }
        self.write_inode_tables()?;
        self.write_bitmaps_and_superblocks()?;
        self.out.flush()?;
        Ok(self.out)
    }

    /// Registers an entry at `path`: a new inode, listed in its parent directory. Returns the
    /// inode's number and its parent's.
    fn add_entry(&mut self, path: &str, inode: Inode) -> Result<(u32, u32), Ext2Error> {
        let (parent_path, name) = split_path(path)?;
        if self.paths.contains_key(path) {
            return Err(Ext2Error::Exists(path.to_owned()));
        }
        let parent = self
            .paths
            .get(parent_path)
            .copied()
            .filter(|parent| self.directories.contains_key(parent))
            .ok_or_else(|| Ext2Error::NoParent(path.to_owned()))?;
        let ino = u32::try_from(self.inodes.len() + 1).expect("fewer than 2^32 inodes");
        if u64::from(ino) > self.geometry.inodes() {
            return Err(Ext2Error::NoInodes(path.to_owned()));
        }
        let file_type = inode.kind.code();
        self.inodes.push(Some(inode));
        let directory = self.directories.get_mut(&parent).expect("checked above");
        directory.entries.push((name.to_owned(), ino, file_type));
        self.paths.insert(path.to_owned(), ino);
        Ok((ino, parent))
    }

    fn inode_mut(&mut self, ino: u32) -> &mut Inode {
        self.inodes[(ino - 1) as usize].as_mut().expect("an inode in use")
    }

    fn group_of_inode(&self, ino: u32) -> usize {
        ((ino - 1) / self.geometry.inodes_per_group) as usize
    }

    /// Writes `data`, padded to whole blocks, and returns its block map.
    fn write_data(&mut self, data: &[u8]) -> Result<BlockMap, Ext2Error> {
        self.write_blocks(data.len().div_ceil(BLOCK_SIZE as usize) as u64, |i, block| {
            let start = (i * BLOCK_SIZE) as usize;
            let chunk = &data[start..data.len().min(start + BLOCK_SIZE as usize)];
            block[..chunk.len()].copy_from_slice(chunk);
            Ok(())
        })
    }

    /// Allocates and writes `count` blocks, the `i`th filled by `fill(i, block)` (a zeroed
    /// block), with the indirect blocks that map them, and returns their map.
    fn write_blocks(
        &mut self,
        count: u64,
        mut fill: impl FnMut(u64, &mut [u8]) -> Result<(), Ext2Error>,
    ) -> Result<BlockMap, Ext2Error> {
        let mut map = BlockMap::default();
        let mut block = vec![0; BLOCK_SIZE as usize];
        for i in 0..count {
            self.open_indirect_blocks(&mut map, i)?;
            block.fill(0);
            fill(i, &mut block)?;
            let at = pointer(self.allocate()?);
            self.out.write_all(&block)?;
            map.blocks += 1;
            match map.levels.last_mut() {
                Some(innermost) => innermost.pointers.push(at),
                None => map.i_block[i as usize] = at,
            }
        }
        // The indirect blocks still open are complete now.
        self.indirect.append(&mut map.levels);
        Ok(map)
    }

    /// Before logical block `i` of a file: allocates the indirect blocks that it is the first
    /// block below, and closes those it has left.
    fn open_indirect_blocks(&mut self, map: &mut BlockMap, i: u64) -> Result<(), Ext2Error> {
        let Some((depth, index)) = indirection(i) else { return Ok(()) };
        // The indirect block at a level is new when the block is the first below it: when the
        // indexes from that level inward are all zero.
        let first_new = index[..depth].iter().rposition(|&n| n != 0).map_or(0, |last| last + 1);
        let closed = map.levels.split_off(first_new.min(map.levels.len()));
        self.indirect.extend(closed);
        for level in first_new..depth {
            let block = self.allocate()?;
            self.out.write_all(&[0; BLOCK_SIZE as usize])?;
            map.blocks += 1;
            match level {
                0 => map.i_block[DIRECT as usize + depth - 1] = pointer(block),
                _ => map.levels[level - 1].pointers.push(pointer(block)),
            }
            map.levels.push(Indirect { block, pointers: Vec::new() });
        }
        Ok(())
    }

    /// The next block for data, past the metadata at the start of its group. The metadata is
    /// written as zeros here, and its content by [`finish`](Self::finish).
    fn allocate(&mut self) -> Result<u64, Ext2Error> {
        // At the image's end (which can be a group's start): nothing is written past it.
        if self.cursor >= self.geometry.blocks {
            let size = self.geometry.blocks * BLOCK_SIZE;
            return Err(Ext2Error::Full(format!("the image of {size} bytes")));
        }
        let group = self.cursor / BLOCKS_PER_GROUP;
        let data_start = self.geometry.start(group) + self.geometry.metadata_blocks(group);
        while self.cursor < data_start {
            self.out.write_all(&[0; BLOCK_SIZE as usize])?;
            self.cursor += 1;
        }
        self.cursor += 1;
        Ok(self.cursor - 1)
    }

    fn write_at(&mut self, block: u64, data: &[u8]) -> io::Result<()> {
        self.out.seek(SeekFrom::Start(block * BLOCK_SIZE))?;
        self.out.write_all(data)
    }

    fn write_inode_tables(&mut self) -> io::Result<()> {
        let per_group = self.geometry.inodes_per_group as usize;
        let mut tables = Vec::new();
        for (group, chunk) in self.inodes.chunks(per_group).enumerate() {
            let mut table = vec![0; chunk.len() * INODE_SIZE as usize];
            for (i, inode) in chunk.iter().enumerate() {
                if let Some(inode) = inode {
                    let at = i * INODE_SIZE as usize;
                    inode.encode(&mut table[at..at + INODE_SIZE as usize]);
                }
            }
            tables.push((self.geometry.inode_table(group as u64), table));
        }
        for (block, table) in tables {
            self.write_at(block, &table)?;
        }
        Ok(())
    }

    fn write_bitmaps_and_superblocks(&mut self) -> io::Result<()> {
        let geometry = self.geometry;
        let per_group = u64::from(geometry.inodes_per_group);
        let used_inodes = self.inodes.len() as u64;
        let mut descriptors = vec![0; (geometry.gdt_blocks * BLOCK_SIZE) as usize];
        let (mut free_blocks, mut free_inodes) = (0, 0);
        for group in 0..geometry.groups {
            let start = geometry.start(group);
            let size = geometry.group_blocks(group);
            // Used: the group's metadata and everything written before the cursor.
            let metadata_end = start + geometry.metadata_blocks(group);
            let used = self.cursor.clamp(start, start + size).max(metadata_end) - start;
            let mut bitmap = vec![0; BLOCK_SIZE as usize];
            set_bits(&mut bitmap, 0..used);
            // Bits past the end of a short last group count as used.
            set_bits(&mut bitmap, size..BLOCKS_PER_GROUP);
            self.write_at(geometry.block_bitmap(group), &bitmap)?;

            let inodes_used = used_inodes.saturating_sub(group * per_group).min(per_group);
            let mut bitmap = vec![0; BLOCK_SIZE as usize];
            set_bits(&mut bitmap, 0..inodes_used);
            set_bits(&mut bitmap, per_group..BLOCKS_PER_GROUP);
            self.write_at(geometry.inode_bitmap(group), &bitmap)?;

            let (group_free_blocks, group_free_inodes) = (size - used, per_group - inodes_used);
            free_blocks += group_free_blocks;
            free_inodes += group_free_inodes;
            let descriptor = &mut descriptors[(group * 32) as usize..][..32];
            put32(descriptor, 0, pointer(geometry.block_bitmap(group)));
            put32(descriptor, 4, pointer(geometry.inode_bitmap(group)));
            put32(descriptor, 8, pointer(geometry.inode_table(group)));
            put16(descriptor, 12, group_free_blocks as u16);
            put16(descriptor, 14, group_free_inodes as u16);
            put16(descriptor, 16, self.used_dirs[group as usize]);
        }
        for group in (0..geometry.groups).filter(|&group| Geometry::has_superblock(group)) {
            let superblock = self.superblock(group, free_blocks, free_inodes);
            let start = geometry.start(group);
            // The superblock is at byte 1024 of the filesystem; a backup starts its block.
            let offset = if group == 0 { 1024 } else { 0 };
            self.out.seek(SeekFrom::Start(start * BLOCK_SIZE + offset))?;
            self.out.write_all(&superblock)?;
            self.write_at(start + 1, &descriptors)?;
        }
        Ok(())
    }

    fn superblock(&self, group: u64, free_blocks: u64, free_inodes: u64) -> [u8; 1024] {
        let geometry = &self.geometry;
        let created = self.options.created;
        let mut sb = [0; 1024];
        put32(&mut sb, 0, geometry.inodes() as u32);
        put32(&mut sb, 4, pointer(geometry.blocks));
        put32(&mut sb, 12, free_blocks as u32);
        put32(&mut sb, 16, free_inodes as u32);
        // The first data block (20) is 0 with blocks of 4 KiB.
        put32(&mut sb, 24, 2); // log2(block size) - 10
        put32(&mut sb, 28, 2); // fragments are blocks
        put32(&mut sb, 32, BLOCKS_PER_GROUP as u32);
        put32(&mut sb, 36, BLOCKS_PER_GROUP as u32);
        put32(&mut sb, 40, geometry.inodes_per_group);
        put32(&mut sb, 48, created); // last write
        put16(&mut sb, 54, 0xFFFF); // no check forced after a number of mounts
        put16(&mut sb, 56, MAGIC);
        put16(&mut sb, 58, 1); // cleanly unmounted
        put16(&mut sb, 60, 1); // on errors: continue
        put32(&mut sb, 64, created); // last check
        put32(&mut sb, 76, 1); // revision 1: dynamic inode sizes and features
        put32(&mut sb, 84, FIRST_INODE);
        put16(&mut sb, 88, INODE_SIZE as u16);
        put16(&mut sb, 90, group as u16);
        put32(&mut sb, 96, FEATURE_INCOMPAT_FILETYPE);
        put32(&mut sb, 100, FEATURE_RO_COMPAT_SPARSE_SUPER | FEATURE_RO_COMPAT_LARGE_FILE);
        sb[104..120].copy_from_slice(&self.options.uuid);
        let label = self.options.label.as_bytes();
        let label = &label[..label.len().min(16)];
        sb[120..120 + label.len()].copy_from_slice(label);
        sb
    }
}

/// A block number as the format stores it.
fn pointer(block: u64) -> u32 {
    u32::try_from(block).expect("ext2 block numbers fit 32 bits")
}

/// Where logical block `i` of a file is mapped from: `None` for a direct block, else the
/// indirection depth (1 to 3) and the index into each level's indirect block, outermost first.
pub(super) fn indirection(i: u64) -> Option<(usize, [u64; 3])> {
    let mut rest = i.checked_sub(DIRECT)?;
    let mut span = POINTERS;
    for depth in 1..=3 {
        if rest < span {
            let mut index = [0; 3];
            let mut unit = span;
            for slot in index.iter_mut().take(depth) {
                unit /= POINTERS;
                *slot = rest / unit % POINTERS;
            }
            return Some((depth, index));
        }
        rest -= span;
        span *= POINTERS;
    }
    panic!("block {i} is beyond what ext2 can map");
}

impl Inode {
    fn new(kind: FileType, meta: Metadata) -> Self {
        Inode { kind, meta, size: 0, links: 0, i_block: [0; 60], sectors: 0 }
    }

    fn set_data(&mut self, size: u64, map: BlockMap) {
        self.size = size;
        self.sectors = map.blocks * (BLOCK_SIZE / 512);
        for (i, pointer) in map.i_block.iter().enumerate() {
            self.i_block[i * 4..i * 4 + 4].copy_from_slice(&pointer.to_le_bytes());
        }
    }

    fn encode(&self, out: &mut [u8]) {
        let meta = &self.meta;
        put16(out, 0, self.kind.mode() | (meta.mode & 0o7777));
        put16(out, 2, meta.uid as u16);
        put32(out, 4, self.size as u32);
        put32(out, 8, meta.mtime);
        put32(out, 12, meta.mtime);
        put32(out, 16, meta.mtime);
        put16(out, 24, meta.gid as u16);
        put16(out, 26, self.links);
        put32(out, 28, self.sectors as u32);
        out[40..100].copy_from_slice(&self.i_block);
        put32(out, 108, (self.size >> 32) as u32);
        put16(out, 120, (meta.uid >> 16) as u16);
        put16(out, 122, (meta.gid >> 16) as u16);
    }
}

/// A directory's data: `.`, `..` and its entries, packed into whole blocks.
fn directory_blocks(ino: u32, parent: u32, entries: &[(String, u32, u8)]) -> Vec<u8> {
    let all = [(".".to_owned(), ino, 2), ("..".to_owned(), parent, 2)];
    let mut data = Vec::new();
    // Where the latest entry starts, so its record can be stretched to its block's end.
    let mut last = 0;
    for (name, ino, file_type) in all.iter().chain(entries) {
        let len = record_len(name.len());
        let block_end = data.len().next_multiple_of(BLOCK_SIZE as usize);
        if data.is_empty() || data.len() + len > block_end {
            if !data.is_empty() {
                stretch(&mut data, last, block_end);
            }
            data.resize(data.len().next_multiple_of(BLOCK_SIZE as usize), 0);
        }
        last = data.len();
        let mut entry = vec![0; len];
        put32(&mut entry, 0, *ino);
        put16(&mut entry, 4, len as u16);
        entry[6] = name.len() as u8;
        entry[7] = *file_type;
        entry[8..8 + name.len()].copy_from_slice(name.as_bytes());
        data.extend_from_slice(&entry);
    }
    let end = data.len().next_multiple_of(BLOCK_SIZE as usize);
    stretch(&mut data, last, end);
    data.resize(end, 0);
    data
}

/// Extends the record of the entry at `at` to `end`.
fn stretch(data: &mut [u8], at: usize, end: usize) {
    put16(data, at + 4, (end - at) as u16);
}

/// Splits `path` into its parent's path and its name.
fn split_path(path: &str) -> Result<(&str, &str), Ext2Error> {
    let invalid = || Ext2Error::InvalidPath(path.to_owned());
    if path.is_empty()
        || path.split('/').any(|c| c.is_empty() || c == "." || c == ".." || c.len() > 255)
    {
        return Err(invalid());
    }
    Ok(path.rsplit_once('/').unwrap_or(("", path)))
}

fn set_bits(bitmap: &mut [u8], bits: std::ops::Range<u64>) {
    for bit in bits {
        bitmap[(bit / 8) as usize] |= 1 << (bit % 8);
    }
}
