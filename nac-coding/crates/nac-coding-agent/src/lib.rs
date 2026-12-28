//! The part of `nac-coding` that runs on the unit.
//!
//! It changes the car's coding the way a workshop's tool does, through the unit's own coding
//! service: the firmware checks and stores the change. It runs on the unit, so that a change is
//! finished and the unit's diagnosis mode ends even if the connection to the PC breaks.

pub mod coding;
pub mod dbus;
pub mod firmware;
pub mod web_portal;
