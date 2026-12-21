//! The emulated Continental NAC head unit's filesystems, described in code, and the contract
//! between the host that starts the emulator and the guest's init.
//!
//! - [`boot`]: what the host hands the guest at boot (disk serials, payload folder).
//! - [`bootloader`]: the unit's bootloader as the firmware sees it: boot modes and the kernel
//!   parameters it appends.
//! - [`flash`]: the flash geometry UBI and UBIFS see, and the state UBI left the NAND in.
//! - [`nand`]: the emulated NAND chip and the disk image that holds it.
//! - [`emmc`]: the emulated eMMC's partition table and what each partition holds.
//! - [`update`]: the firmware update: the update system and when the emulated unit boots it.
//! - [`medium`]: the update medium: the update's steps the update system runs, with their files.
//! - [`volumes`]: the UBI volumes on the emulated NAND: the root filesystems and the rest.
//! - [`maps`]: the navigation's map data, an image of its folder mounted over the datastore's.
//! - [`ext2`]: ext2 filesystem images, built in one pass on any host.
//! - [`stamp`]: a cheap identity of a disk image, and the versioned names of derived files.
//! - [`accounts`]: the firmware's users and groups, so generated entries carry the right ids.
//! - [`layout`]: filesystem trees with symbolic ownership, resolved to numeric ids.
//! - [`materialize`]: layouts applied idempotently onto a live directory tree.
//! - [`manifest`]: what layouts installed into a tree, so what they stop declaring is taken back.
//! - [`partitions`]: the head unit's writable partitions and their initial contents.
//! - [`emulation`]: the emulator's changes to the firmware's root filesystem.
//! - [`factory`]: what the factory gives a new unit: its hardware info on the NAND.
//! - [`firewall`]: the unit's static IPv4 and IPv6 firewall rules under `/var/oip`.
//! - `theme`: host-side extraction of UI theme defining colours from the update medium (feature
//!   `themes`).
//!
//! Everything here is pure logic, tested on the host; the guest's init (`nac-init`) does the
//! I/O.

pub mod accounts;
pub mod boot;
pub mod bootloader;
pub mod emmc;
pub mod emulation;
pub mod ext2;
pub mod factory;
pub mod firewall;
pub mod flash;
pub mod layout;
pub mod manifest;
pub mod maps;
pub mod materialize;
pub mod medium;
pub mod nand;
pub mod partitions;
pub mod stamp;
#[cfg(feature = "themes")]
pub mod theme;
pub mod update;
pub mod volumes;

pub use accounts::Accounts;
pub use layout::{Attr, Layout};
pub use partitions::Partition;
