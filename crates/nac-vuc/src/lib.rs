//! The emulated vehicle controller (VUC) of the Continental NAC head unit.
//!
//! On the unit, the VUC is a microcontroller between the car's CAN bus and Linux: it tells the
//! firmware what the vehicle does (ignition, keys, signals) through character devices
//! `/dev/vuc_*`, and switches the unit's power. In the emulator a guest daemon (`nac-vucd`)
//! serves those devices with CUSE and takes the vehicle's state from the host over the *VUC
//! link*, a virtio serial port. The host end could be the virtual dashboard, or anything else
//! that speaks the link's protocol, such as a bridge to a real car.
//!
//! - [`devices`]: the devices and their channels.
//! - [`protocol`]: the VUC link's messages (shared by both ends).
//! - [`host`], [`controls`]: the vehicle's end of the link (used by the dashboard app): fast
//!   shutdown, supply failure, and the cockpit's keys.
//! - [`controller`], [`power`]: the VUC's channels and its power state machine.
//! - The channels' frames: [`sys`] (the lifecycle), [`keys`], [`can`], [`audio`] (with the
//!   radio and engine sound), [`dia`] (diagnosis), [`swl`] (software loading), [`tra`] (trace
//!   and error memory).
//! - [`cuse_device`]: a message device as the kernel's CUSE presents it (see [`nac_cuse`]).
//! - [`describe`]: the firmware's doings, in words for logs.
//! - [`lifesign`]: the VUC as the head unit's watchdog, watching the SoC's lifesign;
//!   [`config`]: the settings the host gives it, among them what a stopped lifesign does.
//!
//! Everything here is pure logic, tested on the host; `nac-vucd` does the guest's I/O. See
//! `docs/vuc.md` for what is known of the VUC's devices.

pub mod audio;
pub mod can;
pub mod config;
pub mod controller;
pub mod controls;
pub mod cuse_device;
pub mod describe;
pub mod devices;
pub mod dia;
pub mod host;
pub mod keys;
pub mod lifesign;
pub mod power;
pub mod protocol;
pub mod swl;
pub mod sys;
pub mod tra;
