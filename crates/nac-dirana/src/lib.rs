//! The emulated NXP Dirana3 of the Continental NAC head unit.
//!
//! The Dirana3 (SAF775x) is one chip holding the unit's AM/FM tuners and its audio DSP. The
//! i.MX talks to it over I2C, with a reset and a handshake GPIO; the firmware boots it
//! (`avDiranaBoot`), the AM/FM core (`brsCore`) drives its tuners and the audio manager its DSP.
//! In the emulator a guest daemon (`nac-diranad`) hosts it on the I2C bus (`nac_i2c`) and drives
//! its lines.
//!
//! - [`board`]: where the chip sits: its bus, address and lines.
//! - [`chip`]: what the chip answers, an [`nac_i2c::Device`].
//! - [`radio`]: its tuners, receiving the stations of a [`stations`] list, with their [`rds`].
//!
//! Everything here is pure logic, tested on the host; `nac-diranad` does the guest's I/O. See
//! `docs/dirana.md`.

pub mod board;
pub mod chip;
pub mod radio;
pub mod rds;
pub mod stations;
