//! nac-vucd: the emulated vehicle controller (VUC).
//!
//! On the unit, the VUC is a microcontroller that passes the vehicle's state to the firmware
//! through character devices `/dev/vuc_*`. This daemon is its stand-in:
//!
//! - it creates `/dev/vuc_sys` with CUSE, a real character device with the driver's frame
//!   semantics (a read returns one frame, a write is one frame), before the firmware's lifecycle
//!   manager starts (it is a `Type=notify` service and reports ready once the device exists);
//! - it takes the vehicle's state from the host over the VUC link, a virtio serial port, if the
//!   machine has one and a host is connected;
//! - the behaviour in between is [`nac_vuc::controller::Vuc`];
//! - the vehicle's supply voltage, which the link carries as well, goes to the board's
//!   low-voltage detector ([`vlow`]), not to the VUC.
//!
//! Every message from the firmware and the host is logged (`journalctl -u nac-emu-vuc`).

mod link;
mod server;
mod sys;
mod vlow;

use std::io;
use std::os::unix::net::UnixDatagram;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Instant;

use nac_image::boot::VUC_PORT_NAME;
use nac_vuc::controller::{Action, Vuc};
use nac_vuc::device::{DeviceEvent, MessageDevice};
use nac_vuc::protocol::{GuestMessage, HostMessage};
use nac_vuc::sys::{self as vuc_sys, FirmwareFrame};

use crate::link::Link;
use crate::server::Server;

/// Logs a line (to the journal, through the service's standard error).
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => { eprintln!($($arg)*) };
}

/// What the VUC reacts to.
enum Event {
    Sys(DeviceEvent),
    Host(HostMessage),
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> io::Result<()> {
    let (events, inbox) = mpsc::channel();
    let to_vuc = events.clone();
    let sys =
        Server::start(MessageDevice::new(vuc_sys::DEVICE, vuc_sys::MAX_FRAME), move |event| {
            let _ = to_vuc.send(Event::Sys(event));
        })?;
    let link = Link::open(VUC_PORT_NAME, move |message| {
        let _ = events.send(Event::Host(message));
    })?;
    if link.is_none() {
        log!("no virtio port {VUC_PORT_NAME:?}: the ignition stays on");
    }
    notify_ready();

    let mut vuc = Vuc::default();
    log!("/dev/{} ready, asking for {}", vuc_sys::DEVICE, vuc.mode().name());
    loop {
        let event = match vuc.deadline() {
            Some(deadline) => {
                match inbox.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return Err(sources_ended()),
                }
            }
            None => Some(inbox.recv().map_err(|_| sources_ended())?),
        };
        let now = Instant::now();
        let actions = match event {
            Some(Event::Sys(event)) => {
                describe(&event);
                vuc.sys_event(&event, now)
            }
            Some(Event::Host(message)) => {
                log!("host: {message}");
                vuc.host_message(&message, now)
            }
            None => vuc.timer(now),
        };
        for action in actions {
            match action {
                Action::Sys(frame) => sys.send(&frame)?,
                Action::Supply { low } => {
                    if let Err(err) = vlow::set_supply(low) {
                        log!("setting the low-voltage detector's line: {err}");
                    }
                }
                Action::SysTo { handle, frame } => sys.send_to(handle, &frame)?,
                Action::Host(message) => {
                    // What the firmware wrote is logged as it arrives.
                    if let GuestMessage::Mode(_) | GuestMessage::PowerOff = message {
                        log!("{message}");
                    }
                    if let Some(link) = &link {
                        link.send(&message);
                    }
                }
            }
        }
    }
}

/// Logs what the firmware did with `/dev/vuc_sys`.
fn describe(event: &DeviceEvent) {
    match event {
        DeviceEvent::Wrote { frame, .. } => log!("firmware {}", FirmwareFrame::parse(frame)),
        DeviceEvent::Opened { handle } => log!("/dev/{} opened (handle {handle})", vuc_sys::DEVICE),
        DeviceEvent::Released { handle } => {
            log!("/dev/{} closed (handle {handle})", vuc_sys::DEVICE)
        }
        DeviceEvent::Created => {}
    }
}

fn sources_ended() -> io::Error {
    io::Error::other("every event source ended")
}

/// Tells systemd the device is ready (`Type=notify`); nothing outside systemd.
fn notify_ready() {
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
