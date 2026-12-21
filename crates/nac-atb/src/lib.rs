//! The emulated telematics box (ATB, "BTA" in PSA's documents) of the Continental NAC head
//! unit.
//!
//! In the car the box is a separate unit with its own modem and SIM: it places the emergency
//! (eCall) and assistance calls its overhead buttons ask for, and it is the head unit's mobile
//! data connection. It attaches to the head unit by USB as a network device, and the two talk
//! MQTT over that link, the box connecting to the head unit's broker. See `docs/atb.md`.
//!
//! Here the box is a host-side program the emulated machine reaches through QEMU:
//!
//! - [`device`]: the box as a USB device, a CDC Ethernet function with its identity (speaking
//!   `nac_link::usbredir` to QEMU's `usb-redir` device);
//! - [`location`]: the car's emulated location and its `$GPRMC` payload for `atb/location`;
//! - [`network`]: its IP side (QEMU's user-mode network) and what it lets through;
//! - [`mqtt`]: the MQTT 3.1 client it needs;
//! - [`telematics`]: its behaviour: state, mobile network, location, data channel, calls;
//! - [`runner`]: the running box, its links served by threads ([`TelematicsBox`]).
//!
//! Everything but [`runner`] is pure logic, tested on the host.

pub mod device;
pub mod location;
pub mod mqtt;
pub mod network;
pub mod runner;
pub mod telematics;

pub use device::Identity;
pub use nac_gnss::fix::Fix;
pub use runner::{BoxTraffic, Control, Links, State, TelematicsBox};
pub use telematics::Button;
