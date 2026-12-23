//! iPhones through Windows' own drivers, for wired CarPlay.
//!
//! `usbipd-win` can't take an iPhone in its CarPlay mode over (see `docs/usb.md`). An iPhone that has
//! been set up for CarPlay goes another way: Windows' own WinUSB driver has the interfaces CarPlay
//! needs, which any user's program can open. Neither `usbipd-win` nor its driver has a part in it.
//!
//! - [`setup`]: the one-time setup of an iPhone and its undoing, which need an administrator;
//!   [`elevation`] starts them as one, and [`exclusive`] keeps a second one from running;
//! - [`settings`]: what they change in the registry, and the configuration Windows selects;
//! - [`driver`]: choosing the driver of an interface;
//! - [`phone`], [`winusb`]: the iPhone as Windows has it, and its interfaces;
//! - [`server`]: handing it to the passthrough and to CarPlay's bridge as a USB/IP server;
//! - [`registry`]: registry access for all of them.

mod driver;
mod elevation;
mod exclusive;
mod phone;
mod registry;
mod server;
mod settings;
mod setup;
#[cfg(test)]
mod tests;
mod winusb;

use std::io;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::backend::{
    ActionOutcome, AttachedEndpoint, BridgeStatus, CarPlay, DeviceSetup, HostDevice, SetupAction,
    ShareState,
};

use self::elevation::{Outcome, Task};
use self::phone::Iphone;
use self::server::{Handset, PhoneServer};
use self::settings::State;
use self::setup::{Completion, UNDO_LABEL, way_back};
use super::bridge::{IphoneRole, UsbBridge};
use super::device;

/// How long Windows may take to have an iPhone ready that was just plugged in.
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);

/// Runs the elevated part of the setup if the program was started for that.
pub(crate) fn elevated_main(arguments: &[String]) -> Option<ExitCode> {
    elevation::main(arguments)
}

/// The iPhones plugged in, for the list of devices. One that is set up can be attached.
pub(super) fn list() -> Vec<HostDevice> {
    let iphones = Iphone::all(true).unwrap_or_else(|err| {
        log::debug!("iPhone: Windows doesn't list its iPhones: {err}");
        Vec::new()
    });
    iphones.iter().filter_map(|iphone| describe(iphone).ok()).collect()
}

fn describe(iphone: &Iphone) -> io::Result<HostDevice> {
    let (id, state) = (iphone.bus_id()?, iphone.settings().state()?);
    Ok(HostDevice {
        identity: device::identity(iphone.instance_id(), &id),
        id,
        vendor_id: 0x05ac,
        product_id: 0x12a8,
        description: "iPhone".into(),
        share: ShareState::NotApplicable,
        can_attach: state == State::Ready,
        setup: Some(offer(state)),
    })
}

/// What the app offers for an iPhone in this state, with what it changes.
fn offer(state: State) -> DeviceSetup {
    let action = |message: &str, button_label: &str| SetupAction {
        message: message.into(),
        button_label: button_label.into(),
    };
    match state {
        State::NotSetUp => DeviceSetup::Offered(action(
            "For CarPlay, Windows has to use its own USB driver for this iPhone. Apple's own apps \
             on this PC will probably not find the iPhone until you undo that.",
            "Set up for CarPlay",
        )),
        State::Ready => DeviceSetup::Done(action(
            "Set up for CarPlay. Undoing it gives the iPhone back to Apple's own apps on this PC.",
            UNDO_LABEL,
        )),
        State::Unfinished => DeviceSetup::Done(action(
            "The CarPlay setup of this iPhone isn't complete. Undo it, then set it up again.",
            UNDO_LABEL,
        )),
    }
}

/// Whether any iPhone known to Windows is set up, plugged in or not.
pub(super) fn any_is_set_up() -> bool {
    let is_ready = |iphone: &Iphone| matches!(iphone.settings().state(), Ok(State::Ready));
    Iphone::all(false).is_ok_and(|iphones| iphones.iter().any(is_ready))
}

/// Puts back what a crash may have left: an iPhone Windows would select CarPlay's configuration of.
/// Not while a setup is running, which needs that for a moment.
pub(super) fn recover() {
    if elevation::is_running() {
        log::info!("iPhone: a setup is running");
        return;
    }
    for iphone in Iphone::all(false).unwrap_or_default() {
        match iphone.settings().disarm() {
            Ok(false) => {}
            Ok(true) => {
                log::warn!("iPhone: put Windows' choice of its configuration back after a crash");
            }
            Err(err) => log::error!("iPhone: Windows' choice of its configuration: {err}"),
        }
    }
}

/// Sets the iPhone at `bus_id` up.
pub(super) fn set_up(bus_id: &str, shutdown: &AtomicBool) -> ActionOutcome {
    run(Task::SetUp, bus_id, shutdown)
}

/// Undoes the setup of the iPhone at `bus_id`.
pub(super) fn undo(bus_id: &str, shutdown: &AtomicBool) -> ActionOutcome {
    run(Task::Undo, bus_id, shutdown)
}

fn run(task: Task, bus_id: &str, shutdown: &AtomicBool) -> ActionOutcome {
    if elevation::is_running() {
        return still_running();
    }
    let outcome = elevation::run(task, bus_id, shutdown);
    // However it ended: it may have been killed at the wrong moment.
    recover();
    let (what, replug, declined) = match task {
        Task::SetUp => ("setting it up", SET_UP_NOTE, "Not set up (permission prompt cancelled)."),
        Task::Undo => {
            ("undoing its setup", UNDONE_NOTE, "Still set up (permission prompt cancelled).")
        }
    };
    match outcome {
        Outcome::Ended(Completion::Done) => ActionOutcome::Done,
        Outcome::Ended(Completion::Replug) => ActionOutcome::DoneWithNote(replug.into()),
        Outcome::Declined => ActionOutcome::Cancelled(declined.into()),
        Outcome::Failed(reason) => {
            log::warn!("iPhone: {what} failed: {reason}");
            ActionOutcome::Failed(format!("iPhone: {what} failed: {reason}."))
        }
        Outcome::Unknown if elevation::is_running() => still_running(),
        Outcome::Unknown => {
            let iphone = Iphone::at(bus_id).ok().flatten();
            unknown_end(task, iphone.and_then(|iphone| iphone.settings().state().ok()))
        }
    }
}

const SET_UP_NOTE: &str = "The iPhone is set up for CarPlay. Unplug it and plug it in again.";
const UNDONE_NOTE: &str = "The CarPlay setup is undone. Unplug the iPhone and plug it in again.";

fn still_running() -> ActionOutcome {
    ActionOutcome::Failed(format!(
        "iPhone: a CarPlay setup or its undoing is still running. Wait a few minutes and press \
         Refresh. If it doesn't end, restart the PC, plug the iPhone in and press \"{UNDO_LABEL}\" \
         if it is there."
    ))
}

/// What to say when a task has ended without a result: what the iPhone's settings, read again, tell.
fn unknown_end(task: Task, state: Option<State>) -> ActionOutcome {
    match (task, state) {
        (Task::SetUp, Some(State::Ready)) => ActionOutcome::DoneWithNote(SET_UP_NOTE.into()),
        (Task::Undo, Some(State::NotSetUp)) => ActionOutcome::DoneWithNote(UNDONE_NOTE.into()),
        (Task::SetUp, Some(State::NotSetUp)) => ActionOutcome::Failed(
            "iPhone: the setup ended without a result, and the iPhone isn't set up. Unplug it and \
             plug it in again."
                .into(),
        ),
        (_, Some(State::Ready | State::Unfinished)) => ActionOutcome::Failed(format!(
            "iPhone: it ended without a result, and not everything is put back. {}.",
            way_back()
        )),
        (_, None) => ActionOutcome::Failed(format!(
            "iPhone: it ended without a result, and the iPhone isn't there. Plug it in again, and \
             press \"{UNDO_LABEL}\" if it is there."
        )),
    }
}

/// Attaches the device at `bus_id` if it is an iPhone that is set up; `None` if it isn't, so that it
/// is `usbipd-win`'s to take.
pub(super) fn attach(
    bus_id: &str,
    carplay: Option<&CarPlay>,
    shutdown: &AtomicBool,
) -> Result<Option<Box<dyn AttachedEndpoint>>, String> {
    let asked = |err: io::Error| format!("Windows doesn't tell whether it is set up: {err}");
    let Some(iphone) = Iphone::at(bus_id).map_err(asked)? else { return Ok(None) };
    if elevation::is_running() {
        return Err("a CarPlay setup or its undoing is still running".into());
    }
    if iphone.settings().state().map_err(asked)? != State::Ready {
        return Ok(None);
    }
    // What the app's start couldn't put back.
    iphone.settings().disarm().map_err(asked)?;
    let carplay = carplay.ok_or("switch the head unit off and on again to use CarPlay")?;
    wait_until_ready(&iphone, shutdown)?;
    let endpoint = IphoneEndpoint::start(Arc::new(iphone), carplay, shutdown)?;
    Ok(Some(Box::new(endpoint)))
}

fn wait_until_ready(iphone: &Iphone, shutdown: &AtomicBool) -> Result<(), String> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match iphone.open() {
            Ok(_) => return Ok(()),
            Err(reason) if Instant::now() >= deadline || shutdown.load(Ordering::SeqCst) => {
                return Err(format!("{reason}. Unplug it and plug it in again"));
            }
            Err(_) => thread::sleep(POLL),
        }
    }
}

/// An attached iPhone: the bridge, and the server it has the iPhone from.
struct IphoneEndpoint {
    bridge: UsbBridge,
    server: PhoneServer,
}

impl IphoneEndpoint {
    fn start(
        phone: Arc<dyn Handset>,
        carplay: &CarPlay,
        shutdown: &AtomicBool,
    ) -> Result<Self, String> {
        let server = PhoneServer::start(phone).map_err(|err| err.to_string())?;
        let role = IphoneRole::Bridged(carplay);
        match UsbBridge::start(server.address(), server.token(), role, shutdown) {
            Ok(bridge) => Ok(Self { bridge, server }),
            Err(err) => Err(server.failure().unwrap_or_else(|| err.to_string())),
        }
    }
}

impl AttachedEndpoint for IphoneEndpoint {
    fn listen_addr(&self) -> SocketAddr {
        self.bridge.listen_addr()
    }

    fn status(&self) -> BridgeStatus {
        match self.bridge.status() {
            // The server knows more than that it didn't give the iPhone.
            BridgeStatus::Detached(reason) => {
                BridgeStatus::Detached(self.server.failure().unwrap_or(reason))
            }
            status => status,
        }
    }

    fn stop(&mut self) {
        self.bridge.stop();
        self.server.stop();
    }
}
