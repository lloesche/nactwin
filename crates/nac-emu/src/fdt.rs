//! A flattened device tree (FDT, "DTB") reader and writer.
//!
//! Just what the bootloader stand-in needs: takes a board's tree, adds the unit's root `model`
//! and `compatible` properties and the bootloader's `/chosen` properties (see
//! [`nac_image::bootloader`]), and writes it without any unused space.

const MAGIC: u32 = 0xd00d_feed;
const HEADER_SIZE: usize = 40;
const VERSION: u32 = 17;
const LAST_COMPATIBLE_VERSION: u32 = 16;

const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;

/// How deep nodes may nest in a blob, the root being the first level.
const MAX_DEPTH: usize = 64;

/// A device tree node: its properties in order, and its children.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Node {
    pub name: String,
    pub properties: Vec<(String, Vec<u8>)>,
    pub children: Vec<Node>,
}

impl Node {
    /// Sets property `name` to `value`, replacing one of that name.
    pub fn set_property(&mut self, name: &str, value: Vec<u8>) {
        match self.properties.iter_mut().find(|(known, _)| known == name) {
            Some((_, old)) => *old = value,
            None => self.properties.push((name.to_owned(), value)),
        }
    }

    /// Sets property `name` to a NUL-separated string list (a single NUL-terminated string for
    /// one element), replacing one of that name.
    pub fn set_strings(&mut self, name: &str, values: &[&str]) {
        let bytes =
            values.iter().flat_map(|value| value.as_bytes().iter().copied().chain([0])).collect();
        self.set_property(name, bytes);
    }

    /// The child called `name`, added without properties if there is none.
    pub fn child_or_new(&mut self, name: &str) -> &mut Node {
        let at = self.children.iter().position(|child| child.name == name).unwrap_or_else(|| {
            self.children.push(Node { name: name.to_owned(), ..Node::default() });
            self.children.len() - 1
        });
        &mut self.children[at]
    }

    /// The descendant at `path` (`/chosen`, `/soc/uart`), if there is one.
    #[cfg(test)]
    pub fn find_mut(&mut self, path: &str) -> Option<&mut Node> {
        path.split('/')
            .filter(|part| !part.is_empty())
            .try_fold(self, |node, part| node.children.iter_mut().find(|child| child.name == part))
    }

    #[cfg(test)]
    pub fn property(&self, name: &str) -> Option<&[u8]> {
        self.properties.iter().find(|(known, _)| known == name).map(|(_, value)| value.as_slice())
    }
}

/// Why a blob isn't a device tree this parser reads.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a device tree blob: {0}")]
pub struct Malformed(&'static str);

/// A device tree rooted at [`Self::root`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceTree {
    /// Memory the kernel must leave alone, as (address, size).
    pub reservations: Vec<(u64, u64)>,
    /// The hardware id of the CPU that boots.
    pub boot_cpu: u32,
    pub root: Node,
}

impl DeviceTree {
    /// Creates a device tree from its root node, without memory reservations.
    pub fn new(root: Node) -> Self {
        Self { reservations: Vec::new(), boot_cpu: 0, root }
    }

    /// Reads a blob, whatever unused space it has.
    pub fn parse(blob: &[u8]) -> Result<Self, Malformed> {
        let word = |offset: usize| -> Result<u32, Malformed> {
            blob.get(offset..offset + 4)
                .map(|bytes| u32::from_be_bytes(bytes.try_into().expect("four bytes")))
                .ok_or(Malformed("truncated"))
        };
        if blob.len() < HEADER_SIZE || word(0)? != MAGIC {
            return Err(Malformed("no magic"));
        }
        let field = |index: usize| word(4 * index).map(|value| value as usize);
        let (total, structs, strings, reservations) = (field(1)?, field(2)?, field(3)?, field(4)?);
        if total > blob.len() {
            return Err(Malformed("truncated"));
        }
        // Readable as version 17 (what this module writes) if it says it is compatible with it.
        if field(6)? > VERSION as usize {
            return Err(Malformed("unsupported version"));
        }
        let strings_end = strings.checked_add(field(8)?).ok_or(Malformed("strings size"))?;
        let strings = blob.get(strings..strings_end).ok_or(Malformed("strings block"))?;

        let mut reserved = Vec::new();
        for offset in (reservations..).step_by(16) {
            let pair =
                |at| Ok::<_, Malformed>(u64::from(word(at)?) << 32 | u64::from(word(at + 4)?));
            let (address, size) = (pair(offset)?, pair(offset + 8)?);
            if (address, size) == (0, 0) {
                break;
            }
            reserved.push((address, size));
        }

        let mut reader = Structure { blob, strings, offset: structs };
        let root = match reader.token()? {
            BEGIN_NODE => reader.node(1)?,
            _ => return Err(Malformed("no root node")),
        };
        match reader.token()? {
            END => {}
            _ => return Err(Malformed("data after the root node")),
        }
        Ok(Self { reservations: reserved, boot_cpu: word(28)?, root })
    }

    /// The blob, version 17.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut strings = Strings::default();
        let mut structure = Vec::new();
        write_node(&self.root, &mut structure, &mut strings);
        put(&mut structure, END);

        // A (0, 0) entry ends the memory reservation block.
        let mut reservations = Vec::new();
        for &(address, size) in self.reservations.iter().chain([&(0, 0)]) {
            reservations.extend(address.to_be_bytes());
            reservations.extend(size.to_be_bytes());
        }
        let reservations_at = HEADER_SIZE.next_multiple_of(8);
        let structure_at = reservations_at + reservations.len();
        let strings_at = structure_at + structure.len();
        let total = strings_at + strings.bytes.len();

        let mut blob = Vec::with_capacity(total);
        for value in [
            MAGIC,
            total as u32,
            structure_at as u32,
            strings_at as u32,
            reservations_at as u32,
            VERSION,
            LAST_COMPATIBLE_VERSION,
            self.boot_cpu,
            strings.bytes.len() as u32,
            structure.len() as u32,
        ] {
            put(&mut blob, value);
        }
        blob.resize(reservations_at, 0);
        blob.extend(reservations);
        blob.extend(structure);
        blob.extend(strings.bytes);
        blob
    }
}

/// Reads the structure block.
struct Structure<'a> {
    blob: &'a [u8],
    strings: &'a [u8],
    offset: usize,
}

impl Structure<'_> {
    fn word(&mut self) -> Result<u32, Malformed> {
        let bytes = self.blob.get(self.offset..self.offset + 4).ok_or(Malformed("truncated"))?;
        self.offset += 4;
        Ok(u32::from_be_bytes(bytes.try_into().expect("four bytes")))
    }

    /// The next token other than a NOP.
    fn token(&mut self) -> Result<u32, Malformed> {
        loop {
            match self.word()? {
                NOP => {}
                token => return Ok(token),
            }
        }
    }

    /// `len` bytes, and the padding to the next word.
    fn bytes(&mut self, len: usize) -> Result<&[u8], Malformed> {
        let bytes = self.blob.get(self.offset..self.offset + len).ok_or(Malformed("truncated"))?;
        self.offset = (self.offset + len).next_multiple_of(4);
        Ok(bytes)
    }

    /// A node at `depth`, after its BEGIN_NODE token.
    fn node(&mut self, depth: usize) -> Result<Node, Malformed> {
        if depth > MAX_DEPTH {
            return Err(Malformed("nested too deeply"));
        }
        let rest = self.blob.get(self.offset..).ok_or(Malformed("truncated"))?;
        let len = rest.iter().position(|&byte| byte == 0).ok_or(Malformed("node name"))?;
        let name = String::from_utf8_lossy(self.bytes(len + 1)?.split_last().expect("NUL").1);
        let mut node = Node { name: name.into_owned(), ..Node::default() };
        loop {
            match self.token()? {
                PROP => {
                    let len = self.word()? as usize;
                    let name = string_at(self.strings, self.word()? as usize)?;
                    let value = self.bytes(len)?.to_vec();
                    node.properties.push((name, value));
                }
                BEGIN_NODE => node.children.push(self.node(depth + 1)?),
                END_NODE => return Ok(node),
                _ => return Err(Malformed("unknown token")),
            }
        }
    }
}

fn string_at(strings: &[u8], offset: usize) -> Result<String, Malformed> {
    let rest = strings.get(offset..).ok_or(Malformed("property name"))?;
    let len = rest.iter().position(|&byte| byte == 0).ok_or(Malformed("property name"))?;
    Ok(String::from_utf8_lossy(&rest[..len]).into_owned())
}

/// The strings block being built, each name once.
#[derive(Default)]
struct Strings {
    bytes: Vec<u8>,
    offsets: Vec<(String, u32)>,
}

impl Strings {
    fn offset(&mut self, name: &str) -> u32 {
        if let Some(&(_, offset)) = self.offsets.iter().find(|(known, _)| known == name) {
            return offset;
        }
        let offset = self.bytes.len() as u32;
        self.bytes.extend(name.as_bytes());
        self.bytes.push(0);
        self.offsets.push((name.to_owned(), offset));
        offset
    }
}

fn put(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_be_bytes());
}

fn put_padded(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend(bytes);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn write_node(node: &Node, out: &mut Vec<u8>, strings: &mut Strings) {
    put(out, BEGIN_NODE);
    let mut name = node.name.as_bytes().to_vec();
    name.push(0);
    put_padded(out, &name);
    for (name, value) in &node.properties {
        put(out, PROP);
        put(out, value.len() as u32);
        put(out, strings.offset(name));
        put_padded(out, value);
    }
    for child in &node.children {
        write_node(child, out, strings);
    }
    put(out, END_NODE);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> DeviceTree {
        let leaf = |name: &str| Node { name: name.into(), ..Node::default() };
        DeviceTree::new(Node {
            name: String::new(),
            properties: vec![
                ("#address-cells".into(), vec![0, 0, 0, 1]),
                ("compatible".into(), b"vendor,board\0".to_vec()),
            ],
            children: vec![
                Node {
                    name: "chosen".into(),
                    properties: vec![("bootargs".into(), b"console=ttyS0\0".to_vec())],
                    children: vec![],
                },
                Node { name: "soc".into(), children: vec![leaf("uart@3f8")], ..leaf("") },
            ],
        })
    }

    #[test]
    fn a_tree_reads_back_as_written() {
        let tree = tree();
        let blob = tree.to_bytes();
        assert_eq!(&blob[..4], &MAGIC.to_be_bytes());
        assert_eq!(blob.len(), u32::from_be_bytes(blob[4..8].try_into().unwrap()) as usize);
        assert_eq!(DeviceTree::parse(&blob), Ok(tree));
    }

    #[test]
    fn a_padded_blob_is_written_back_compact_with_everything_in_it() {
        let phandle = |value: u32| value.to_be_bytes().to_vec();
        let mut tree = tree();
        tree.reservations = vec![(0x4000_0000, 0x1000), (0x1_0000_0000, 0x20_0000)];
        tree.boot_cpu = 2;
        tree.root.set_property("interrupt-parent", phandle(0x8002));
        tree.root.child_or_new("intc@8000000").set_property("phandle", phandle(0x8002));
        let compact = tree.to_bytes();

        // QEMU dumps a tree in a buffer of 1 MiB and gives that as the blob's size.
        let mut padded = compact.clone();
        padded.resize(1 << 20, 0);
        padded[4..8].copy_from_slice(&(1u32 << 20).to_be_bytes());
        let read = DeviceTree::parse(&padded).unwrap();
        assert_eq!(read, tree);
        assert_eq!(read.to_bytes(), compact);
    }

    #[test]
    fn a_missing_child_is_added_and_an_existing_one_kept() {
        let mut root = tree().root;
        assert!(root.child_or_new("chosen").property("bootargs").is_some());
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.child_or_new("firmware").name, "firmware");
        assert_eq!(root.children.len(), 3);
    }

    #[test]
    fn properties_are_added_and_replaced_by_path() {
        let mut tree = DeviceTree::parse(&tree().to_bytes()).unwrap();
        let chosen = tree.root.find_mut("/chosen").unwrap();
        chosen.set_property("secure-boot_info", b"HAB\0".to_vec());
        chosen.set_property("bootargs", b"root=ubi0_51\0".to_vec());
        assert!(tree.root.find_mut("/soc/uart@3f8").is_some());
        assert!(tree.root.find_mut("/nothing").is_none());

        let tree = DeviceTree::parse(&tree.to_bytes()).unwrap();
        let chosen = &tree.root.children[0];
        assert_eq!(chosen.property("secure-boot_info"), Some(&b"HAB\0"[..]));
        assert_eq!(chosen.property("bootargs"), Some(&b"root=ubi0_51\0"[..]));
        assert_eq!(chosen.properties.len(), 2);
    }

    #[test]
    fn string_properties_encode_as_nul_separated_lists() {
        let mut tree = tree();
        tree.root.set_strings("model", &["example board"]);
        tree.root.set_strings("compatible", &["vendor,board", "vendor,soc"]);
        let parsed = DeviceTree::parse(&tree.to_bytes()).unwrap();
        assert_eq!(parsed.root.property("model"), Some(&b"example board\0"[..]));
        assert_eq!(parsed.root.property("compatible"), Some(&b"vendor,board\0vendor,soc\0"[..]));
    }

    #[test]
    fn a_tree_nested_too_deeply_is_refused() {
        let nested = |depth| {
            let node = (1..depth).fold(Node::default(), |inner, _| Node {
                children: vec![inner],
                ..Node::default()
            });
            DeviceTree::new(node)
        };
        let deepest = nested(MAX_DEPTH);
        assert_eq!(DeviceTree::parse(&deepest.to_bytes()), Ok(deepest));
        let deeper = DeviceTree::parse(&nested(MAX_DEPTH + 1).to_bytes());
        assert_eq!(deeper, Err(Malformed("nested too deeply")));
    }

    #[test]
    fn what_isnt_a_tree_is_refused() {
        assert!(DeviceTree::parse(b"not a tree").is_err());
        let mut blob = tree().to_bytes();
        blob.truncate(blob.len() - 8);
        assert!(DeviceTree::parse(&blob).is_err(), "truncated");
    }
}
