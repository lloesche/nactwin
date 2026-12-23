//! What the emulator's guest daemons share.
//!
//! An emulated component that the host drives runs a daemon in the guest: a static Rust binary
//! that shares nothing with the firmware's processes, started by a systemd unit of the emulation
//! overlay. Such a daemon needs the same few things:
//!
//! - [`HostPort`]: its link to the host, a named virtio serial port carrying text lines (framed
//!   by [`nac_link`]), or found by name ([`find_port`]) for a link of another kind, waited on
//!   with [`wait_readable`] and [`wait_writable`], or with other files at once ([`wait_any`]);
//! - [`CuseServer`]: a character device of the firmware's served from user space (the device
//!   itself is a [`nac_cuse::Device`]);
//! - [`GpioWire`]: the peripherals' end of the SoC's GPIO lines (drive and observe them);
//! - [`I2cHost`]: the devices' end of one of the SoC's I2C buses (answer its transfers);
//! - [`notify_ready`]: telling systemd that what it provides exists (`Type=notify` units, which
//!   the firmware's services that need the component are ordered after);
//! - [`reset_machine`]: the machine's reset line, and [`monotonic_clock`], the kernel's clock;
//! - [`log!`]: logging to the journal.

mod cuse;
mod gpio;
mod i2c;
mod poll;
mod port;
mod power;

use std::fmt::Display;
use std::io;
use std::os::unix::net::UnixDatagram;

pub use cuse::CuseServer;
pub use gpio::GpioWire;
pub use i2c::I2cHost;
pub use poll::{Readiness, Wait, wait_any, wait_readable, wait_writable};
pub use port::{HostEvent, HostPort, find_port};
pub use power::{log_to_console, monotonic_clock, reset_machine};

/// Logs a line (to the journal, through the service's standard error).
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { eprintln!($($arg)*) };
}

/// Names what failed in an I/O error, keeping its kind: `.map_err(context(path))`.
pub fn context(what: impl Display) -> impl FnOnce(io::Error) -> io::Error {
    move |err| io::Error::new(err.kind(), format!("{what}: {err}"))
}

/// Tells systemd the service is ready (`Type=notify`); nothing outside systemd.
pub fn notify_ready() {
    let Some(socket) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let sent = UnixDatagram::unbound().and_then(|datagram| {
        let path = std::path::Path::new(&socket);
        match path.to_str().and_then(|text| text.strip_prefix('@')) {
            Some(abstract_name) => {
                use std::os::linux::net::SocketAddrExt;
                let address = std::os::unix::net::SocketAddr::from_abstract_name(abstract_name)?;
                datagram.send_to_addr(b"READY=1", &address)
            }
            None => datagram.send_to(b"READY=1", path),
        }
    });
    if let Err(err) = sent {
        log!("telling systemd it is ready: {err}");
    }
}
