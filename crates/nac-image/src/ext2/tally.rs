//! Sizing: what an image's entries take ([`Tally`]) and where everything is in an image of a
//! given size ([`Geometry`]).

use std::collections::HashMap;

use super::{
    BLOCK_SIZE, BLOCKS_PER_GROUP, DESCRIPTORS_PER_BLOCK, DIRECT, Ext2Error, FAST_SYMLINK_MAX,
    FIRST_INODE, INODE_SIZE, MIN_GROUP_DATA, Options, POINTERS, record_len,
};

/// Sizes an image for the entries it is to hold, before it is built.
///
/// Fed every entry as [`Ext2Builder`](super::Ext2Builder) will be (directories, files and links, by
/// path), it counts what the builder will write: each file's data blocks and the indirect blocks
/// that map them, each directory's blocks of entries, and the inodes. [`options`](Self::options)
/// turns that into the smallest image with room for it all, its inode tables and the metadata at
/// the start of every block group, plus a small margin. Inodes are generous, twice the entries: at
/// 128 bytes each, they cost little.
#[derive(Debug, Clone)]
pub struct Tally {
    /// Inodes of the entries, beyond the reserved ones.
    pub(super) inodes: u64,
    /// Blocks of the files and links: data and indirect blocks.
    blocks: u64,
    /// The directories, by path, with how their entries fill their blocks.
    directories: HashMap<String, DirectorySize>,
}

/// How a directory's entries fill its blocks, as the builder packs them.
#[derive(Debug, Clone, Copy)]
struct DirectorySize {
    blocks: u64,
    /// Bytes used of the last block.
    used: u64,
}

impl DirectorySize {
    /// An empty directory: `.` and `..`.
    const EMPTY: Self = DirectorySize { blocks: 1, used: 2 * 12 };

    fn add(&mut self, name_len: usize) {
        let len = record_len(name_len) as u64;
        if self.used + len > BLOCK_SIZE {
            self.blocks += 1;
            self.used = len;
        } else {
            self.used += len;
        }
    }
}

impl Tally {
    /// Unused inodes besides twice the entries.
    const SPARE_INODES: u64 = 256;
    /// The margin: a fraction of the data, and some blocks.
    const MARGIN_DIVISOR: u64 = 256;
    const MARGIN_BLOCKS: u64 = 256;

    /// A tally of an empty image: the root directory and `lost+found`.
    pub fn new() -> Self {
        let mut tally = Tally { inodes: 0, blocks: 0, directories: HashMap::new() };
        tally.directories.insert(String::new(), DirectorySize::EMPTY);
        tally.add_dir("lost+found");
        tally
    }

    /// Counts a directory; one counted before (the root, `""`, too) adds nothing.
    pub fn add_dir(&mut self, path: &str) {
        if !self.directories.contains_key(path) {
            self.add_entry(path);
            self.directories.insert(path.to_owned(), DirectorySize::EMPTY);
        }
    }

    /// Counts a regular file of `size` bytes.
    pub fn add_file(&mut self, path: &str, size: u64) {
        self.add_entry(path);
        self.blocks += mapped_blocks(size.div_ceil(BLOCK_SIZE));
    }

    /// Counts a symbolic link to a target of `target_len` bytes.
    pub fn add_symlink(&mut self, path: &str, target_len: usize) {
        self.add_entry(path);
        if target_len >= FAST_SYMLINK_MAX {
            self.blocks += mapped_blocks((target_len as u64).div_ceil(BLOCK_SIZE));
        }
    }

    /// The options of an image that holds what was counted, with the given identity.
    pub fn options(&self, uuid: [u8; 16], label: impl Into<String>, created: u32) -> Options {
        let data = self.data_blocks();
        let margin = data / Self::MARGIN_DIVISOR + Self::MARGIN_BLOCKS;
        let inodes = 2 * (u64::from(FIRST_INODE) + self.inodes) + Self::SPARE_INODES;
        let geometry = Geometry::smallest(data + margin, inodes);
        Options {
            size: geometry.blocks * BLOCK_SIZE,
            inodes_per_group: geometry.inodes_per_group,
            uuid,
            label: label.into(),
            created,
        }
    }

    /// The blocks the builder writes besides the groups' metadata.
    pub(super) fn data_blocks(&self) -> u64 {
        let directories: u64 =
            self.directories.values().map(|directory| mapped_blocks(directory.blocks)).sum();
        self.blocks + directories
    }

    /// An entry's inode, and its record in its parent.
    fn add_entry(&mut self, path: &str) {
        self.inodes += 1;
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        // An unknown parent is the builder's error to report; its entries count all the same.
        let parent = self.directories.entry(parent.to_owned()).or_insert(DirectorySize::EMPTY);
        parent.add(name.len());
    }
}

impl Default for Tally {
    fn default() -> Self {
        Self::new()
    }
}

/// The blocks of `data` blocks of a file: those and the indirect blocks that map them.
pub(super) fn mapped_blocks(data: u64) -> u64 {
    let mut rest = data.saturating_sub(DIRECT);
    let mut indirect = 0;
    // The single, double and triple indirect trees: each level's blocks map the level below.
    let mut span = POINTERS;
    for depth in 1..=3 {
        if rest == 0 {
            break;
        }
        let here = rest.min(span);
        let mut unit = 1;
        for _ in 0..depth {
            unit *= POINTERS;
            indirect += here.div_ceil(unit);
        }
        rest -= here;
        span *= POINTERS;
    }
    data + indirect
}

/// Where everything is: the image's size split into block groups, and what each group starts
/// with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Geometry {
    pub(super) blocks: u64,
    pub(super) groups: u64,
    pub(super) gdt_blocks: u64,
    pub(super) inodes_per_group: u32,
    inode_table_blocks: u64,
}

impl Geometry {
    /// The geometry of an image of `size` bytes with (about) `inodes_per_group`.
    pub(super) fn new(size: u64, inodes_per_group: u32) -> Result<Self, Ext2Error> {
        let inodes_per_group = Self::round_inodes(u64::from(inodes_per_group));
        let mut blocks = size / BLOCK_SIZE;
        loop {
            let geometry = Self::of(blocks, inodes_per_group);
            if geometry.groups == 0 {
                return Err(Ext2Error::TooSmall(size));
            }
            if geometry.last_group_fits() {
                return Ok(geometry);
            }
            // A last group too small to hold its metadata and some data is left out.
            blocks = (geometry.groups - 1) * BLOCKS_PER_GROUP;
        }
    }

    /// The smallest geometry with room for `data` blocks of data and `inodes` inodes.
    pub(super) fn smallest(data: u64, inodes: u64) -> Self {
        let mut groups = 1;
        loop {
            let inodes_per_group = Self::round_inodes(inodes.div_ceil(groups));
            if u64::from(inodes_per_group) * groups < inodes {
                // As many inodes as a group holds are not enough.
                groups = inodes.div_ceil(BLOCKS_PER_GROUP);
                continue;
            }
            let full = Self::of(groups * BLOCKS_PER_GROUP, inodes_per_group);
            let needed = data + (0..groups).map(|group| full.metadata_blocks(group)).sum::<u64>();
            if needed <= full.blocks {
                // The last group is kept only with some data besides its metadata.
                let last = groups - 1;
                let last_min = full.start(last) + full.metadata_blocks(last) + MIN_GROUP_DATA;
                return Self::of(needed.max(last_min), inodes_per_group);
            }
            groups = (groups + 1).max(needed.div_ceil(BLOCKS_PER_GROUP));
        }
    }

    /// Inodes per group as the format has them: whole inode table blocks, and no more than an
    /// inode bitmap of one block covers.
    fn round_inodes(inodes: u64) -> u32 {
        let per_block = BLOCK_SIZE / INODE_SIZE;
        let rounded = inodes.clamp(u64::from(FIRST_INODE), BLOCKS_PER_GROUP);
        (rounded.div_ceil(per_block) * per_block) as u32
    }

    /// The geometry of `blocks`, with `inodes_per_group` as [`round_inodes`](Self::round_inodes)
    /// gives them.
    fn of(blocks: u64, inodes_per_group: u32) -> Self {
        let groups = blocks.div_ceil(BLOCKS_PER_GROUP);
        Geometry {
            blocks,
            groups,
            gdt_blocks: groups.div_ceil(DESCRIPTORS_PER_BLOCK),
            inodes_per_group,
            inode_table_blocks: u64::from(inodes_per_group) * INODE_SIZE / BLOCK_SIZE,
        }
    }

    /// Whether the last group holds its metadata and some data.
    fn last_group_fits(&self) -> bool {
        let last = self.groups - 1;
        self.group_blocks(last) >= self.metadata_blocks(last) + MIN_GROUP_DATA
    }

    pub(super) fn start(&self, group: u64) -> u64 {
        group * BLOCKS_PER_GROUP
    }

    /// The blocks of `group` (the last one may be shorter).
    pub(super) fn group_blocks(&self, group: u64) -> u64 {
        (self.blocks - self.start(group)).min(BLOCKS_PER_GROUP)
    }

    /// Whether `group` holds a copy of the superblock and the group descriptors: with sparse
    /// superblocks, groups 0, 1 and the powers of 3, 5 and 7.
    pub(super) fn has_superblock(group: u64) -> bool {
        let power_of = |base: u64| {
            let mut n = base;
            while n < group {
                n *= base;
            }
            n == group
        };
        group <= 1 || power_of(3) || power_of(5) || power_of(7)
    }

    fn superblock_blocks(&self, group: u64) -> u64 {
        if Self::has_superblock(group) { 1 + self.gdt_blocks } else { 0 }
    }

    pub(super) fn block_bitmap(&self, group: u64) -> u64 {
        self.start(group) + self.superblock_blocks(group)
    }

    pub(super) fn inode_bitmap(&self, group: u64) -> u64 {
        self.block_bitmap(group) + 1
    }

    pub(super) fn inode_table(&self, group: u64) -> u64 {
        self.block_bitmap(group) + 2
    }

    /// Blocks at the start of `group` that hold metadata.
    pub(super) fn metadata_blocks(&self, group: u64) -> u64 {
        self.superblock_blocks(group) + 2 + self.inode_table_blocks
    }

    pub(super) fn inodes(&self) -> u64 {
        self.groups * u64::from(self.inodes_per_group)
    }
}
