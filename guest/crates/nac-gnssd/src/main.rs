//! nac-gnssd: the emulated GNSS receiver, and the motion its inertial sensors feel.
//!
//! On the unit a SiRFstarV module talks SiRF binary on UART3 (`/dev/ttymxc2`) and is reset and
//! woken through GPIOs by the firmware's power handling; once a second it pulses its time pulse
//! (`/dev/pps_timestamp`) and reports its navigation solution. The kernel's `nac-positioning`
//! driver gives this daemon the UART's far end (`/dev/nac-gnss`), the GPIO controller the lines'
//! (`/dev/nac-gpio`); the daemon is the module ([`nac_gnss::receiver`] is its behaviour):
//!
//! - it follows the SoC's lines (reset, boot mode, ON_OFF) and answers on its own (WAKEUP);
//! - while running, it pulses the time pulse at the start of every second and reports the
//!   epoch shortly after, and answers the SoC's commands;
//! - it reports where the host says the car is (the position link, a virtio serial port), or
//!   a car parked in Germany without a host;
//! - it is the gyroscope and the accelerometer on the first I2C bus (`/dev/nac-i2c-0`), which
//!   feel the car's motion between fixes.
//!
//! It is a `Type=notify` service and reports ready once its wires are set, before the sensor
//! framework that drives the receiver starts. It logs the module's power states and the SoC's
//! commands (`journalctl -u nac-emu-gnss`).

mod lines;
mod sensors;
mod uart;

use std::io;
use std::process::ExitCode;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Instant, SystemTime};

use guest_daemon::{HostEvent, HostPort, log, notify_ready};
use nac_gnss::fix::Fix;
use nac_gnss::motion::{Inertia, Motion};
use nac_gnss::osp::Deframer;
use nac_gnss::protocol::{GuestMessage, HostMessage, VERSION};
use nac_gnss::receiver::{Input, Power, Receiver};
use nac_gnss::schedule::{Due, Schedule};
use nac_image::boot::POSITION_PORT_NAME;

use crate::lines::ReceiverLines;
use crate::sensors::Sensors;
use crate::uart::Uart;

/// What the daemon reacts to.
enum Event {
    /// Bytes the SoC sent on the UART.
    Uart(Vec<u8>),
    /// The SoC drives a level on one of its lines into the module.
    Input(Input, bool),
    Host(HostMessage),
    /// The host went away.
    HostGone,
    /// One of the module's wires failed: the daemon ends (and systemd restarts it).
    Failed(String),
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
    let uart = Uart::open()?;
    let lines = ReceiverLines::open()?;
    let sensors = Sensors::attach(failure(&events, "hosting the sensors' bus"))?;
    listen_to_uart(uart.try_clone()?, events.clone())?;
    let to_daemon = events.clone();
    lines::watch_soc(
        move |input, level| to_daemon.send(Event::Input(input, level)).is_ok(),
        failure(&events, "watching the SoC's lines"),
    )?;
    let to_daemon = events.clone();
    let link = HostPort::open(POSITION_PORT_NAME, move |event| {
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
        let _ = to_daemon.send(event);
    })?;
    // The SoC's lines' levels arrive as the first events.
    let mut module = Module { uart, lines, link, receiver: Receiver::default() };
    module.lines.set(module.receiver.outputs())?;
    module.say_hello();
    // Where the car is and whether the sky is open; under a hidden sky (`BlindFix`) GNSS reports
    // no fix while the inertial sensors keep feeling live motion. Each fix carries its arrival
    // time so inertia divides by the actual elapsed time between compared fixes rather than the
    // 1 Hz time-pulse interval.
    let mut fix = Fix::PARKED;
    let mut fix_at = 0.0;
    let mut last_sampled_at = 0.0;
    let mut sky_open = true;
    let started = Instant::now();
    let mut motion = Motion::default();
    let mut inertia = motion.update(fix_at, &fix);
    sensors.feel(&inertia);
    notify_ready();
    log!("GNSS receiver {} on its wires; the car is at {fix:?}", module.receiver.power());

    let mut deframer = Deframer::default();
    let mut schedule = Schedule::new(Instant::now(), SystemTime::now());
    loop {
        while let Some(due) = schedule.due(Instant::now()) {
            match due {
                Due::TimePulse(_) => {
                    if module.receiver.time_pulse() {
                        module.lines.time_pulse()?;
                    }
                    if fix_at > last_sampled_at {
                        inertia = motion.update(fix_at, &fix);
                        last_sampled_at = fix_at;
                    } else if fix.speed < 0.5 || started.elapsed().as_secs_f64() - fix_at >= 2.0 {
                        inertia = Inertia::AT_REST;
                    }
                    sensors.feel(&inertia);
                }
                Due::Epoch(second) => {
                    let epoch = module.receiver.epoch(second, sky_open.then_some(&fix));
                    module.uart.write(&epoch)?;
                }
            }
        }
        // A timeout is the deadline (the channel stays open: this function holds a sender).
        let Ok(event) =
            inbox.recv_timeout(schedule.deadline().saturating_duration_since(Instant::now()))
        else {
            continue;
        };
        match event {
            Event::Input(input, level) => module.follow(input, level)?,
            Event::Uart(bytes) => {
                for command in deframer.push(&bytes) {
                    module.command(&command)?;
                }
            }
            Event::Host(HostMessage::Hello { .. }) => module.say_hello(),
            Event::Host(HostMessage::Time(host_utc)) => {
                schedule.sync_utc(Instant::now(), host_utc);
            }
            Event::Host(HostMessage::Fix(new)) => {
                if !std::mem::replace(&mut sky_open, true) {
                    log!("satellites in view");
                }
                fix = new;
                fix_at = started.elapsed().as_secs_f64();
            }
            Event::Host(HostMessage::BlindFix(new)) => {
                if std::mem::replace(&mut sky_open, false) {
                    log!("no satellites in view; dead reckoning on inertial sensors");
                }
                fix = new;
                fix_at = started.elapsed().as_secs_f64();
            }
            Event::HostGone => {
                fix.speed = 0.0;
                fix_at = started.elapsed().as_secs_f64();
                last_sampled_at = fix_at;
                motion = Motion::default();
                inertia = Inertia::AT_REST;
                sensors.feel(&inertia);
                log!("the host went away; the car stays where it was");
            }
            Event::Failed(err) => return Err(io::Error::other(err)),
        }
    }
}

/// Reports a wire's failure (`what` failed) to the daemon.
fn failure(events: &Sender<Event>, what: &'static str) -> impl Fn(io::Error) + Send + 'static {
    let events = events.clone();
    move |err| {
        let _ = events.send(Event::Failed(format!("{what}: {err}")));
    }
}

/// The receiver module on its wires.
struct Module {
    uart: Uart,
    lines: ReceiverLines,
    link: Option<HostPort>,
    receiver: Receiver,
}

impl Module {
    /// Follows the SoC's lines: the module's power state, and its own lines.
    fn follow(&mut self, input: Input, level: bool) -> io::Result<()> {
        log!("the SoC drives {input:?} {}", if level { "high" } else { "low" });
        let before = self.receiver.power();
        self.receiver.set_input(input, level);
        self.lines.set(self.receiver.outputs())?;
        if self.receiver.power() != before {
            log!("GNSS receiver {}", self.receiver.power());
            self.tell_host(GuestMessage::Receiver(self.receiver.power()));
        }
        Ok(())
    }

    /// Answers a command from the SoC.
    fn command(&mut self, command: &[u8]) -> io::Result<()> {
        let reply = self.receiver.command(command);
        let answer = if self.receiver.power() != Power::Running {
            "ignored, not running"
        } else if reply.is_empty() {
            "no answer"
        } else {
            "answered"
        };
        let bytes: Vec<String> = command.iter().map(|byte| format!("{byte:02x}")).collect();
        log!("command {}: {answer}", bytes.join(" "));
        self.uart.write(&reply)
    }

    fn say_hello(&self) {
        self.tell_host(GuestMessage::Hello { version: VERSION });
        self.tell_host(GuestMessage::Receiver(self.receiver.power()));
    }

    fn tell_host(&self, message: GuestMessage) {
        if let Some(link) = &self.link {
            link.send(&message.line());
        }
    }
}

/// Passes the bytes the SoC sends on the UART to `events`, on a thread of its own.
fn listen_to_uart(mut uart: Uart, events: Sender<Event>) -> io::Result<()> {
    thread::Builder::new().name("uart".into()).spawn(move || {
        let mut buffer = [0; 1024];
        loop {
            match uart.read(&mut buffer) {
                Ok(read) => {
                    if events.send(Event::Uart(buffer[..read].to_vec())).is_err() {
                        return;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => {
                    let _ = events.send(Event::Failed(format!("reading the UART: {err}")));
                    return;
                }
            }
        }
    })?;
    Ok(())
}
