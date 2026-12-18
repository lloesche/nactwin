//! The SoC's lifesign and state lines, as the VUC sees them.
//!
//! The kernel's watchdog proxy (`emu/kernel/conti-watchdog.patch`) drives them as outputs on the
//! SoC's GPIOs, at the unit's numbers; the VUC is on the other end of the wire
//! ([`GpioWire`]). The watch over them is [`nac_vuc::lifesign`].

use std::fs;
use std::io;
use std::thread;
use std::time::Duration;

use guest_daemon::{GpioWire, log, monotonic_clock};
use nac_gpio::{Line, Record, named_line};
use nac_vuc::lifesign::{SocState, parse_timestamp};

/// The kernel's record of the lifesign's last rising edge.
const TIMESTAMP: &str = "/sys/class/misc/watchdog/device/timestamp";

/// A change on the lines.
pub enum LineEvent {
    Lifesign(bool),
    State(SocState),
}

/// The lines, by the names the board's table gives them.
struct Lines {
    lifesign: Line,
    state1: Line,
    state2: Line,
}

impl Lines {
    fn of_the_board() -> io::Result<Self> {
        let line = |name| {
            named_line(name)
                .map(|named| named.line)
                .ok_or_else(|| io::Error::other(format!("no GPIO line {name}")))
        };
        Ok(Self {
            lifesign: line("watchdog-lifesign")?,
            state1: line("watchdog-state1")?,
            state2: line("watchdog-state2")?,
        })
    }
}

/// How long ago the lifesign last rose, by the kernel's record, if it can be read.
pub fn last_rise() -> Option<Duration> {
    let text = fs::read_to_string(TIMESTAMP).inspect_err(|err| log!("{TIMESTAMP}: {err}")).ok()?;
    Some(monotonic_clock().saturating_sub(parse_timestamp(&text)?))
}

/// Watches the lines while the SoC drives them, calling `event` with their levels: first as
/// they are, then with every change.
pub fn watch(event: impl Fn(LineEvent) + Send + 'static) -> io::Result<()> {
    let lines = Lines::of_the_board()?;
    let mut wire = GpioWire::open()?;
    thread::Builder::new().name("lifesign".to_owned()).spawn(move || {
        let mut state = StateLines::default();
        loop {
            match wire.next(Duration::from_secs(3600)) {
                Ok(Some(record)) if record.output => {
                    if record.line == lines.lifesign {
                        event(LineEvent::Lifesign(record.level));
                    } else if let Some(soc) = state.update(&lines, &record) {
                        event(LineEvent::State(soc));
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    log!("watching the lifesign: {err}");
                    return;
                }
            }
        }
    })?;
    Ok(())
}

/// The state lines' levels, and the state they last showed.
#[derive(Default)]
struct StateLines {
    state1: bool,
    state2: bool,
    shown: Option<SocState>,
}

impl StateLines {
    /// A level the SoC drives; the state the lines now show, if it is a new one.
    fn update(&mut self, lines: &Lines, record: &Record) -> Option<SocState> {
        if record.line == lines.state1 {
            self.state1 = record.level;
        } else if record.line == lines.state2 {
            self.state2 = record.level;
        } else {
            return None;
        }
        let soc = SocState::from_lines(self.state1, self.state2)?;
        (self.shown != Some(soc)).then(|| *self.shown.insert(soc))
    }
}
