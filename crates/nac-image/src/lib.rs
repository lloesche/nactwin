//! The emulated Continental NAC head unit's filesystems, described in code, and the contract
//! between the host that starts the emulator and the guest's init.
//!
//! - [`boot`]: what the host hands the guest at boot (disk serials, payload folder).
//! - [`bootloader`]: the unit's bootloader as the firmware sees it: boot modes and the kernel
//!   parameters it appends.
//! - [`flash`]: the flash geometry UBI and UBIFS see, and the state UBI left the NAND in.
//! - [`nand`]: the emulated NAND chip and the disk image that holds it.
//! - [`emmc`]: the emulated eMMC's partition table and what each partition holds.
//! - [`datastore`]: the update's tarballs installed onto the eMMC, and the seed that carries them.
//! - [`stamp`]: a cheap identity of a disk image (the root filesystem, the datastore seed).
//! - [`accounts`]: the firmware's users and groups, so generated entries carry the right ids.
//! - [`layout`]: filesystem trees with symbolic ownership, resolved to numeric ids.
//! - [`materialize`]: layouts applied idempotently onto a live directory tree.
//! - [`manifest`]: what layouts installed into a tree, so what they stop declaring is taken back.
//! - [`partitions`]: the head unit's writable partitions and their initial contents.
//! - [`emulation`]: the emulator's changes to the firmware's root filesystem.
//! - [`factory`]: what the factory gives a new unit: its hardware info on the NAND.
//!
//! Everything here is pure logic, tested on the host; the guest's init (`nac-init`) does the
//! I/O.

pub mod accounts;
pub mod boot;
pub mod bootloader;
pub mod datastore;
pub mod emmc;
pub mod emulation;
pub mod factory;
pub mod flash;
pub mod layout;
pub mod manifest;
pub mod materialize;
pub mod nand;
pub mod partitions;
pub mod stamp;

pub use accounts::Accounts;
pub use layout::{Attr, Layout};
pub use partitions::Partition;
