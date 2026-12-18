//! Emulated I2C devices of the head unit.
//!
//! The guest kernel's `nac-i2c` driver (`emu/kernel/nac-i2c.patch`) gives the emulated machine the
//! unit's I2C buses; the devices on a bus live in a program that opens the bus's device host,
//! `/dev/nac-i2c-<bus>`, reads each transfer the firmware makes as a [`Transfer`] record and
//! writes back an [`Answer`]. [`Bus`] does the answering: it hands each message to the
//! [`Device`] at its address, and a transfer to an address nobody has is not acknowledged, as
//! on a real bus.

mod bus;
mod record;

pub use bus::{Bus, Device, Nack};
pub use record::{Answer, Message, RecordError, Transfer};

/// The most a record carries, either way (the kernel driver's limit).
pub const MAX_RECORD: usize = 4 * 8192;
