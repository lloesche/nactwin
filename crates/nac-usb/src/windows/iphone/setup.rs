//! Setting an iPhone up for CarPlay, once, and undoing it. Both run with administrator rights.
//!
//! The iPhone's settings ([`Settings`]) are changed first, so that Windows has its multiplexor. That
//! gets WinUSB, and through it the iPhone is asked for its CarPlay mode, as each time CarPlay
//! starts: only there are the network interfaces, which get WinUSB too. A setup that fails is undone
//! at once.

use std::panic::{AssertUnwindSafe, catch_unwind};

use nac_link::Stop;

use super::phone::{MUX, NETWORKS};
use super::server::{Handset, Switch};
use super::settings::{Settings, State};

/// The button that undoes a setup.
pub(super) const UNDO_LABEL: &str = "Undo CarPlay setup";

/// What the user can do when something isn't put back.
pub(super) fn way_back() -> String {
    format!("Unplug the iPhone, plug it in again and press \"{UNDO_LABEL}\" again")
}

/// The iPhone and what an administrator can do with it.
pub(super) trait Workbench {
    fn phone(&self) -> &dyn Handset;
    fn settings(&self) -> &Settings;
    /// The index of the first configuration with the multiplexor at interface [`MUX`].
    fn mux_index(&self) -> Result<u32, String>;
    /// Has the iPhone leave and come back in its ordinary mode, with Windows done with it.
    fn restart(&self) -> Result<(), String>;
    /// Waits until Windows has chosen the drivers of the interfaces the iPhone has now.
    fn settle(&self);
    /// Gives an interface, which is there, the WinUSB driver, and waits until it is offered to us.
    fn give_winusb(&self, interface: u8) -> Result<(), String>;
    /// Has Windows choose an interface's driver by itself again, if we have chosen it.
    fn take_winusb(&self, interface: u8) -> Result<(), String>;
    /// Waits a moment between two looks at the iPhone.
    fn pause(&self);
}

/// How a setup or its undoing ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Completion {
    Done,
    /// All is set, but the iPhone has to be plugged in anew.
    Replug,
}

/// Sets the iPhone up. If that fails, everything is put back and the reason returned.
pub(super) fn set_up(bench: &dyn Workbench) -> Result<Completion, String> {
    match bench.settings().state().map_err(|err| err.to_string())? {
        State::NotSetUp => {}
        State::Ready => return Ok(Completion::Done),
        State::Unfinished => return Err("an earlier setup has to be undone first".into()),
    }
    // Undone after a panic too.
    let attempt = catch_unwind(AssertUnwindSafe(|| attempt(bench)));
    let reason = match attempt {
        Ok(Ok(())) => {
            // The setup is complete whether or not this works.
            return Ok(restart(bench));
        }
        Ok(Err(reason)) => reason,
        Err(_) => "an internal error".to_owned(),
    };
    log::warn!("iPhone: the setup failed, undoing it: {reason}");
    if matches!(bench.settings().state(), Ok(State::NotSetUp)) {
        return Err(reason);
    }
    match undo(bench) {
        Ok(Completion::Done) => Err(reason),
        Ok(Completion::Replug) => {
            Err(format!("{reason}. Everything is put back; unplug the iPhone and plug it in again"))
        }
        Err(err) => Err(format!("{reason}. Not everything could be put back: {err}")),
    }
}

fn attempt(bench: &dyn Workbench) -> Result<(), String> {
    let settings = bench.settings();
    let index = bench.mux_index()?;
    settings.apply(index).map_err(|err| format!("its settings can't be changed: {err}"))?;
    log::info!("iPhone: Windows is set to select the configuration at index {index}");
    bench.restart()?;
    bench.give_winusb(MUX)?;
    enter_carplay_mode(bench)?;
    for interface in NETWORKS {
        bench.give_winusb(interface)?;
    }
    settings.complete().map_err(|err| format!("its settings can't be changed: {err}"))
}

fn enter_carplay_mode(bench: &dyn Workbench) -> Result<(), String> {
    let phone = bench.phone();
    let functions = phone.open()?;
    let before = phone.device().ok_or("the iPhone isn't there")?;
    let mut switch = Switch::request(phone, &*functions, before, &Stop::new())
        .map_err(|err| format!("its settings can't be changed: {err}"))?;
    drop(functions);
    loop {
        if let Some(outcome) = switch.outcome(phone) {
            // Windows' choice goes back before it is waited for.
            drop(switch);
            bench.settle();
            return outcome.map_err(|reason| format!("{reason}; unplug it and plug it in again"));
        }
        bench.pause();
    }
}

/// Puts everything back and restarts the iPhone, also if a part of it fails: with the rest back it
/// may well start. The reason ends with what the user can do.
pub(super) fn undo(bench: &dyn Workbench) -> Result<Completion, String> {
    let result = put_back(bench);
    // Only now: Windows can't start the iPhone with settings made for its CarPlay mode.
    let completion = restart(bench);
    match result {
        Ok(()) => Ok(completion),
        Err(reason) => Err(format!("{reason}. {}", way_back())),
    }
}

/// Each part is tried even if another fails; what was saved is kept until all of it has worked, so
/// that it can be tried again.
fn put_back(bench: &dyn Workbench) -> Result<(), String> {
    let settings = bench.settings();
    let mut failures: Vec<_> = settings.restore().err().into_iter().collect();
    for interface in [MUX].into_iter().chain(NETWORKS) {
        if let Err(err) = bench.take_winusb(interface) {
            failures.push(format!("interface {interface}: {err}"));
        }
    }
    if !failures.is_empty() {
        return Err(failures.join("; "));
    }
    settings.forget().map_err(|err| format!("what was saved can't be deleted: {err}"))?;
    log::info!("iPhone: its settings and drivers are as they were");
    Ok(())
}

fn restart(bench: &dyn Workbench) -> Completion {
    match bench.restart() {
        Ok(()) => Completion::Done,
        Err(err) => {
            log::warn!("iPhone: {err}");
            Completion::Replug
        }
    }
}
