//! What `nac-coding` on the PC and `nac-coding-agent` on the unit share.
//!
//! - [`zones`]: the parts of the car's coding that can be read and written, as the firmware's
//!   coding service numbers them.
//! - [`Unit`]: what can be asked of a unit. The agent implements it with the unit's own services,
//!   [`Client`] by asking an agent over a byte stream, and tests with a unit in memory.
//! - [`serve`] and [`Client`]: the two ends of that byte stream.

mod client;
mod frame;
mod server;
mod unit;
pub mod zones;

pub use client::Client;
pub use server::serve;
pub use unit::{Error, Info, Unit, ZoneChange, Zones};

/// The only firmware whose coding service is known. Another version may number the service's
/// functions differently, and a write would then change some other part of the coding.
pub const SUPPORTED_FIRMWARE: &str = "21.08.90.52";

/// The size of the flash partition with the unit's persistent state, `/dev/mtd0`, without its
/// out-of-band bytes.
pub const FLASH_LEN: u64 = 24 << 20;

/// `bytes` as hex digits, two for each.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
