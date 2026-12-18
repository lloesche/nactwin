//! The emulated positioning hardware of the Continental NAC head unit.
//!
//! The unit positions the car with a GNSS receiver and dead reckoning: a CSR SiRF receiver
//! (SiRF binary protocol on UART3, a time pulse, power lines) and a gyroscope beside an
//! accelerometer on the first I2C bus, with the car's wheel ticks from the vehicle bus. In the
//! emulator the guest kernel provides the wires (`emu/kernel/nac-positioning.patch`, the GPIO
//! controller, the I2C buses); a guest daemon (`nac-gnssd`) is the receiver and the sensors on
//! the bus, and moves them; the host says where the car is over the *position link*, a virtio serial
//! port:
//!
//! - [`receiver`]: the receiver module's power states and its talk on the UART;
//! - [`schedule`]: when it pulses its time pulse and reports each second;
//! - [`osp`], [`message`]: SiRF's binary protocol and the receiver's messages;
//! - [`fix`], [`sky`]: the position and GPS time it reports, the satellites it tracks;
//! - [`motion`]: what the inertial sensors measure as the car moves;
//! - [`sensors`]: the gyroscope's and the accelerometer's registers on the emulated I2C bus;
//! - [`protocol`]: the position link's messages;
//! - [`host`]: the host's end of the position link.
//!
//! Everything but [`host`] is pure logic, tested on the host. See `docs/positioning.md`.

pub mod fix;
pub mod host;
pub mod message;
pub mod motion;
pub mod osp;
pub mod protocol;
pub mod receiver;
pub mod schedule;
pub mod sensors;
pub mod sky;
