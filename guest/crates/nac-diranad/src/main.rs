//! nac-diranad: the emulated Dirana3, the unit's AM/FM tuners and audio DSP.
//!
//! On the unit the Dirana3 is a chip on the i.MX's I2C bus 2, with a reset line and a handshake
//! line (its GPIO4) on the SoC's GPIOs. This daemon is its stand-in:
//!
//! - it hosts the bus (the guest kernel's `nac-i2c`) and answers for the chip on it
//!   ([`nac_dirana::chip`]);
//! - it follows the SoC's reset line and drives the chip's handshake line on the GPIO wire as
//!   the chip model says: low while held in reset, low for a moment while it carries out a
//!   control message, high otherwise;
//! - its tuners receive what the host says is on air where the car is (the radio link,
//!   [`nac_dirana::link`], a virtio serial port), or a built-in list without a host; it tells
//!   the host what the tuners are on and how the audio DSP passes the first one's sound on
//!   ([`nac_dirana::dsp`]), which the host plays.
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

use guest_daemon::{GpioWire, HostEvent, HostPort, I2cHost, context, log, notify_ready};
use nac_dirana::board;
use nac_dirana::chip::{ChipEvent, Dirana};
use nac_dirana::dsp::Primary;
use nac_dirana::link::{GuestMessage, HostMessage, Reception, TunerState, VERSION};
use nac_dirana::radio::Channel;
use nac_dirana::stations::{self, Band, Station};
use nac_i2c::{Bus, Device, Nack};
use nac_image::boot::RADIO_PORT_NAME;

/// The stations on air without a host, if not the built-in list ([`nac_dirana::stations`] has
/// the format).
const STATIONS: &str = "/etc/nac-emu-radio-stations";
/// How long to wait for the SoC's next line change before waiting again.
const WIRE_WAIT: Duration = Duration::from_secs(60);
/// How much a tuner's SNR changes before the host is told again (dB).
const SNR_REPORT_STEP: f32 = 1.0;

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
    let state = State {
        dirana: Dirana::new(on_air()?),
        wire,
        link: None,
        reported: [None; 2],
        primary: None,
        stations_from_host: false,
    };
    let chip = Chip(Arc::new(Mutex::new(state)));
    chip.lock().drive_ready()?;
    let link = open_link(&chip)?;
    {
        let mut state = chip.lock();
        state.link = link;
        state.say_hello();
    }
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

/// Opens the radio link: the stations the host sends go on air as each set is complete.
fn open_link(chip: &Chip) -> io::Result<Option<HostPort>> {
    let chip = chip.clone();
    let reception = Mutex::new(Reception::default());
    HostPort::open(RADIO_PORT_NAME, move |event| {
        let mut reception = reception.lock().unwrap_or_else(PoisonError::into_inner);
        let message = match event {
            HostEvent::HungUp => {
                reception.reset();
                log!("the host went away; what it put on air stays");
                return;
            }
            HostEvent::Line(line) => match HostMessage::parse(line) {
                Ok(Some(message)) => message,
                Ok(None) => return,
                Err(err) => {
                    log!("from the host: {err}");
                    return;
                }
            },
        };
        let hello = matches!(message, HostMessage::Hello { .. });
        let set = reception.take(message);
        let mut state = chip.lock();
        if hello {
            state.say_hello();
        }
        if let Some(stations) = set {
            state.put_on_air(stations);
        }
    })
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

/// The chip, the wire its handshake line is on and the link to the host: every change of the
/// chip's state is reported, the line driven and the host told, under the one lock.
struct State {
    dirana: Dirana,
    wire: GpioWire,
    link: Option<HostPort>,
    /// What the host was last told of each tuner, and of the primary channel.
    reported: [Option<TunerState>; 2],
    primary: Option<Primary>,
    /// The host has put stations on air since it last greeted.
    stations_from_host: bool,
}

impl State {
    /// Drives what the chip's events say, logs the rest, and tells the host of a change of the
    /// primary channel.
    fn report(&mut self) -> io::Result<()> {
        self.tell_primary();
        for event in self.dirana.take_events() {
            match event {
                ChipEvent::Ready => self.drive_ready()?,
                ChipEvent::Tuned { tuner, channel, station } => {
                    log_tuned(tuner, channel, station);
                    self.tell_tuners();
                }
            }
        }
        Ok(())
    }

    fn drive_ready(&mut self) -> io::Result<()> {
        self.wire.drive(board::ready_line(), self.dirana.ready())
    }

    /// The host's stations go on air.
    fn put_on_air(&mut self, stations: Vec<Station>) {
        if !std::mem::replace(&mut self.stations_from_host, true) {
            log!(
                "{} stations on air (from the host; it updates them as the car moves)",
                stations.len()
            );
        }
        self.dirana.set_stations(stations);
        self.tell_tuners();
    }

    fn say_hello(&mut self) {
        self.tell(GuestMessage::Hello { version: VERSION });
        self.stations_from_host = false;
        self.reported = [None; 2];
        self.primary = None;
        self.tell_tuners();
        self.tell_primary();
    }

    /// Tells the host how the primary channel passes the first tuner's sound on, if that
    /// changed.
    fn tell_primary(&mut self) {
        let primary = self.dirana.primary();
        if self.primary != Some(primary) {
            self.primary = Some(primary);
            self.tell(GuestMessage::Primary(primary));
        }
    }

    /// Tells the host what each tuner receives, where that changed.
    fn tell_tuners(&mut self) {
        for tuner in 0..self.reported.len() {
            let now = tuner_state(&self.dirana, tuner);
            if !self.reported[tuner].is_some_and(|before| same(before, now)) {
                self.reported[tuner] = Some(now);
                self.tell(GuestMessage::Tuner { tuner, state: now });
            }
        }
    }

    fn tell(&self, message: GuestMessage) {
        if let Some(link) = &self.link {
            link.send(&message.line());
        }
    }
}

/// What tuner `tuner` receives.
fn tuner_state(dirana: &Dirana, tuner: usize) -> TunerState {
    let tuner = &dirana.tuners()[tuner];
    TunerState { channel: tuner.channel(), snr: tuner.reception().and_then(|r| r.snr()) }
}

/// Whether two reports of a tuner say the same, near enough.
fn same(a: TunerState, b: TunerState) -> bool {
    a.channel == b.channel
        && match (a.snr, b.snr) {
            (Some(a), Some(b)) => (a - b).abs() < SNR_REPORT_STEP,
            (a, b) => a.is_none() && b.is_none(),
        }
}

/// The chip, shared by the bus, the reset line and the host link.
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

/// The stations the chip receives until the host says otherwise.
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
