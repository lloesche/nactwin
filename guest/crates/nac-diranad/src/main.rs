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
use nac_dirana::dsp::{self, Primary};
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
/// Sysfs parameter through which `nac-audio` takes per-stream Q15 playback gains.
const AUDIO_GAIN: &str = "/sys/module/snd_imxesai_sdmamux/parameters/gain";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let result = match (args.next().as_deref(), args.next()) {
        (None, None) => run(),
        (Some("power-on"), None) => power_up(),
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "usage: nac-diranad [power-on]")),
    };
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
    let stations = on_air()?;
    let wire = GpioWire::open().map_err(context("the GPIO wire"))?;
    // Open the reset watcher's wire before spawning its thread and before hosting the bus, so no
    // reset edge can be missed while the thread starts up.
    let reset_wire = GpioWire::open().map_err(context("the GPIO wire"))?;
    let state = State {
        dirana: Dirana::new(stations),
        wire,
        last_ready: None,
        link: None,
        reported: [None; 2],
        primary: None,
        stream_gains: None,
        audio_gain_warned: false,
        stations_from_host: false,
    };
    let chip = Chip(Arc::new(Mutex::new(state)));
    {
        let mut state = chip.lock();
        state.sync_ready()?;
        state.sync_audio_gains();
    }
    let link = open_link(&chip)?;
    {
        let mut state = chip.lock();
        state.link = link;
        state.say_hello();
    }
    let mut bus = Bus::new();
    bus.attach(board::ADDRESS, Box::new(chip.clone()));

    let reset_chip = chip.clone();
    thread::Builder::new().name("reset".into()).spawn(move || {
        if let Err(err) = follow_reset(&reset_chip, reset_wire) {
            log!("the reset line: {err}");
            std::process::exit(1);
        }
    })?;

    // Open the I2C bus host last so the kernel does not accept transfers until every wire, host
    // link and watcher thread is ready.
    let mut host = I2cHost::open(board::BUS)?;
    notify_ready();
    log!("hosting the Dirana3 on I2C bus {} at {:#04x}", board::BUS, board::ADDRESS);

    loop {
        let transfer = host.next_transfer()?;
        let answer = bus.transfer(&transfer);
        // Only the handshake line must drop before the I2C transfer returns (a control message
        // makes the chip busy); defer logging and host-link reports until after `host.answer()`
        // so they do not delay the current I2C reply.
        chip.lock().sync_ready()?;
        host.answer(&answer)?;
        let events = {
            let mut state = chip.lock();
            state.dirana.settle();
            state.report()?
        };
        log_events(events);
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
        let first_from_host = {
            let mut state = chip.lock();
            if hello {
                state.say_hello();
            }
            set.and_then(|stations| state.put_on_air(stations))
        };
        if let Some(count) = first_from_host {
            log!("{count} stations on air (from the host; it updates them as the car moves)");
        }
    })
}

/// Follows the SoC's reset line: low holds the chip in reset, high lets it start afresh.
fn follow_reset(chip: &Chip, mut wire: GpioWire) -> io::Result<()> {
    let reset = board::reset_line();
    loop {
        let Some(record) = wire.next(WIRE_WAIT)? else { continue };
        // Only the SoC drives the line, once it has made it an output.
        if record.line == reset && record.output {
            let (changed, events) = {
                let mut state = chip.lock();
                let changed = state.dirana.held() == record.level;
                state.dirana.hold_reset(!record.level);
                let events = state.report()?;
                (changed, events)
            };
            if changed {
                log!("{}", if record.level { "out of reset" } else { "held in reset" });
            }
            log_events(events);
        }
    }
}

/// The chip, the wire its handshake line is on and the link to the host: every change of the
/// chip's state is reported, the line driven and the host told, under the one lock.
struct State {
    dirana: Dirana,
    wire: GpioWire,
    /// The last handshake level driven onto the GPIO wire.
    last_ready: Option<bool>,
    link: Option<HostPort>,
    /// What the host was last told of each tuner, and of the primary channel.
    reported: [Option<TunerState>; 2],
    primary: Option<Primary>,
    /// The last per-stream Q15 playback gains written to `nac-audio`.
    stream_gains: Option<[u16; dsp::STREAMS.len()]>,
    /// Logged once if the kernel driver's `gain` parameter is unavailable.
    audio_gain_warned: bool,
    /// The host has put stations on air since it last greeted.
    stations_from_host: bool,
}

impl State {
    /// Drives the handshake line whenever the chip's ready state changed.
    fn sync_ready(&mut self) -> io::Result<()> {
        let ready = self.dirana.ready();
        if self.last_ready != Some(ready) {
            self.wire.drive(board::ready_line(), ready)?;
            self.last_ready = Some(ready);
        }
        Ok(())
    }

    /// Drives the handshake line, tells the host of primary and tuner changes, updates `nac-audio`
    /// playback gains, and returns the chip events so the caller can log tuner changes outside the
    /// lock.
    fn report(&mut self) -> io::Result<Vec<ChipEvent>> {
        self.sync_ready()?;
        self.tell_primary();
        self.sync_audio_gains();
        let events = self.dirana.take_events();
        if events.iter().any(|event| matches!(event, ChipEvent::Tuned { .. })) {
            self.tell_tuners();
        }
        Ok(events)
    }

    /// Writes the five calibrated playback gains to `nac-audio` whenever they changed.
    fn sync_audio_gains(&mut self) {
        let gains = self.dirana.stream_gains().map(dsp::to_q15);
        if self.stream_gains == Some(gains) {
            return;
        }
        let line = format!("{} {} {} {} {}\n", gains[0], gains[1], gains[2], gains[3], gains[4]);
        match std::fs::write(AUDIO_GAIN, line) {
            Ok(()) => self.stream_gains = Some(gains),
            Err(err) if !self.audio_gain_warned => {
                self.audio_gain_warned = true;
                log!("audio gains ({AUDIO_GAIN}): {err}");
            }
            Err(_) => {}
        }
    }

    /// The host's stations go on air; returns their count the first time after a greeting so the
    /// caller can log outside the lock.
    fn put_on_air(&mut self, stations: Vec<Station>) -> Option<usize> {
        let count =
            (!std::mem::replace(&mut self.stations_from_host, true)).then_some(stations.len());
        self.dirana.set_stations(stations);
        self.tell_tuners();
        count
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

fn log_events(events: Vec<ChipEvent>) {
    for event in events {
        // `ChipEvent::Ready` is handled by `sync_ready()` so the busy edge is driven before
        // `host.answer()`.
        if let ChipEvent::Tuned { tuner, channel, station } = event {
            log_tuned(tuner, channel, station);
        }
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
