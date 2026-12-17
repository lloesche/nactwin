//! Disk-image building blocks for emulating the Continental NAC head unit.
//!
//! - [`accounts`]: the firmware's users and groups, so images carry the right numeric ids.
//! - [`layout`]: filesystem trees described in code and rendered as tar archives.
//! - [`partitions`]: the head unit's writable partitions and their initial contents.

pub mod accounts;
pub mod layout;
pub mod partitions;

pub use accounts::Accounts;
pub use layout::{Attr, Layout};
pub use partitions::Partition;
