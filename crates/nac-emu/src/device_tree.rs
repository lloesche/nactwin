//! The machine's device tree, as the unit's bootloader hands it to the kernel.
//!
//! QEMU makes the `virt` board's device tree itself. The unit's bootloader adds properties to
//! the kernel's `/chosen` that the firmware reads ([`Boot::chosen`]); the host, which plays the
//! bootloader, does the same: it has QEMU write the board's tree for this configuration
//! (`-machine dumpdtb`, a run that makes the board and exits), adds the properties, and boots
//! with the result (`-dtb`). QEMU sets `/chosen`'s boot arguments and initramfs again when it
//! loads a given tree, so the two runs agree on everything the board args decide.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Stdio;

use nac_image::bootloader::Boot;

use crate::fdt::DeviceTree;

/// The board's tree with the bootloader's `/chosen` properties: the tree the machine boots
/// with.
pub(crate) fn add_chosen(board: &[u8], boot: Boot) -> Result<Vec<u8>, String> {
    let mut tree = DeviceTree::parse(board).map_err(|err| err.to_string())?;
    let chosen = tree.root.find_mut("/chosen").ok_or("the board's device tree has no /chosen")?;
    for (name, value) in boot.chosen() {
        chosen.set_property(name, value);
    }
    Ok(tree.to_bytes())
}

/// Runs the dump (`command`, made from [`crate::machine::device_tree_dump_args`]) and reads
/// the tree it wrote to `dump`.
pub(crate) fn dump(mut command: std::process::Command, dump: &Path) -> io::Result<Vec<u8>> {
    let _ = fs::remove_file(dump);
    let output = command.stdin(Stdio::null()).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "QEMU couldn't write the board's device tree ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    fs::read(dump)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fdt::Node;

    #[test]
    fn the_bootloaders_properties_join_the_boards_chosen() {
        let board = DeviceTree {
            reservations: vec![],
            boot_cpu: 0,
            root: Node {
                children: vec![Node { name: "chosen".into(), ..Node::default() }],
                ..Node::default()
            },
        };
        let tree = add_chosen(&board.to_bytes(), Boot::default()).unwrap();
        let mut tree = DeviceTree::parse(&tree).unwrap();
        let chosen = tree.root.find_mut("/chosen").unwrap();
        let info = chosen.property("secure-boot_info").unwrap();
        assert!(info.starts_with(b"HAB_EVT_CFGSTS:cc99\n"));

        let bare = DeviceTree { root: Node::default(), ..board };
        assert!(add_chosen(&bare.to_bytes(), Boot::default()).is_err());
    }
}
