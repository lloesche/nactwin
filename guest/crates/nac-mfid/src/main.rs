//! nac-mfid: the guest's end of the Apple authentication chip on the unit's I2C bus 3.
//!
//! The chip itself is on the host ([`nac_mfi::host`]). This daemon hosts the bus (the guest
//! kernel's `nac-i2c`), passes each of the firmware's transfers on over the chip link
//! ([`nac_mfi::link`], a virtio serial port) and answers with what the host says; it tells the
//! host the level of the chip's reset line too. While no host has a chip connected, every transfer
//! fails as on a bus without the chip.
//!
//! It is a `Type=notify` service and reports ready once it hosts the bus
//! (`journalctl -u nac-emu-mfi`).

use std::io;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use guest_daemon::{GpioWire, HostEvent, HostPort, I2cHost, context, log, notify_ready};
use nac_gpio::Record;
use nac_i2c::{Answer, Transfer};
use nac_image::boot::MFI_PORT_NAME;
use nac_mfi::board;
use nac_mfi::link::{GuestMessage, HostMessage, VERSION, carries};

/// Linux's error for a device that doesn't acknowledge.
const ENXIO: u32 = 6;
/// How long the host may take to answer: less than the second the kernel gives a transfer.
const ANSWER_TIME: Duration = Duration::from_millis(900);
/// How long to wait for the SoC's next line change before waiting again.
const WIRE_WAIT: Duration = Duration::from_secs(60);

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
    let mut wire = GpioWire::open().map_err(context("the GPIO wire"))?;
    // The wire starts with every line's state: the host hears the level as it is.
    let chip = RemoteChip::open(holds_reset(&next_reset(&mut wire)?))?;
    let link = Arc::clone(&chip.link);
    thread::Builder::new().name("reset".into()).spawn(move || {
        loop {
            match next_reset(&mut wire) {
                Ok(record) => lock(&link).set_reset(holds_reset(&record)),
                Err(err) => {
                    log!("the reset line: {err}");
                    std::process::exit(1);
                }
            }
        }
    })?;
    let mut host = I2cHost::open(board::BUS)?;
    notify_ready();
    loop {
        let transfer = host.next_transfer()?;
        host.answer(&chip.transfer(transfer))?;
    }
}

/// The chip's reset line as the wire reports it next.
fn next_reset(wire: &mut GpioWire) -> io::Result<Record> {
    let line = board::reset_line();
    loop {
        if let Some(record) = wire.next(WIRE_WAIT)?.filter(|record| record.line == line) {
            return Ok(record);
        }
    }
}

/// Whether the SoC holds the chip in reset: only while it drives the line low.
fn holds_reset(record: &Record) -> bool {
    record.output && !record.level
}

/// The daemon's side of the link. It is changed and sent on under one lock, so what the host hears
/// is in the order it happened.
struct Link {
    /// `None` on a machine without the port.
    port: Option<HostPort>,
    /// The host has said that a chip is there.
    connected: bool,
    /// The SoC holds the chip in reset.
    held: bool,
}

fn lock(link: &Mutex<Link>) -> MutexGuard<'_, Link> {
    link.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Link {
    fn send(&self, message: &GuestMessage) {
        if let Some(port) = &self.port {
            port.send(&message.line());
        }
    }

    fn greet(&self) {
        self.send(&GuestMessage::Hello { version: VERSION });
        self.send(&GuestMessage::Reset { high: !self.held });
    }

    fn set_reset(&mut self, held: bool) {
        if self.held != held {
            self.held = held;
            self.send(&GuestMessage::Reset { high: !held });
        }
    }

    fn set_connected(&mut self, connected: bool) {
        if self.connected != connected {
            self.connected = connected;
            log!("{}", if connected { "a chip is connected" } else { "the chip has gone" });
        }
    }
}

/// The chip on the host.
struct RemoteChip {
    link: Arc<Mutex<Link>>,
    answers: Receiver<Answer>,
}

impl RemoteChip {
    /// Opens the chip link and greets a host that is there already, as after a restart of this
    /// daemon; `held` is the reset line's state.
    fn open(held: bool) -> io::Result<Self> {
        let link = Arc::new(Mutex::new(Link { port: None, connected: false, held }));
        let (to_transfer, answers) = mpsc::channel();
        let from_host = Arc::clone(&link);
        // What the host says waits for the lock until the port is in place.
        let mut opening = lock(&link);
        opening.port = HostPort::open(MFI_PORT_NAME, move |event| {
            let line = match event {
                HostEvent::HungUp => return lock(&from_host).set_connected(false),
                HostEvent::Line(line) => line,
            };
            let answer = match HostMessage::parse(line) {
                Ok(HostMessage::Hello { version: VERSION }) => return lock(&from_host).greet(),
                Ok(HostMessage::Hello { version }) => {
                    return log!("the host speaks version {version} of the link, not {VERSION}");
                }
                Ok(HostMessage::Chip) => return lock(&from_host).set_connected(true),
                Ok(HostMessage::Done { seq, read }) => Answer::Done { seq, read },
                Ok(HostMessage::Nack { seq }) => Answer::Failed { seq, errno: ENXIO },
                Err(err) => return log!("from the host: {err}"),
            };
            let _ = to_transfer.send(answer);
        })?;
        opening.greet();
        drop(opening);
        Ok(Self { link, answers })
    }

    /// Has the host carry `transfer` out. One without an answer fails, as on a bus without the
    /// chip.
    fn transfer(&self, transfer: Transfer) -> Answer {
        let seq = transfer.seq;
        let refused = Answer::Failed { seq, errno: ENXIO };
        if !carries(&transfer) {
            return refused;
        }
        {
            let link = lock(&self.link);
            if !link.connected {
                return refused;
            }
            link.send(&GuestMessage::Transfer(transfer));
        }
        let deadline = Instant::now() + ANSWER_TIME;
        loop {
            match self.answers.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                // Anything else answers an earlier transfer, too late.
                Ok(answer) if answer.seq() == seq => return answer,
                Ok(_) => {}
                Err(_) => {
                    log!("no answer from the host");
                    return refused;
                }
            }
        }
    }
}
