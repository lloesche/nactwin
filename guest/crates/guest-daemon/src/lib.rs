//! What the emulator's guest daemons share.
//!
//! An emulated component that the host drives runs a daemon in the guest: a static Rust binary
//! that shares nothing with the firmware's processes, started by a systemd unit of the emulation
//! overlay. Such a daemon needs the same few things:
//!
//! - [`HostPort`]: its link to the host, a named virtio serial port carrying text lines (framed
//!   by [`nac_link`]);
//! - [`CuseServer`]: a character device of the firmware's served from user space (the device
//!   itself is a [`nac_cuse::Device`]);
//! - [`GpioWire`]: the peripherals' end of the SoC's GPIO lines (drive and observe them);
//! - [`notify_ready`]: telling systemd that what it provides exists (`Type=notify` units, which
//!   the firmware's services that need the component are ordered after);
//! - [`log!`]: logging to the journal.

mod cuse;
mod gpio;
mod poll;
mod port;

use std::os::unix::net::UnixDatagram;

pub use cuse::CuseServer;
pub use gpio::GpioWire;
pub use port::{HostEvent, HostPort};

/// Logs a line (to the journal, through the service's standard error).
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { eprintln!($($arg)*) };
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
