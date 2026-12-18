//! The factory station of the Continental NAC head unit: what loads a new unit before it ever
//! sees an update.
//!
//! A new unit leaves its bootloader in factory loading (the early persistence's operating mode
//! `FACTORY`), which starts the update system with `oip-cpi-usbboot.target`. Its `ups-loader`
//! brings up the factory link, `usb0` at [`UNIT_ADDRESS`], and fetches the factory's script,
//! [`script::SCRIPT_NAME`], by FTP from the factory server at [`SERVER_ADDRESS`]. The script
//! (see [`script`]) names what to install, each file fetched from the server in turn: the
//! persistence's resource tables among them. Once it has run, `ups-loader` reports
//! [`SUCCESS`] on its UART, and the factory switches the unit off.
//!
//! The emulated factory is a [`Station`] on the host: the factory server's end of the link, an
//! Ethernet link carried by a QEMU `stream` netdev, with a TCP/IP stack of its own
//! ([`smoltcp`]) answering at [`SERVER_ADDRESS`] and nothing else, and an FTP server
//! ([`ftp`]) serving the script and its files.

mod connection;
pub mod ftp;
mod link;
pub mod script;
mod station;

use std::net::Ipv4Addr;

pub use station::{Files, Station};

/// The factory server, as `ups-loader` finds it by default (`ftp://192.168.2.1`).
pub const SERVER_ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 168, 2, 1);
/// The unit on the factory link (`ups-loader.service`'s `UPS_LOCAL_IP`).
pub const UNIT_ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 168, 2, 4);
/// The link's prefix length.
pub const PREFIX: u8 = 24;
/// The factory server's FTP control port.
pub const FTP_PORT: u16 = 21;
/// The port the server's passive data connections are made to.
pub const PASSIVE_PORT: u16 = 20021;
/// What `ups-loader` prints on its UART once the script has run.
pub const SUCCESS: &str = "+++ SUCCESS +++";
/// What `ups-loader` prints on its UART when a command of the script failed, ending the run.
pub const FAILED: &str = "--- FAILED ---";
