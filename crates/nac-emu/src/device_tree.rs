//! The machine's device tree, as the unit's bootloader hands it to the kernel.
//!
//! QEMU makes the `virt` board's device tree itself. The host, which plays the unit's bootloader,
//! has QEMU write the board's tree for this configuration (`-machine dumpdtb`, a run that makes
//! the board and exits), sets the unit's root `model` and `compatible` properties
//! ([`bootloader::BOARD_MODEL`], [`bootloader::BOARD_COMPATIBLE`]) and the bootloader's `/chosen`
//! properties ([`Boot::chosen`]), and boots with the result (`-dtb`). QEMU sets `/chosen`'s boot
//! arguments and initramfs again when it loads a given tree, so the two runs agree on everything
//! the board args decide.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Stdio;

use nac_image::bootloader::{self, Boot};

use crate::fdt::DeviceTree;

/// The board's tree with the unit's root identity (`model` and `compatible`) and the bootloader's
/// `/chosen` properties: the tree the machine boots with.
pub(crate) fn prepare(board: &[u8], boot: Boot) -> Result<Vec<u8>, String> {
    let mut tree = DeviceTree::parse(board).map_err(|err| err.to_string())?;
    // Our kernel's `nac-machine` descriptor matches `fsl,imx6q` solely for `/proc/cpuinfo`'s
    // `Hardware` line, with no board callbacks; QEMU's `virt` devices bind on their own nodes.
    tree.root.set_strings("model", &[bootloader::BOARD_MODEL]);
    tree.root.set_strings("compatible", bootloader::BOARD_COMPATIBLE);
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
    fn the_prepared_tree_carries_the_units_identity_and_chosen_properties() {
        let board = DeviceTree {
            reservations: vec![],
            boot_cpu: 0,
            root: Node {
                name: String::new(),
                properties: vec![
                    ("#address-cells".into(), vec![0, 0, 0, 2]),
                    ("model".into(), b"linux,dummy-virt\0".to_vec()),
                    ("compatible".into(), b"linux,dummy-virt\0".to_vec()),
                ],
                children: vec![
                    Node {
                        name: "chosen".into(),
                        properties: vec![("bootargs".into(), b"console=ttyAMA0\0".to_vec())],
                        children: vec![],
                    },
                    Node {
                        name: "psci".into(),
                        properties: vec![("compatible".into(), b"arm,psci-1.0\0".to_vec())],
                        children: vec![],
                    },
                ],
            },
        };
        let tree = prepare(&board.to_bytes(), Boot::default()).unwrap();
        let mut tree = DeviceTree::parse(&tree).unwrap();
        assert_eq!(tree.root.property("model"), Some(&b"Continental NAC CN/EU Quad Variant\0"[..]));
        assert_eq!(
            tree.root.property("compatible"),
            Some(&b"fsl,imx6q-wave2\0fsl,imx6q-ovip\0fsl,imx6q\0"[..])
        );
        assert_eq!(tree.root.property("#address-cells"), Some(&[0, 0, 0, 2][..]));
        assert_eq!(tree.root.properties.len(), 3, "model and compatible replaced in place");
        assert_eq!(
            tree.root.find_mut("/psci").unwrap().property("compatible"),
            Some(&b"arm,psci-1.0\0"[..])
        );
        let chosen = tree.root.find_mut("/chosen").unwrap();
        assert_eq!(chosen.property("bootargs"), Some(&b"console=ttyAMA0\0"[..]));
        let info = chosen.property("secure-boot_info").unwrap();
        assert!(info.starts_with(b"HAB_EVT_CFGSTS:cc99\n"));
    }

    #[test]
    fn a_board_tree_without_chosen_or_with_malformed_bytes_is_refused() {
        let bare = DeviceTree { reservations: vec![], boot_cpu: 0, root: Node::default() };
        assert!(prepare(&bare.to_bytes(), Boot::default()).is_err());
        assert!(prepare(b"not a device tree", Boot::default()).is_err());
    }
}
