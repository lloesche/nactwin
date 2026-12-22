//! The chip in software: the user's own [`Identity`] behind the chip's registers
//! ([`SoftwareChip`]).

mod chip;
mod identity;
#[cfg(feature = "testing")]
pub mod testing;

pub use chip::SoftwareChip;
pub use identity::{Certificate, Identity, IdentityError, IdentityFile, PrivateKey};
