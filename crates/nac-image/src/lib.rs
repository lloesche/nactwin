//! The emulated Continental NAC head unit's filesystems, described in code, and the contract
//! between the host that starts the emulator and the guest's init.
//!
//! - [`boot`]: what the host hands the guest at boot (disk serials, payload folder).
//! - [`flash`]: the emulated NAND's flash geometry and the state UBI left it in.
//! - [`stamp`]: a cheap identity of the root filesystem image.
//! - [`accounts`]: the firmware's users and groups, so generated entries carry the right ids.
//! - [`layout`]: filesystem trees with symbolic ownership, resolved to numeric ids.
//! - [`materialize`]: layouts applied idempotently onto a live directory tree.
//! - [`partitions`]: the head unit's writable partitions and their initial contents.
//! - [`emulation`]: the emulator's changes to the firmware's root filesystem.
//!
//! Everything here is pure logic, tested on the host; the guest's init (`nac-init`) does the
//! I/O.

pub mod accounts;
pub mod boot;
pub mod emulation;
pub mod flash;
pub mod layout;
pub mod materialize;
pub mod partitions;
pub mod stamp;

pub use accounts::Accounts;
pub use layout::{Attr, Layout};
pub use partitions::Partition;
