//! nac-vucd: the emulated vehicle controller (VUC).
//!
//! On the unit, the VUC is a microcontroller that passes the vehicle's state to the firmware
//! through character devices `/dev/vuc_*`. This daemon is its stand-in:
//!
//! - it creates every served VUC character device ([`VucDevice`]) with CUSE, real character
//!   devices with the driver's frame semantics (a read returns one frame, a write is one frame),
//!   before the firmware's services start (it is a `Type=notify` service and reports ready once
//!   the devices exist); a udev rule of the emulation overlay gives them the driver's access
//!   rights;
//! - it takes the vehicle's state from the host over the VUC link, a virtio serial port, if the
//!   machine has one and a host is connected;
//! - the behaviour in between is [`nac_vuc::controller::Vuc`];
//! - the vehicle's supply voltage, which the link carries as well, goes to the board's
//!   low-voltage detector ([`vlow`]), and the size of the host's terminal to the debug console's
//!   tty ([`console`]), not to the VUC;
//! - it is the head unit's watchdog: it watches the SoC's lifesign on its GPIOs ([`lifesign`])
//!   and resets the machine when the lifesign stops ([`nac_vuc::lifesign`]), or only logs it
//!   when the host's settings say so ([`nac_vuc::config`]).
//!
//! Messages other than periodic clock ticks are logged (`journalctl -u nac-emu-vuc`).

mod console;
mod lifesign;
mod mic;
mod vlow;

use std::io;
use std::os::unix::net::UnixDatagram;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Instant;

use guest_daemon::{
    CuseServer, HostEvent, HostPort, log, log_to_console, notify_ready, reset_machine,
};
use nac_image::boot::{VUC_CONFIG_PATH, VUC_PORT_NAME};
use nac_vuc::config::{VucConfig, Watchdog};
use nac_vuc::controller::{Action, Vuc};
use nac_vuc::cuse_device::{DeviceEvent, MessageDevice};
use nac_vuc::describe;
use nac_vuc::devices::VucDevice;
use nac_vuc::lifesign::{Lifesign, SocState};
use nac_vuc::protocol::{GuestMessage, HostMessage};

use crate::console::Console;
use crate::lifesign::LineEvent;

/// Local datagram socket where `nac-emu-operational.service` reports full startup completion.
const OPERATIONAL_SOCKET: &str = "/run/nac-emu-vuc-operational";

/// What the VUC reacts to.
enum Event {
    Device(VucDevice, DeviceEvent),
    Host(HostMessage),
    /// The host has gone.
    HostGone,
    /// The SoC's lifesign or state lines changed.
    Lines(LineEvent),
    /// System startup reached its full operational target.
    Operational,
    /// Host PC microphone capture started or stopped in `nac-audio`.
    MicCapturing(bool),
}

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--operational") {
        if let Err(err) = signal_operational() {
            log!("signaling operational state: {err}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn signal_operational() -> io::Result<()> {
    UnixDatagram::unbound()?.send_to(b"1", OPERATIONAL_SOCKET)?;
    Ok(())
}

fn watch_operational(events: mpsc::Sender<Event>) -> io::Result<()> {
    let _ = std::fs::remove_file(OPERATIONAL_SOCKET);
    let socket = UnixDatagram::bind(OPERATIONAL_SOCKET)?;
    thread::Builder::new().name("operational".to_owned()).spawn(move || {
        let mut buf = [0u8; 1];
        loop {
            match socket.recv(&mut buf) {
                Ok(_) => {
                    let _ = events.send(Event::Operational);
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    log!("reading operational readiness socket: {err}");
                    break;
                }
            }
        }
        let _ = std::fs::remove_file(OPERATIONAL_SOCKET);
    })?;
    Ok(())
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
    let to_vuc = events.clone();
    if let Err(err) = lifesign::watch(move |event| {
        let _ = to_vuc.send(Event::Lines(event));
    }) {
        log!("no lifesign to watch: {err}");
    }
    if let Err(err) = watch_operational(events.clone()) {
        log!("watching operational readiness: {err}");
    }
    let to_vuc = events.clone();
    if let Err(err) = mic::watch(move |capturing| {
        let _ = to_vuc.send(Event::MicCapturing(capturing));
    }) {
        log!("no microphone control device to watch: {err}");
    }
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

    let console = Console::open().inspect_err(|err| log!("no debug console to size: {err}")).ok();
    let config = read_config();
    let mut vuc = Vuc::new(Instant::now());
    let mut lifesign = Lifesign::new();
    let mut soc: Option<SocState> = None;
    log!("watchdog: {}", config.watchdog);
    log!("{} devices ready, targeting {}", servers.len(), vuc.mode().name());
    loop {
        let deadline = [vuc.deadline(), lifesign.deadline()].into_iter().flatten().min();
        let event = match deadline {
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
        let mut actions = match event {
            Some(Event::Device(device, event)) => {
                if let Some(line) = describe::device_event(device, &event) {
                    log!("{line}");
                }
                vuc.device_event(device, &event, now)
            }
            Some(Event::Host(message)) => {
                if !matches!(
                    message,
                    HostMessage::Clock(_)
                        | HostMessage::Driving(_)
                        | HostMessage::ConsoleSize { .. }
                ) {
                    log!("host: {message}");
                }
                vuc.host_message(&message, now)
            }
            Some(Event::HostGone) => {
                log!("the host has gone");
                vuc.host_gone(now)
            }
            Some(Event::Lines(LineEvent::Lifesign(level))) => {
                lifesign.level(level, now);
                Vec::new()
            }
            Some(Event::Lines(LineEvent::State(state))) => {
                log!("SoC: {state}");
                soc = Some(state);
                vuc.soc_state(state, now)
            }
            Some(Event::Operational) => vuc.mark_operational(),
            Some(Event::MicCapturing(capturing)) => vuc.set_mic_capturing(capturing),
            None => Vec::new(),
        };
        if vuc.deadline().is_some_and(|at| now >= at) {
            actions.extend(vuc.timer(now));
        }
        // A unit asked to shut down has closed its watchdog: the VUC leaves it alone.
        lifesign.supervise(!vuc.is_shutting_down(), now);
        if lifesign.check(now, lifesign::last_rise) {
            lifesign_stopped(config.watchdog, soc, link.as_ref())?;
        }
        for action in actions {
            match action {
                Action::Send { device, frame } => {
                    log!("{}", describe::sent(device, &frame, None));
                    servers[device.index()].with(|server| server.send(&frame))?;
                }
                Action::SendPeriodic { device, frame } => {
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
                Action::Microphone { enabled } => {
                    if let Err(err) = mic::set_enabled(enabled) {
                        log!("setting microphone capture enable: {err}");
                    }
                }
                Action::ConsoleSize { rows, cols } => {
                    if let Some(console) = &console
                        && let Err(err) = console.set_size(rows, cols)
                    {
                        log!("setting the debug console's size: {err}");
                    }
                }
                Action::Host(message) => {
                    // What the firmware wrote is logged as it arrives.
                    if let GuestMessage::Mode(_)
                    | GuestMessage::Popup { .. }
                    | GuestMessage::Operational
                    | GuestMessage::Microphone { .. }
                    | GuestMessage::PowerOff = message
                    {
                        log!("{message}");
                    }
                    if let Some(link) = &link {
                        link.send(&message.line());
                    }
                }
                Action::Reset { reason } => {
                    watchdog_reset(config.watchdog, reason, link.as_ref())?;
                }
                Action::Log(message) => {
                    log!("{message}");
                }
            }
        }
    }
}

/// The lifesign stopped: the VUC resets the SoC, or, with the reset switched off, logs that it
/// would, telling the host either way. Returns only when it carries on.
fn lifesign_stopped(
    watchdog: Watchdog,
    soc: Option<SocState>,
    link: Option<&HostPort>,
) -> io::Result<()> {
    let state = soc.map_or_else(|| "unknown".to_owned(), |soc| soc.to_string());
    watchdog_reset(watchdog, &format!("the lifesign stopped ({state})"), link)
}

/// Resets the SoC on a watchdog/timeout expiry, or logs under `--watchdog log`, telling the host
/// either way. Returns only when it carries on.
fn watchdog_reset(watchdog: Watchdog, reason: &str, link: Option<&HostPort>) -> io::Result<()> {
    let reset = watchdog == Watchdog::Reset;
    if let Some(link) = link {
        link.send(&GuestMessage::Watchdog { reset }.line());
    }
    if reset {
        let why = format!("nac-vucd: {reason}: resetting the SoC");
        return reset_machine(&why).map(|never| match never {});
    }
    log_to_console(&format!("nac-vucd: {reason}: the VUC would reset the SoC now"));
    Ok(())
}

/// The host's settings; the defaults without them.
fn read_config() -> VucConfig {
    let text = std::fs::read_to_string(VUC_CONFIG_PATH).unwrap_or_default();
    VucConfig::parse(&text).unwrap_or_else(|err| {
        log!("{VUC_CONFIG_PATH}: {err}: the defaults apply");
        VucConfig::default()
    })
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
