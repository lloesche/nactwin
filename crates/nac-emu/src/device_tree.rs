//! The machine's device tree, as the unit's bootloader hands it to the kernel.
//!
//! [`boot_tree`] completes the board's own tree ([`Board::device_tree`]) with the unit's root
//! `model` and `compatible` properties ([`bootloader::BOARD_MODEL`],
//! [`bootloader::BOARD_COMPATIBLE`]) and the bootloader's `/chosen` properties
//! ([`Boot::chosen`]); QEMU passes it to the kernel via `-dtb`.
//!
//! [`Board::device_tree`]: crate::board::Board::device_tree

use nac_image::bootloader::{self, Boot};

use crate::fdt::DeviceTree;

/// The tree a start that boots `boot` hands to the kernel, made from its board's own, `base`.
pub(crate) fn boot_tree(mut base: DeviceTree, boot: Boot) -> Vec<u8> {
    base.root.set_strings("model", &[bootloader::BOARD_MODEL]);
    base.root.set_strings("compatible", bootloader::BOARD_COMPATIBLE);
    let chosen = base.root.child_or_new("chosen");
    for (name, value) in boot.chosen() {
        chosen.set_property(name, value);
    }
    base.to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Board;

    #[test]
    fn the_boot_tree_carries_the_units_identity_and_chosen_properties() {
        let blob = boot_tree(Board::X86_64.device_tree(), Boot::default());
        let mut tree = DeviceTree::parse(&blob).unwrap();
        assert_eq!(tree.root.property("#address-cells"), Some(&[0, 0, 0, 1][..]));
        assert_eq!(tree.root.property("#size-cells"), Some(&[0, 0, 0, 1][..]));
        assert_eq!(tree.root.property("model"), Some(&b"Continental NAC CN/EU Quad Variant\0"[..]));
        assert_eq!(
            tree.root.property("compatible"),
            Some(&b"fsl,imx6q-wave2\0fsl,imx6q-ovip\0fsl,imx6q\0"[..])
        );
        let chosen = tree.root.find_mut("/chosen").unwrap();
        let info = chosen.property("secure-boot_info").unwrap();
        assert!(info.starts_with(b"HAB_EVT_CFGSTS:cc99\n"));
    }
}
