//! The builder, the tally and the reader, checked against each other and `e2fsck`.

use std::collections::HashMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::builder::indirection;
use super::tally::{Geometry, mapped_blocks};
use super::*;

const META: Metadata = Metadata { uid: 1001, gid: 1004, mode: 0o644, mtime: 1_700_000_000 };
const DIR: Metadata = Metadata { mode: 0o755, ..META };

fn options(size: u64) -> Options {
    Options {
        size,
        inodes_per_group: 64,
        uuid: [7; 16],
        label: "test".into(),
        created: 1_600_000_000,
    }
}

fn builder(size: u64) -> Ext2Builder<Cursor<Vec<u8>>> {
    Ext2Builder::new(Cursor::new(Vec::new()), options(size), DIR).unwrap()
}

fn finish(builder: Ext2Builder<Cursor<Vec<u8>>>) -> Vec<u8> {
    builder.finish().unwrap().into_inner()
}

fn reader(image: &[u8]) -> Ext2Reader<Cursor<&[u8]>> {
    Ext2Reader::open(Cursor::new(image)).unwrap()
}

/// A pattern that differs in every block.
fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| ((i / 4096 * 31 + i * 7) as u8).wrapping_add(seed)).collect()
}

/// Content too large to hold: zeros but for a pattern in every 4099th block and the last
/// two, so an image of it stays small in a [`Sparse`] one and is still told apart. Written
/// to, it checks that what it is given is that content.
struct Marked {
    len: u64,
    position: u64,
}

impl Marked {
    fn new(len: u64) -> Self {
        Marked { len, position: 0 }
    }

    fn is_marked(&self, block: u64) -> bool {
        block.is_multiple_of(4099) || block + 2 >= self.len.div_ceil(BLOCK_SIZE)
    }

    /// The content from `offset`, into `buf` (within one block).
    fn fill(&self, offset: u64, buf: &mut [u8]) {
        let block = offset / BLOCK_SIZE;
        if self.is_marked(block) {
            for (i, byte) in buf.iter_mut().enumerate() {
                *byte = ((offset + i as u64) * 7 + block) as u8 | 1;
            }
        } else {
            buf.fill(0);
        }
    }

    /// The length of what is next, up to `max` bytes: no further than the block's end.
    fn span(&self, max: usize) -> usize {
        let in_block = BLOCK_SIZE - self.position % BLOCK_SIZE;
        (max as u64).min(in_block).min(self.len - self.position) as usize
    }
}

impl Read for Marked {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.span(buf.len());
        self.fill(self.position, &mut buf[..len]);
        self.position += len as u64;
        Ok(len)
    }
}

impl Write for Marked {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = self.span(buf.len());
        assert!(len > 0 || buf.is_empty(), "more than {} bytes", self.len);
        let mut expected = vec![0; len];
        self.fill(self.position, &mut expected);
        assert!(buf[..len] == expected, "the content differs at {}", self.position);
        self.position += len as u64;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// An image in memory that stores only the blocks written with something but zeros: room
/// for images of many gigabytes, as long as they are mostly zeros.
#[derive(Default)]
struct Sparse {
    blocks: HashMap<u64, Box<[u8]>>,
    len: u64,
    position: u64,
}

impl Sparse {
    /// The block of the position, the offset in it, and the length of what is next there,
    /// up to `max` bytes.
    fn span(&self, max: usize) -> (u64, usize, usize) {
        let (block, offset) = (self.position / BLOCK_SIZE, self.position % BLOCK_SIZE);
        (block, offset as usize, max.min((BLOCK_SIZE - offset) as usize))
    }

    fn superblock(&self) -> &[u8] {
        &self.blocks[&0][1024..2048]
    }

    /// Writes the image to `path`, as a sparse file where the filesystem has them.
    fn save(&self, path: &Path) {
        let mut file = std::fs::File::create(path).unwrap();
        file.set_len(self.len).unwrap();
        for (block, data) in &self.blocks {
            file.seek(SeekFrom::Start(block * BLOCK_SIZE)).unwrap();
            file.write_all(data).unwrap();
        }
    }
}

impl Write for Sparse {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (block, offset, len) = self.span(buf.len());
        let chunk = &buf[..len];
        match self.blocks.get_mut(&block) {
            Some(data) => data[offset..offset + len].copy_from_slice(chunk),
            None if chunk.iter().any(|&b| b != 0) => {
                let mut data = vec![0; BLOCK_SIZE as usize].into_boxed_slice();
                data[offset..offset + len].copy_from_slice(chunk);
                self.blocks.insert(block, data);
            }
            None => {}
        }
        self.position += len as u64;
        self.len = self.len.max(self.position);
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Sparse {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.len.saturating_sub(self.position);
        let (block, offset, len) = self.span(buf.len().min(left as usize));
        match self.blocks.get(&block) {
            Some(data) => buf[..len].copy_from_slice(&data[offset..offset + len]),
            None => buf[..len].fill(0),
        }
        self.position += len as u64;
        Ok(len)
    }
}

impl Seek for Sparse {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

/// Checks an image with `e2fsck -fn`, written to a file by `save`; skipped where there is
/// no `e2fsck`.
fn e2fsck(name: &str, save: impl FnOnce(&Path)) {
    if std::process::Command::new("e2fsck").arg("-V").output().is_err() {
        eprintln!("e2fsck is not on PATH: the {name} image is not checked with it");
        return;
    }
    let file = format!("nac-ext2-{name}-{}.img", std::process::id());
    let path = std::env::temp_dir().join(file);
    save(&path);
    let output = std::process::Command::new("e2fsck").arg("-fn").arg(&path).output();
    let _ = std::fs::remove_file(&path);
    let output = output.unwrap();
    assert!(
        output.status.success(),
        "e2fsck found errors in the {name} image:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn e2fsck_bytes(name: &str, image: &[u8]) {
    e2fsck(name, |path| std::fs::write(path, image).unwrap());
}

/// The blocks of the groups' metadata.
fn metadata_total(geometry: &Geometry) -> u64 {
    (0..geometry.groups).map(|group| geometry.metadata_blocks(group)).sum()
}

#[test]
fn a_small_image_holds_its_tree() {
    let mut b = builder(8 << 20);
    b.add_dir("data", DIR).unwrap();
    b.add_dir("data/sub", DIR).unwrap();
    b.add_file("data/empty", META, 0, &mut io::empty()).unwrap();
    let small = pattern(5000, 1);
    b.add_file("data/small", META, small.len() as u64, &mut small.as_slice()).unwrap();
    let indirect = pattern(13 * 4096 + 17, 2);
    b.add_file("data/sub/indirect", META, indirect.len() as u64, &mut indirect.as_slice()).unwrap();
    b.add_symlink("data/fast", META, "/media/datastore/nav/map/x").unwrap();
    let long = "/a".repeat(70);
    b.add_symlink("data/slow", META, &long).unwrap();
    let image = finish(b);
    e2fsck_bytes("small", &image);

    assert_eq!(image.len(), 8 << 20);
    let mut fs = reader(&image);
    let root = fs.read_dir("").unwrap();
    let names: Vec<_> = root.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, [".", "..", "lost+found", "data"]);
    assert_eq!(fs.stat("lost+found").unwrap().inode, FIRST_INODE);
    assert_eq!(fs.stat("").unwrap().links, 4, "., lost+found/.. and data/..");

    let data = fs.stat("data").unwrap();
    assert_eq!((data.kind, data.meta, data.links), (FileType::Directory, DIR, 3));
    let small_stat = fs.stat("data/small").unwrap();
    assert_eq!((small_stat.kind, small_stat.meta), (FileType::File, META));
    assert_eq!(small_stat.sectors, 16);
    assert_eq!(fs.read_file("data/small").unwrap(), small);
    assert_eq!(fs.read_file("data/sub/indirect").unwrap(), indirect);
    let indirect_stat = fs.stat("data/sub/indirect").unwrap();
    assert_eq!(indirect_stat.sectors, (14 + 1) * 8, "14 data blocks and one indirect");
    assert_eq!(fs.read_file("data/empty").unwrap(), b"");

    let fast = fs.stat("data/fast").unwrap();
    assert_eq!((fast.kind, fast.sectors), (FileType::Symlink, 0));
    assert_eq!(fs.read_link("data/fast").unwrap(), "/media/datastore/nav/map/x");
    assert_eq!(fs.read_link("data/slow").unwrap(), long);
    assert_eq!(fs.stat("data/slow").unwrap().sectors, 8);
    let kinds: Vec<_> = fs.read_dir("data").unwrap().into_iter().map(|e| e.kind).collect();
    let (d, f, l) = (FileType::Directory, FileType::File, FileType::Symlink);
    assert_eq!(kinds, [d, d, d, f, f, l, l].map(Some));
}

#[test]
fn large_files_go_through_double_indirect_blocks_across_groups() {
    // Two groups and a bit: the file crosses the second group's metadata.
    let mut b = builder(300 << 20);
    let len = 140 << 20;
    let content = pattern(len, 3);
    b.add_file("big", META, len as u64, &mut content.as_slice()).unwrap();
    let image = finish(b);
    let mut fs = reader(&image);
    assert!(fs.read_file("big").unwrap() == content);
    let blocks = fs.data_blocks("big").unwrap();
    // Group 1 starts with a superblock, the descriptors, two bitmaps and two inode table
    // blocks; data goes on right after them.
    let metadata = 32768..32768 + 6;
    assert!(blocks.iter().all(|b| !metadata.contains(b)));
    assert!(blocks.contains(&metadata.end));
    // 35840 data blocks, 1 + 1 + 34 indirect blocks.
    assert_eq!(fs.stat("big").unwrap().sectors, (35840 + 36) * 8);
    // The second group has a backup superblock.
    let backup = BLOCKS_PER_GROUP as usize * 4096;
    assert_eq!((get16(&image, backup + 56), get16(&image, backup + 90)), (MAGIC, 1));
    e2fsck_bytes("double-indirect", &image);
}

#[test]
fn files_over_4_gib_go_through_triple_indirect_blocks() {
    // Past what the direct, single and double indirect blocks map, and past 2^32 bytes.
    let blocks = DIRECT + POINTERS + POINTERS * POINTERS + 1500;
    let len = blocks * BLOCK_SIZE - 4000;
    assert!(len > 1 << 32);
    let mut tally = Tally::new();
    tally.add_file("big", len);
    tally.add_file("after", 10);
    let options = tally.options([1; 16], "big", 0);
    let mut b = Ext2Builder::new(Sparse::default(), options.clone(), DIR).unwrap();
    b.add_file("big", META, len, &mut Marked::new(len)).unwrap();
    b.add_file("after", META, 10, &mut [5u8; 10].as_slice()).unwrap();
    let image = b.finish().unwrap();
    assert_eq!(image.len, options.size);
    assert!(image.blocks.len() < 2000, "{} blocks stored", image.blocks.len());

    let mut fs = Ext2Reader::open(image).unwrap();
    let stat = fs.stat("big").unwrap();
    assert_eq!(stat.size, len, "the size's high 32 bits");
    // 1 + (1 + 1024) for the single and double trees, 1 + 1 + 2 for the triple.
    assert_eq!(mapped_blocks(blocks), blocks + 1030);
    assert_eq!(u64::from(stat.sectors), mapped_blocks(blocks) * 8);
    let mut check = Marked::new(len);
    assert_eq!(fs.copy_file("big", &mut check).unwrap(), len);
    assert_eq!(check.position, len);
    assert_eq!(fs.read_file("after").unwrap(), [5u8; 10]);
    let image = fs.inner;
    e2fsck("triple-indirect", |path| image.save(path));
}

#[test]
fn an_image_ending_on_a_group_boundary_is_filled_to_its_end() {
    let size = 2 * BLOCKS_PER_GROUP * BLOCK_SIZE;
    let geometry = Geometry::new(size, 64).unwrap();
    assert_eq!((geometry.groups, geometry.blocks), (2, 2 * BLOCKS_PER_GROUP));
    // All but the root's and lost+found's blocks, which `finish` writes.
    let free = geometry.blocks - metadata_total(&geometry) - 2;
    let blocks = (0..=free).rev().find(|&n| mapped_blocks(n) <= free).unwrap();
    assert_eq!(mapped_blocks(blocks), free, "the file can fill the image exactly");
    let len = blocks * BLOCK_SIZE;

    let mut image = Sparse::default();
    let mut b = Ext2Builder::new(&mut image, options(size), DIR).unwrap();
    b.add_file("fill", META, len, &mut Marked::new(len)).unwrap();
    b.finish().unwrap();
    assert_eq!(image.len, size);
    assert_eq!(get32(image.superblock(), 12), 0, "no free blocks");
    let mut fs = Ext2Reader::open(&mut image).unwrap();
    fs.copy_file("fill", &mut Marked::new(len)).unwrap();
    e2fsck("group-boundary", |path| image.save(path));

    // A block more, and the directories find the image full at its end: nothing is
    // written past it.
    let mut image = Sparse::default();
    let mut b = Ext2Builder::new(&mut image, options(size), DIR).unwrap();
    let len = len + 1;
    b.add_file("fill", META, len, &mut Marked::new(len)).unwrap();
    assert!(matches!(b.finish(), Err(Ext2Error::Full(_))));
    assert!(image.len <= size, "{} bytes written", image.len);
}

/// Adds the same tree to a builder and a tally: files of every kind of block map, long
/// names, fast and slow links, and a directory of several blocks.
fn add_tree(b: &mut Ext2Builder<impl Write + Seek>, tally: &mut Tally) {
    for dir in ["a", "a/b", "a", "many"] {
        b.add_dir(dir, DIR).unwrap();
        tally.add_dir(dir);
    }
    let sizes = [0, 1, 4096, 4097, 12 * 4096, 12 * 4096 + 1, 5 << 20];
    let mut files: Vec<_> =
        sizes.iter().enumerate().map(|(i, &len)| (format!("a/b/file-{i}"), len)).collect();
    files.extend((0..300).map(|i| (format!("many/{i:03}-{}", "n".repeat(i % 200)), 10)));
    for (path, len) in files {
        b.add_file(&path, META, len, &mut io::repeat(9).take(len)).unwrap();
        tally.add_file(&path, len);
    }
    for (path, target) in [("a/fast", "x".repeat(59)), ("a/slow", "y".repeat(60))] {
        b.add_symlink(path, META, &target).unwrap();
        tally.add_symlink(path, target.len());
    }
}

#[test]
fn a_tally_counts_what_the_builder_writes() {
    let mut tally = Tally::new();
    let options = Options { inodes_per_group: 512, ..options(64 << 20) };
    let mut b = Ext2Builder::new(Cursor::new(Vec::new()), options, DIR).unwrap();
    add_tree(&mut b, &mut tally);
    let image = finish(b);
    let geometry = Geometry::new(64 << 20, 512).unwrap();
    let used = u64::from(get32(&image, 1024 + 4) - get32(&image, 1024 + 12));
    assert_eq!(used - metadata_total(&geometry), tally.data_blocks());
    // lost+found, 3 directories, 307 files and 2 links, besides the 10 reserved inodes.
    assert_eq!(tally.inodes, 1 + 3 + 307 + 2);
    let used_inodes = get32(&image, 1024) - get32(&image, 1024 + 16);
    assert_eq!(u64::from(used_inodes), 10 + tally.inodes);

    // An image of the size the tally gives holds the tree.
    let options = tally.options([3; 16], "sized", 0);
    let mut b = Ext2Builder::new(Cursor::new(Vec::new()), options.clone(), DIR).unwrap();
    add_tree(&mut b, &mut Tally::new());
    let image = finish(b);
    assert_eq!(image.len() as u64, options.size);
    assert!(options.size < (5 << 20) + (4 << 20), "{} bytes", options.size);
    let mut fs = reader(&image);
    assert_eq!(fs.read_file("a/b/file-6").unwrap(), vec![9u8; 5 << 20]);
    assert_eq!(fs.read_link("a/slow").unwrap(), "y".repeat(60));
    assert_eq!(fs.read_dir("many").unwrap().len(), 302);
    e2fsck_bytes("tallied", &image);
}

#[test]
fn the_smallest_geometry_holds_its_data_and_inodes() {
    for (data, inodes) in
        [(0, 0), (1, 100), (32_000, 1000), (32_768, 64), (100_000, 70_000), (1 << 22, 300)]
    {
        let geometry = Geometry::smallest(data, inodes);
        assert!(geometry.blocks - metadata_total(&geometry) >= data, "{data} blocks");
        assert!(geometry.inodes() >= inodes, "{inodes} inodes");
        let reread = Geometry::new(geometry.blocks * BLOCK_SIZE, geometry.inodes_per_group);
        assert_eq!(reread.unwrap(), geometry, "{data} blocks, {inodes} inodes");
    }
    // More inodes than the groups for the data hold: more groups.
    let geometry = Geometry::smallest(10, 100_000);
    assert_eq!((geometry.groups, geometry.inodes_per_group), (4, 25_024));
}

#[test]
fn mapped_blocks_count_the_indirect_blocks() {
    assert_eq!(mapped_blocks(0), 0);
    assert_eq!(mapped_blocks(12), 12);
    assert_eq!(mapped_blocks(13), 14);
    assert_eq!(mapped_blocks(12 + 1024), 12 + 1024 + 1);
    assert_eq!(mapped_blocks(12 + 1025), 12 + 1025 + 3);
    assert_eq!(mapped_blocks(35840), 35840 + 36);
    let double_full = 12 + 1024 + 1024 * 1024;
    assert_eq!(mapped_blocks(double_full), double_full + 1 + 1 + 1024);
    assert_eq!(mapped_blocks(double_full + 1), double_full + 1 + 1026 + 3);
}

#[test]
fn counts_and_bitmaps_add_up() {
    let mut b = builder(200 << 20);
    b.add_dir("d", DIR).unwrap();
    let content = pattern(10_000, 4);
    b.add_file("d/f", META, content.len() as u64, &mut content.as_slice()).unwrap();
    let image = finish(b);
    let ones = |block: u32, bits: usize| {
        let block = &image[block as usize * 4096..][..bits / 8];
        block.iter().map(|b| b.count_ones()).sum::<u32>()
    };
    let (mut free_blocks, mut free_inodes) = (0, 0);
    let groups = get32(&image, 1024 + 4).div_ceil(32768);
    assert_eq!(groups, 2);
    for group in 0..groups as usize {
        let descriptor = 4096 + group * 32;
        let (block_bitmap, inode_bitmap) =
            (get32(&image, descriptor), get32(&image, descriptor + 4));
        let group_free = u32::from(get16(&image, descriptor + 12));
        assert_eq!(32768 - ones(block_bitmap, 32768), group_free, "group {group}");
        let inodes_free = u32::from(get16(&image, descriptor + 14));
        assert_eq!(64 - ones(inode_bitmap, 64), inodes_free, "group {group}");
        free_blocks += group_free;
        free_inodes += inodes_free;
    }
    assert_eq!(get32(&image, 1024 + 12), free_blocks);
    assert_eq!(get32(&image, 1024 + 16), free_inodes);
    assert_eq!(get32(&image, 1024), 128, "inodes");
    assert_eq!(free_inodes, 128 - 13, "10 reserved, root, lost+found, d, f");
    assert_eq!(get16(&image, 4096 + 16), 3, "directories in group 0");
    e2fsck_bytes("two-groups", &image);
}

#[test]
fn large_directories_span_blocks() {
    let mut b = Ext2Builder::new(
        Cursor::new(Vec::new()),
        Options { inodes_per_group: 512, ..options(8 << 20) },
        DIR,
    )
    .unwrap();
    let names: Vec<String> = (0..300).map(|i| format!("{i:03}-{}", "n".repeat(40))).collect();
    for name in &names {
        b.add_file(name, META, 0, &mut io::empty()).unwrap();
    }
    let image = finish(b);
    let mut fs = reader(&image);
    let listed: Vec<_> = fs.read_dir("").unwrap().into_iter().skip(3).map(|e| e.name).collect();
    assert_eq!(listed, names);
    assert!(fs.stat("").unwrap().size > 4096);
}

#[test]
fn the_reader_reports_what_is_not_there() {
    let mut b = builder(4 << 20);
    b.add_file("f", META, 3, &mut b"abc".as_slice()).unwrap();
    let image = finish(b);
    let mut fs = reader(&image);
    assert_eq!(fs.read_file("f").unwrap(), b"abc");
    assert!(matches!(fs.stat("none"), Err(Ext2Error::NotFound(_))));
    assert!(matches!(fs.stat("f/x"), Err(Ext2Error::NotFound(_))));
    let wrong = fs.read_dir("f");
    assert!(matches!(wrong, Err(Ext2Error::WrongType { expected: FileType::Directory, .. })));
    assert!(matches!(fs.read_link("f"), Err(Ext2Error::WrongType { .. })));
    assert!(matches!(fs.read_file(""), Err(Ext2Error::WrongType { .. })));
    let blank = vec![0; 8192];
    assert!(matches!(Ext2Reader::open(Cursor::new(&blank)), Err(Ext2Error::Unreadable(_))));
}

#[test]
fn indirection_levels() {
    assert_eq!(indirection(11), None);
    assert_eq!(indirection(12), Some((1, [0, 0, 0])));
    assert_eq!(indirection(12 + 1023), Some((1, [1023, 0, 0])));
    assert_eq!(indirection(12 + 1024), Some((2, [0, 0, 0])));
    assert_eq!(indirection(12 + 1024 + 1025), Some((2, [1, 1, 0])));
    let triple = 12 + 1024 + 1024 * 1024;
    assert_eq!(indirection(triple), Some((3, [0, 0, 0])));
    assert_eq!(indirection(triple + 1024 * 1024 + 2048 + 5), Some((3, [1, 2, 5])));
}

#[test]
fn sparse_superblock_groups() {
    let groups: Vec<u64> = (0..60).filter(|&g| Geometry::has_superblock(g)).collect();
    assert_eq!(groups, [0, 1, 3, 5, 7, 9, 25, 27, 49]);
}

#[test]
fn a_short_last_group_is_left_out() {
    let geometry = Geometry::new((128 << 20) + (50 << 12), 64).unwrap();
    assert_eq!((geometry.groups, geometry.blocks), (1, 32768));
    let geometry = Geometry::new((128 << 20) + (10 << 20), 64).unwrap();
    assert_eq!(geometry.groups, 2);
    assert!(matches!(Geometry::new(100 << 10, 64), Err(Ext2Error::TooSmall(_))));
}

#[test]
fn mistakes_are_reported() {
    let mut b = builder(4 << 20);
    b.add_file("f", META, 0, &mut io::empty()).unwrap();
    assert!(matches!(b.add_file("f", META, 0, &mut io::empty()), Err(Ext2Error::Exists(_))));
    assert!(matches!(b.add_dir("f", DIR), Err(Ext2Error::Exists(_))));
    assert!(matches!(b.add_dir("none/x", DIR), Err(Ext2Error::NoParent(_))));
    assert!(matches!(b.add_dir("f/x", DIR), Err(Ext2Error::NoParent(_))));
    for path in ["/abs", "a/../b", "a//b", "a/"] {
        assert!(matches!(b.add_dir(path, DIR), Err(Ext2Error::InvalidPath(_))), "{path}");
    }
    let short = b.add_file("short", META, 10_000, &mut [0u8; 100].as_slice());
    assert!(matches!(short, Err(Ext2Error::ShortData { read: 0, size: 10_000, .. })));
    let huge = b.add_file("huge", META, 8 << 20, &mut io::repeat(1));
    assert!(matches!(huge, Err(Ext2Error::Full(_))), "{huge:?}");
}

#[test]
fn inodes_run_out() {
    let mut b = builder(4 << 20);
    // 64 inodes: 10 reserved (the root among them) and lost+found.
    for i in 0..53 {
        b.add_file(&format!("f{i}"), META, 0, &mut io::empty()).unwrap();
    }
    let last = b.add_file("one-more", META, 0, &mut io::empty());
    assert!(matches!(last, Err(Ext2Error::NoInodes(_))));
}

#[test]
fn directories_added_again_take_the_new_metadata() {
    let mut b = builder(4 << 20);
    b.add_dir("d", DIR).unwrap();
    let again = Metadata { mode: 0o700, ..DIR };
    b.add_dir("d", again).unwrap();
    let image = finish(b);
    let mut fs = reader(&image);
    assert_eq!(fs.stat("d").unwrap().meta, again);
    assert_eq!(fs.read_dir("").unwrap().len(), 4);
}

#[test]
fn tells_an_ext_filesystem_by_its_superblock() {
    let image = finish(builder(4 << 20));
    assert!(is_superblock(&image[..SUPERBLOCK_END]));
    assert!(!is_superblock(&image[..SUPERBLOCK_END - 967]), "too short to tell");
    assert!(!is_superblock(&[0; SUPERBLOCK_END]));
}

#[test]
fn streaming_ext2_file_matches_read_file_across_indirect_blocks() {
    let mut b = builder(4 << 20);
    let data: Vec<u8> =
        (0..(BLOCK_SIZE as usize * 15 + 123)).map(|i| (i * 31 % 251) as u8).collect();
    b.add_dir("files", DIR).unwrap();
    b.add_file("files/blob.bin", META, data.len() as u64, &mut data.as_slice()).unwrap();
    let image = finish(b);
    let mut reader = Ext2Reader::open(Cursor::new(image)).unwrap();
    assert!(reader.open_file("files").is_err());
    assert!(reader.open_file("files/missing").is_err());
    let mut file = reader.open_file("files/blob.bin").unwrap();
    let mut streamed = Vec::new();
    let mut chunk = [0u8; 777];
    loop {
        let n = file.read(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        streamed.extend_from_slice(&chunk[..n]);
    }
    assert_eq!(streamed, data);
}

#[test]
fn ext2_reader_rejects_inode_size_exceeding_filesystem_blocks() {
    let mut b = builder(4 << 20);
    b.add_file("huge.bin", META, 4, &mut [1u8, 2, 3, 4].as_slice()).unwrap();
    let mut image = finish(b);
    let stat = reader(&image).stat("huge.bin").unwrap();
    // Corrupt the inode's upper 32-bit size word (offset 108) to claim >4 GiB on a 4 MiB image.
    let group_desc_table = BLOCK_SIZE as usize;
    let inode_table_block =
        u32::from_le_bytes(image[group_desc_table + 8..group_desc_table + 12].try_into().unwrap())
            as usize;
    let inode_off = inode_table_block * BLOCK_SIZE as usize + (stat.inode as usize - 1) * 128;
    image[inode_off + 108..inode_off + 112].copy_from_slice(&1u32.to_le_bytes());

    let mut fs = reader(&image);
    assert!(matches!(fs.open_file("huge.bin"), Err(Ext2Error::Unreadable(_))));
}
