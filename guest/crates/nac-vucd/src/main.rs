//! nac-vucd: the emulated vehicle controller (VUC).
//!
//! On the unit, the VUC is a microcontroller that passes the vehicle's state to the firmware
//! through character devices `/dev/vuc_*`. This daemon is its stand-in:
//!
//! - it creates every VUC device the firmware opens ([`VucDevice`]) with CUSE, real character
//!   devices with the driver's frame semantics (a read returns one frame, a write is one frame),
//!   before the firmware's services start (it is a `Type=notify` service and reports ready once
//!   the devices exist); a udev rule of the emulation overlay gives them the driver's access
//!   rights;
//! - it takes the vehicle's state from the host over the VUC link, a virtio serial port, if the
//!   machine has one and a host is connected;
//! - the behaviour in between is [`nac_vuc::controller::Vuc`];
//! - the vehicle's supply voltage, which the link carries as well, goes to the board's
//!   low-voltage detector ([`vlow`]), not to the VUC.
//!
//! Every message from the firmware and the host is logged (`journalctl -u nac-emu-vuc`).

mod vlow;

use std::io;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Instant;

use guest_daemon::{CuseServer, HostEvent, HostPort, log, notify_ready};
use nac_image::boot::VUC_PORT_NAME;
use nac_vuc::controller::{Action, Vuc};
use nac_vuc::cuse_device::{DeviceEvent, MessageDevice};
use nac_vuc::describe;
use nac_vuc::devices::VucDevice;
use nac_vuc::protocol::{GuestMessage, HostMessage};

/// What the VUC reacts to.
enum Event {
    Device(VucDevice, DeviceEvent),
    Host(HostMessage),
    /// The host has gone.
    HostGone,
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
    // One server per device, in the order of `VucDevice::ALL`, which `VucDevice::index` gives.
    let servers = VucDevice::ALL
        .into_iter()
        .map(|device| {
            let to_vuc = events.clone();
            CuseServer::start(MessageDevice::new(device.name(), device.max_frame()), move |event| {
                let _ = to_vuc.send(Event::Device(device, event));
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    // The vehicle's state outlasts its link: a host that goes away leaves the ignition as it was,
    // but lets go of the keys it held.
    let link = HostPort::open(VUC_PORT_NAME, move |event| match event {
        HostEvent::Line(line) => match HostMessage::parse(line) {
            Ok(Some(message)) => {
                let _ = events.send(Event::Host(message));
            }
            Ok(None) => log!("ignoring {line:?} from the host"),
            Err(err) => log!("from the host: {err}"),
        },
        HostEvent::HungUp => {
            let _ = events.send(Event::HostGone);
        }
    })?;
    if link.is_none() {
        log!("no virtio port {VUC_PORT_NAME:?}: the ignition stays on");
    }
    report_synchronised();
    notify_ready();

    let mut vuc = Vuc::new(Instant::now());
    log!("{} devices ready, asking for {}", servers.len(), vuc.mode().name());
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
            Some(Event::Device(device, event)) => {
                if let Some(line) = describe::device_event(device, &event) {
                    log!("{line}");
                }
                vuc.device_event(device, &event, now)
            }
            Some(Event::Host(message)) => {
                log!("host: {message}");
                vuc.host_message(&message, now)
            }
            Some(Event::HostGone) => {
                log!("the host has gone");
                vuc.host_gone()
            }
            None => vuc.timer(now),
        };
        for action in actions {
            match action {
                Action::Send { device, frame } => {
                    log!("{}", describe::sent(device, &frame, None));
                    servers[device.index()].with(|server| server.send(&frame))?;
                }
                Action::SendTo { device, handle, frame } => {
                    log!("{}", describe::sent(device, &frame, Some(handle)));
                    servers[device.index()].with(|server| server.send_to(handle, &frame))?;
                }
                Action::Supply { low } => {
                    if let Err(err) = vlow::set_supply(low) {
                        log!("setting the low-voltage detector's line: {err}");
                    }
                }
                Action::Host(message) => {
                    // What the firmware wrote is logged as it arrives.
                    if let GuestMessage::Mode(_) | GuestMessage::PowerOff = message {
                        log!("{message}");
                    }
                    if let Some(link) = &link {
                        link.send(&message.line());
                    }
                }
            }
        }
    }
}

/// Where the kernel's VUC bus (`emu/kernel/vuc-bus.patch`) holds the link's state, which the
/// firmware's CAN plug-in waits for.
const SYNC_STATE: &str = "/sys/bus/vuc/drivers/vuc_rtp/sync_state";

/// Tells the kernel the link to the VUC is synchronised: the VUC is this daemon, and it serves
/// the channels now.
fn report_synchronised() {
    if let Err(err) = std::fs::write(SYNC_STATE, "1") {
        log!("{SYNC_STATE}: {err}: the CAN plug-in won't start");
    }
}

fn sources_ended() -> io::Error {
    io::Error::other("every event source ended")
}
