//! ext2 filesystem images, built in one pass.
//!
//! [`Ext2Builder`] writes the image of a read-only filesystem as its entries arrive: file data
//! goes straight to the image, in the order it is added, so a multi-gigabyte tree streams from
//! its source without being unpacked anywhere first. Everything that depends on the whole tree
//! (directories, inode tables, bitmaps, group descriptors, superblocks) is written by
//! [`Ext2Builder::finish`]. No `mke2fs` is needed, so images are made on any host.
//!
//! The format is ext2 revision 1 with 4 KiB blocks, 128-byte inodes and the features every
//! Linux kernel since 2.2 reads: sparse superblock backups, file types in directory entries and
//! large files. The image has a fixed size, given up front; what the entries don't use stays
//! free space. Data is laid out contiguously: each file's blocks follow each other, with the
//! indirect blocks that map them in between, skipping only the metadata at the start of each
//! block group.
//!
//! [`Tally`] sizes an image for its entries before it is built; `Ext2Reader` (the `reader`
//! feature) reads an image back both for tests and for runtime asset extraction from the prepared
//! update medium. This module holds what they
//! share: the format's constants, its entry types and byte order; [`is_superblock`] tells an
//! ext2/3/4 filesystem by its magic.

mod builder;
#[cfg(any(test, feature = "reader"))]
mod reader;
mod tally;
#[cfg(test)]
mod tests;

pub use builder::Ext2Builder;
#[cfg(any(test, feature = "reader"))]
pub use reader::{DirEntry, Ext2File, Ext2Reader, Stat};
pub use tally::Tally;

use std::io;

/// Bytes per block.
pub const BLOCK_SIZE: u64 = 4096;
/// Blocks per group: as many as one bitmap block covers.
const BLOCKS_PER_GROUP: u64 = BLOCK_SIZE * 8;
/// Block numbers in an indirect block.
const POINTERS: u64 = BLOCK_SIZE / 4;
const INODE_SIZE: u64 = 128;
/// Group descriptors are 32 bytes.
const DESCRIPTORS_PER_BLOCK: u64 = BLOCK_SIZE / 32;
const ROOT_INODE: u32 = 2;
/// The first inode not reserved by the format.
const FIRST_INODE: u32 = 11;
/// `i_block` holds 12 direct pointers, then the single, double and triple indirect ones.
const DIRECT: u64 = 12;
/// A symlink target shorter than this is kept in the inode itself.
const FAST_SYMLINK_MAX: usize = 60;
/// A group must have room for some data besides its metadata to be worth having.
const MIN_GROUP_DATA: u64 = 64;

const MAGIC: u16 = 0xEF53;
const FEATURE_INCOMPAT_FILETYPE: u32 = 0x0002;
const FEATURE_RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
const FEATURE_RO_COMPAT_LARGE_FILE: u32 = 0x0002;

#[cfg(any(test, feature = "reader"))]
const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;

#[derive(Debug, thiserror::Error)]
pub enum Ext2Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("an image of {0} bytes is too small for a filesystem")]
    TooSmall(u64),
    #[error("the image is full: {0} doesn't fit")]
    Full(String),
    #[error("the image has no inode left for {0}")]
    NoInodes(String),
    #[error("{0} is not a plain relative path")]
    InvalidPath(String),
    #[error("{0} exists already")]
    Exists(String),
    #[error("{0}'s parent is no directory of the image")]
    NoParent(String),
    #[error("{path}: the data ended after {read} of {size} bytes")]
    ShortData { path: String, read: u64, size: u64 },
    #[error("{0} is not in the image")]
    NotFound(String),
    #[error("{path} is no {expected}")]
    WrongType { path: String, expected: FileType },
    #[error("not an image as this module writes it: {0}")]
    Unreadable(String),
}

/// Owner, permissions and modification time of an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    pub uid: u32,
    pub gid: u32,
    /// Permission bits, with setuid, setgid and sticky.
    pub mode: u16,
    /// Seconds since the epoch.
    pub mtime: u32,
}

/// What the image is made of besides its entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The image's size in bytes (whole blocks of it are used).
    pub size: u64,
    /// Inodes per block group: with the number of groups, how many entries the image can hold.
    pub inodes_per_group: u32,
    pub uuid: [u8; 16],
    /// The volume name, up to 16 bytes.
    pub label: String,
    /// When the filesystem was made, in seconds since the epoch.
    pub created: u32,
}

/// What an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileType {
    File,
    Directory,
    Symlink,
}

impl FileType {
    /// The type in an inode's mode.
    fn mode(self) -> u16 {
        match self {
            FileType::File => S_IFREG,
            FileType::Directory => S_IFDIR,
            FileType::Symlink => S_IFLNK,
        }
    }

    #[cfg(any(test, feature = "reader"))]
    const ALL: [FileType; 3] = [FileType::File, FileType::Directory, FileType::Symlink];

    #[cfg(any(test, feature = "reader"))]
    fn from_mode(mode: u16) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| mode & S_IFMT == kind.mode())
    }

    /// The type in a directory entry.
    fn code(self) -> u8 {
        match self {
            FileType::File => 1,
            FileType::Directory => 2,
            FileType::Symlink => 7,
        }
    }

    #[cfg(any(test, feature = "reader"))]
    fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.code() == code)
    }
}

impl std::fmt::Display for FileType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FileType::File => "file",
            FileType::Directory => "directory",
            FileType::Symlink => "symbolic link",
        })
    }
}

/// How many bytes of a filesystem's start [`is_superblock`] needs: the superblock is at byte
/// 1024 and 1024 bytes long.
pub const SUPERBLOCK_END: usize = 2048;

/// Whether `head`, the start of a partition or image (its first [`SUPERBLOCK_END`] bytes),
/// holds an ext2/3/4 filesystem: whether the superblock has the magic of the format.
pub fn is_superblock(head: &[u8]) -> bool {
    head.get(1024 + 56..1024 + 58) == Some(&MAGIC.to_le_bytes())
}

/// The bytes of a directory entry named with `name_len` bytes: its header, the name and
/// padding to 4 bytes.
fn record_len(name_len: usize) -> usize {
    (8 + name_len).next_multiple_of(4)
}

#[cfg(any(test, feature = "reader"))]
fn get16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

#[cfg(any(test, feature = "reader"))]
fn get32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().expect("4 bytes"))
}

fn put16(out: &mut [u8], at: usize, value: u16) {
    out[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
