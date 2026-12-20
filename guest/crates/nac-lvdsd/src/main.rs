//! nac-lvdsd: the emulated LVDS back-channel of the touchscreen.
//!
//! On the unit, the kernel module `lvds_ts.ko` runs a UART link to the display over the LVDS
//! cable: it gives the firmware `/dev/lvds_ts` to drive the display, and turns the display's
//! touch frames into three input devices. This daemon stands in for the module and the display:
//!
//! - it creates `/dev/lvds_ts` with CUSE, answering as the driver of a healthy display does
//!   ([`nac_lvds::device`]);
//! - it creates the input devices with uinput, under the driver's names (udev links them as
//!   the firmware's rules say), and reports touches on them as the driver does
//!   ([`nac_lvds::touch`]);
//! - it takes the fingers on the screen from the host over the touch link, a virtio serial
//!   port, and scans them every 10 ms while anything moves, as the display does
//!   ([`nac_lvds::panel`]).
//!
//! It is a `Type=notify` service and reports ready once the devices and their links exist, so
//! the firmware's users find them, as they find the module's at boot. It logs the display's
//! settings and each touch's start and end (`journalctl -u nac-emu-lvds`). A host that goes
//! away lifts its fingers, as a finger leaving the screen does.

mod uinput;

use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use guest_daemon::{CuseServer, HostEvent, HostPort, log, notify_ready};
use nac_image::boot::LVDS_PORT_NAME;
use nac_lvds::device::{DEVICE, LvdsDevice, LvdsEvent};
use nac_lvds::input::{CAPABILITIES, InputDevice};
use nac_lvds::panel::{Finger, Panel, SCAN_PERIOD};
use nac_lvds::protocol::{DisplayState, GuestMessage, HostMessage, VERSION};
use nac_lvds::touch::{Reports, Source, TouchPath};

use crate::uinput::UinputDevice;

/// How long udev may take to link the input devices.
const LINK_TIMEOUT: Duration = Duration::from_secs(10);

/// What the daemon reacts to.
enum Event {
    Device(LvdsEvent),
    Host(HostMessage),
    /// The host went away: its fingers leave the screen.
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
    let inputs = InputDevices::create()?;
    let (events, inbox) = mpsc::channel();
    let to_daemon = events.clone();
    let _device = CuseServer::start(LvdsDevice::new(), move |event| {
        let _ = to_daemon.send(Event::Device(event));
    })?;
    let hello = GuestMessage::Hello { version: VERSION }.line();
    let link = HostPort::open(LVDS_PORT_NAME, move |event| {
        let event = match event {
            HostEvent::HungUp => Event::HostGone,
            HostEvent::Line(line) => match HostMessage::parse(line) {
                Ok(Some(message)) => Event::Host(message),
                Ok(None) => {
                    log!("ignoring {line:?} from the host");
                    return;
                }
                Err(err) => {
                    log!("from the host: {err}");
                    return;
                }
            },
        };
        let _ = events.send(event);
    })?;
    let mut display = DisplayState::default();
    match &link {
        Some(link) => {
            link.send(&hello);
            link.send(&display.message().line());
        }
        None => log!("no virtio port {LVDS_PORT_NAME:?}: nothing touches the screen"),
    }
    inputs.wait_for_links()?;
    notify_ready();
    log!("/dev/{DEVICE} and the touch input devices ready");

    let mut panel = Panel::default();
    let mut path = TouchPath::default();
    // The next scan of the panel, while the display's frames matter.
    let mut next_scan: Option<Instant> = None;
    loop {
        let event = match next_scan {
            Some(at) => match inbox.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Err(sources_ended()),
            },
            None => Some(inbox.recv().map_err(|_| sources_ended())?),
        };
        match event {
            Some(Event::Host(HostMessage::Hello { .. })) => {
                if let Some(link) = &link {
                    link.send(&hello);
                    link.send(&display.message().line());
                }
            }
            Some(Event::Host(HostMessage::Touch(fingers))) => touch(&mut panel, &fingers),
            Some(Event::HostGone) => {
                log!("the host went away");
                touch(&mut panel, &[]);
            }
            Some(Event::Device(event)) => {
                let forward = match &event {
                    LvdsEvent::DisplayMode(mode) => display.set_mode(*mode),
                    LvdsEvent::DisplayPower(on) => display.set_power(*on),
                    _ => None,
                };
                if let Some(message) = forward
                    && let Some(link) = &link
                {
                    link.send(&message.line());
                }
                inputs.send(&device_event(event, &mut path))?;
            }
            None => {
                inputs.send(&path.frame(panel.scan(), Source::Display))?;
                // A late scan is made up for once, not repeated.
                next_scan = next_scan.map(|at| (at + SCAN_PERIOD).max(Instant::now()));
            }
        }
        // The display's frames are followed while anything can still change.
        next_scan = if panel.is_untouched() && path.is_settled() {
            None
        } else {
            next_scan.or_else(|| Some(Instant::now()))
        };
    }
}

/// The fingers on the screen are now `fingers`; logs when their number changes.
fn touch(panel: &mut Panel, fingers: &[Finger]) {
    if fingers.len() != panel.fingers() {
        log!("{} finger(s) on the screen", fingers.len());
    }
    panel.set(fingers);
}

/// Logs and applies what the firmware did with `/dev/lvds_ts`; returns the touch events it
/// caused.
fn device_event(event: LvdsEvent, path: &mut TouchPath) -> Reports {
    match event {
        LvdsEvent::Created => Reports::new(),
        LvdsEvent::Display { setting, value } => {
            log!("display {setting}: {value}");
            Reports::new()
        }
        LvdsEvent::DisplayMode(mode) => {
            log!("display mode: {mode}");
            Reports::new()
        }
        LvdsEvent::DisplayPower(on) => {
            log!("display power: {}", if on { "on" } else { "off" });
            Reports::new()
        }
        LvdsEvent::TouchEnabled(enabled) => {
            log!("touch {}", if enabled { "enabled" } else { "disabled" });
            path.set_enabled(enabled);
            Reports::new()
        }
        LvdsEvent::Simulation(on) => {
            log!("touch simulation {}", if on { "on" } else { "off" });
            path.set_simulation(on);
            Reports::new()
        }
        LvdsEvent::SimulatedFrame(frame) => path.frame(frame, Source::Simulation),
        LvdsEvent::SimulatedDirect(frame) => path.direct(&frame),
    }
}

/// The driver's three input devices.
struct InputDevices {
    devices: Vec<(InputDevice, UinputDevice)>,
}

impl InputDevices {
    fn create() -> io::Result<Self> {
        let devices = InputDevice::ALL
            .into_iter()
            .map(|device| {
                let input = UinputDevice::create(device.name(), &CAPABILITIES).map_err(|err| {
                    io::Error::new(err.kind(), format!("creating {:?}: {err}", device.name()))
                })?;
                Ok((device, input))
            })
            .collect::<io::Result<_>>()?;
        Ok(Self { devices })
    }

    /// Waits for udev to link the devices' event nodes by name, as the firmware opens them.
    fn wait_for_links(&self) -> io::Result<()> {
        let deadline = Instant::now() + LINK_TIMEOUT;
        for (device, _) in &self.devices {
            let link = Path::new("/dev").join(device.link());
            while !link.exists() {
                if Instant::now() > deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("udev didn't link {}", link.display()),
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(())
    }

    fn send(&self, reports: &Reports) -> io::Result<()> {
        for (device, events) in reports {
            if let Some((_, input)) = self.devices.iter().find(|(known, _)| known == device) {
                input.send(events)?;
            }
        }
        Ok(())
    }
}

fn sources_ended() -> io::Error {
    io::Error::other("every event source ended")
}
