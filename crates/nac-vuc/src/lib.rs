//! The emulated vehicle controller (VUC) of the Continental NAC head unit.
//!
//! On the unit, the VUC is a microcontroller between the car's CAN bus and Linux: it tells the
//! firmware what the vehicle does (ignition, keys, signals) through character devices
//! `/dev/vuc_*`, and switches the unit's power. In the emulator a guest daemon (`nac-vucd`)
//! serves those devices with CUSE and takes the vehicle's state from the host over the *VUC
//! link*, a virtio serial port. The host end could be the virtual dashboard, or anything else
//! that speaks the link's protocol, such as a bridge to a real car.
//!
//! - [`protocol`]: the VUC link's messages (shared by both ends).
//! - [`host`]: the vehicle's end of the link (used by the dashboard app).
//! - [`controller`]: what the VUC does with the vehicle's state and the firmware's answers.
//! - [`sys`]: the frames of `/dev/vuc_sys`, the lifecycle channel.
//! - [`device`], [`cuse`]: a message device as the kernel's CUSE presents it.
//!
//! Everything here is pure logic, tested on the host; `nac-vucd` does the guest's I/O. See
//! `docs/vuc.md` for what is known of the VUC's devices.

pub mod controller;
pub mod cuse;
pub mod device;
pub mod host;
pub mod protocol;
pub mod sys;
