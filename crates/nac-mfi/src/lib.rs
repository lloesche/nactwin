//! The head unit's Apple authentication coprocessor, which the firmware needs for CarPlay: the
//! phone asks the unit for a certificate and for a signature with its key, and the chip holds
//! both (see `docs/carplay-chip.md`).
//!
//! - [`board`]: where the chip sits on the unit's board.
//! - [`link`]: what the guest and the host tell each other. The guest's daemon `nac-mfid` answers
//!   for the chip on the I2C bus and passes every access on to the host.
//! - [`host`]: the host's end of the link, serving any [`host::Chip`].
//! - `software` (a feature, on by default): a chip in software, with the user's own identity. The
//!   key never leaves the host. Another [`host::Chip`] can take its place, such as a real chip on
//!   an adapter.

pub mod board;
pub mod host;
pub mod link;
#[cfg(feature = "software")]
pub mod software;
