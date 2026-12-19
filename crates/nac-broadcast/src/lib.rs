//! What is on air where the emulated car is, and what the radio plays of it.
//!
//! The real unit's tuners receive the transmitters around the car; the emulated ones receive
//! what the host tells them over the radio link (`nac_dirana::link`). This crate is the host's
//! side of that: a catalogue of real transmitters, the reception of each where the car is, and
//! the live stream of the station the radio plays.
//!
//! - [`transmitter`]: transmitters and their catalogue;
//! - [`bundled`]: the shipped default transmitter catalogue and stream table;
//! - [`wikipedia`] and `import` (with the `cli` feature): where the catalogue comes from, the
//!   German Wikipedia's articles on transmitter sites;
//! - [`propagation`] and [`reception`]: field strengths, and the stations at the car's antenna;
//! - [`streams`]: the stations' live streams, bundled and looked up in a public directory;
//! - [`audio`]: fetching, decoding and playing a stream, as the reception and the unit say;
//! - [`host`]: the service that ties it together: the car's place, the radio and position
//!   links, the sound.
//!
//! [`bundled`], [`geo`], [`transmitter`], [`wikipedia`], [`propagation`], traffic and [`reception`]
//! are pure logic; the rest does network and audio I/O. See `docs/broadcast.md`.

pub mod audio;
pub mod bundled;
pub mod geo;
pub mod host;
pub mod http;
/// The catalogue's importer, for the command-line tool (it dates the catalogue with nac-gnss's
/// clock).
#[cfg(feature = "cli")]
pub mod import;
pub mod propagation;
pub mod reception;
pub mod streams;
mod traffic;
pub mod transmitter;
pub mod wikipedia;
