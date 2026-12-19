//! The machine's device tree, as the unit's bootloader hands it to the kernel.
//!
//! QEMU's `q35` machine boots its hardware through ACPI and needs no dumped board tree:
//! [`boot_tree`] builds the minimal tree directly — root `#address-cells` and `#size-cells` (1,
//! for driver overlays such as `nac-nand`), the unit's root `model` and `compatible` properties
//! ([`bootloader::BOARD_MODEL`], [`bootloader::BOARD_COMPATIBLE`]), and the bootloader's
//! `/chosen` properties ([`Boot::chosen`]) — and QEMU passes it to the x86-64 kernel via `-dtb`
//! (`SETUP_DTB`).

use nac_image::bootloader::{self, Boot};

use crate::fdt::{DeviceTree, Node};

/// Builds the x86-64 user-mode VM's boot device tree carrying the unit's root identity (`model`
/// and `compatible`) and the bootloader's `/chosen` properties.
pub(crate) fn boot_tree(boot: Boot) -> Vec<u8> {
    let mut chosen = Node { name: "chosen".into(), ..Node::default() };
    for (name, value) in boot.chosen() {
        chosen.set_property(name, value);
    }
    let mut root = Node {
        name: String::new(),
        properties: vec![
            ("#address-cells".into(), 1u32.to_be_bytes().to_vec()),
            ("#size-cells".into(), 1u32.to_be_bytes().to_vec()),
        ],
        children: vec![chosen],
    };
    root.set_strings("model", &[bootloader::BOARD_MODEL]);
    root.set_strings("compatible", bootloader::BOARD_COMPATIBLE);
    DeviceTree { reservations: Vec::new(), boot_cpu: 0, root }.to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_boot_tree_carries_the_units_identity_and_chosen_properties() {
        let mut tree = DeviceTree::parse(&boot_tree(Boot::default())).unwrap();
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
