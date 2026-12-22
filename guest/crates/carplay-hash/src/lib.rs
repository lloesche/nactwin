//! `libNmeCarPlaySha256.so`: lets the firmware's CarPlay sign for an authentication chip of the
//! newer generation. A deliberate deviation from the unit, see `docs/carplay-chip.md`.
//!
//! When a CarPlay session starts, `libNmeCarPlay.so` has the chip sign a digest of the two public
//! keys of the key exchange. It always takes SHA-1, which is what a chip of the older generation
//! signs; the newer one signs SHA-256.
//!
//! The emulation overlay points `CinemoCarPlay` in `/usr/lib/cinemo/cinemo_classes.xml` here. Before
//! the first object is created, we redirect the one call that has the digest signed, in the
//! process's memory only and only in the exact file we know ([`library`]). From then on our
//! function gets that call: with a chip of the newer generation it passes on the SHA-256 digest,
//! in a buffer of its own, and otherwise exactly what the firmware passed ([`challenge`]).

#![cfg_attr(all(not(test), target_arch = "arm", target_os = "linux"), no_std)]

#[cfg(all(not(test), target_arch = "arm", target_os = "linux"))]
extern crate alloc;

pub mod challenge;
pub mod library;

#[cfg(all(not(test), target_arch = "arm", target_os = "linux"))]
mod hook;
#[cfg(all(not(test), target_arch = "arm", target_os = "linux"))]
mod libc;
#[cfg(all(not(test), target_arch = "arm", target_os = "linux"))]
mod plugin;
