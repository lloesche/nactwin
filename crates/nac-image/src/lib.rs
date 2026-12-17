//! The emulated Continental NAC head unit's filesystems, described in code.
//!
//! - [`accounts`]: the firmware's users and groups, so generated entries carry the right ids.
//! - [`layout`]: filesystem trees with symbolic ownership, resolved to numeric ids.
//! - [`materialize`]: layouts applied idempotently onto a live directory tree.
//! - [`partitions`]: the head unit's writable partitions and their initial contents.
//! - [`emulation`]: the emulator's changes to the firmware's root filesystem.
//! - `archive` (feature `tar`, on by default): layouts as tar archives.

pub mod accounts;
#[cfg(feature = "tar")]
pub mod archive;
pub mod emulation;
pub mod layout;
pub mod materialize;
pub mod partitions;

pub use accounts::Accounts;
pub use layout::{Attr, Layout};
pub use partitions::Partition;
