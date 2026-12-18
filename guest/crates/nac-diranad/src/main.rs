//! nac-diranad: the emulated Dirana3, the unit's AM/FM tuners and audio DSP.
//!
//! On the unit the Dirana3 is a chip on the i.MX's I2C bus 2, with a reset line and a handshake
//! line (its GPIO4) on the SoC's GPIOs. This daemon is its stand-in:
//!
//! - it hosts the bus (the guest kernel's `nac-i2c`) and answers for the chip on it
//!   ([`nac_dirana::chip`]);
//! - it follows the SoC's reset line and drives the chip's handshake line on the GPIO wire as
//!   the chip model says: low while held in reset, low for a moment while it carries out a
//!   control message, high otherwise.
//!
//! At power-on (`nac-diranad power-on`, a power-on program of `nac-init`) it only raises the
//! handshake line, as the chip does before the firmware's boot program first looks at it.
//!
//! It is a `Type=notify` service and reports ready once it hosts the bus. It logs the
//! tuners' frequencies as they change (`journalctl -u nac-emu-dirana`).

use std::io;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use guest_daemon::{GpioWire, I2cHost, context, log, notify_ready};
use nac_dirana::board;
use nac_dirana::chip::{ChipEvent, Dirana};
use nac_dirana::radio::Channel;
use nac_dirana::stations::{self, Band, Station};
use nac_i2c::{Bus, Device, Nack};

/// The stations on air, if not the default list ([`nac_dirana::stations`] has the format).
const STATIONS: &str = "/etc/nac-emu-radio-stations";
/// How long to wait for the SoC's next line change before waiting again.
const WIRE_WAIT: Duration = Duration::from_secs(60);

fn main() -> ExitCode {
    let power_on = std::env::args().nth(1).is_some_and(|arg| arg == "power-on");
    let result = if power_on { power_up() } else { run() };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log!("{err}");
            ExitCode::FAILURE
        }
    }
}

/// The chip powered: its handshake line high (the wire keeps the level once this exits).
fn power_up() -> io::Result<()> {
    let mut wire = GpioWire::open().map_err(context("the GPIO wire"))?;
    wire.drive(board::ready_line(), true)
}

fn run() -> io::Result<()> {
    let wire = GpioWire::open().map_err(context("the GPIO wire"))?;
    let chip = Chip(Arc::new(Mutex::new(State { dirana: Dirana::new(on_air()?), wire })));
    chip.lock().drive_ready()?;
    let mut host = I2cHost::open(board::BUS)?;
    let mut bus = Bus::new();
    bus.attach(board::ADDRESS, Box::new(chip.clone()));
    notify_ready();
    log!("hosting the Dirana3 on I2C bus {} at {:#04x}", board::BUS, board::ADDRESS);

    let reset_chip = chip.clone();
    thread::Builder::new().name("reset".into()).spawn(move || {
        if let Err(err) = follow_reset(&reset_chip) {
            log!("the reset line: {err}");
            std::process::exit(1);
        }
    })?;

    loop {
        let transfer = host.next_transfer()?;
        let answer = bus.transfer(&transfer);
        // A control message makes the chip busy: its line is low as the firmware's transfer
        // returns, and high again right after.
        chip.lock().report()?;
        host.answer(&answer)?;
        let mut state = chip.lock();
        state.dirana.settle();
        state.report()?;
    }
}

/// Follows the SoC's reset line: low holds the chip in reset, high lets it start afresh.
fn follow_reset(chip: &Chip) -> io::Result<()> {
    let reset = board::reset_line();
    let mut wire = GpioWire::open().map_err(context("the GPIO wire"))?;
    loop {
        let Some(record) = wire.next(WIRE_WAIT)? else { continue };
        // Only the SoC drives the line, once it has made it an output.
        if record.line == reset && record.output {
            let mut state = chip.lock();
            if state.dirana.held() == record.level {
                log!("{}", if record.level { "out of reset" } else { "held in reset" });
            }
            state.dirana.hold_reset(!record.level);
            state.report()?;
        }
    }
}

/// The chip and the wire its handshake line is on: every change of the chip's state is
/// reported, and the line driven, under the one lock.
struct State {
    dirana: Dirana,
    wire: GpioWire,
}

impl State {
    /// Drives what the chip's events say and logs the rest.
    fn report(&mut self) -> io::Result<()> {
        for event in self.dirana.take_events() {
            match event {
                ChipEvent::Ready => self.drive_ready()?,
                ChipEvent::Tuned { tuner, channel, station } => log_tuned(tuner, channel, station),
            }
        }
        Ok(())
    }

    fn drive_ready(&mut self) -> io::Result<()> {
        self.wire.drive(board::ready_line(), self.dirana.ready())
    }
}

/// The chip, shared by the bus and the reset line.
#[derive(Clone)]
struct Chip(Arc<Mutex<State>>);

impl Chip {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Device for Chip {
    fn write(&mut self, data: &[u8]) -> Result<(), Nack> {
        self.lock().dirana.write(data)
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), Nack> {
        self.lock().dirana.read(buf)
    }
}

fn log_tuned(tuner: usize, channel: Option<Channel>, station: Option<String>) {
    let station = station.unwrap_or_default();
    match channel {
        Some(Channel { band: Band::Fm, khz }) => {
            log!("tuner {}: {:.2} MHz {station}", tuner + 1, f64::from(khz) / 1000.0)
        }
        Some(Channel { band: Band::Am, khz }) => log!("tuner {}: {khz} kHz {station}", tuner + 1),
        None => log!("tuner {}: off", tuner + 1),
    }
}

/// The stations the chip receives.
fn on_air() -> io::Result<Vec<Station>> {
    let (list, source) = match std::fs::read_to_string(STATIONS) {
        Ok(list) => (list, STATIONS),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            (stations::DEFAULT.to_owned(), "default")
        }
        Err(err) => return Err(context(STATIONS)(err)),
    };
    let stations = stations::parse(&list).map_err(io::Error::other)?;
    log!("{} stations on air ({source})", stations.len());
    Ok(stations)
}
