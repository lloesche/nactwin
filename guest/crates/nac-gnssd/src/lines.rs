//! The receiver's GPIO lines, on the emulated SoC's GPIO controller (`/dev/nac-gpio`, see
//! `docs/gpio.md`): the SoC drives reset, ON_OFF and boot mode, the receiver WAKEUP and its
//! time pulse.

use std::io;
use std::thread;
use std::time::Duration;

use guest_daemon::GpioWire;
use nac_gnss::receiver::{Input, Outputs};
use nac_gpio::{Line, named_line};

/// How long to wait for a line to change before looking again.
const IDLE: Duration = Duration::from_secs(3600);

/// The board's line called `name` (`nac_gpio::UNIT_LINES`).
fn line(name: &str) -> Line {
    named_line(name).unwrap_or_else(|| panic!("the board has no line {name:?}")).line
}

/// The receiver's own lines.
pub struct ReceiverLines {
    wire: GpioWire,
    wakeup: Line,
    time_pulse: Line,
}

impl ReceiverLines {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            wire: GpioWire::open()?,
            wakeup: line("gnss-wakeup"),
            time_pulse: line("gnss-pps"),
        })
    }

    pub fn set(&mut self, outputs: Outputs) -> io::Result<()> {
        self.wire.drive(self.wakeup, outputs.wakeup)
    }

    /// One pulse of the time pulse line; the SoC's driver takes its falling edge.
    pub fn time_pulse(&mut self) -> io::Result<()> {
        self.wire.drive(self.time_pulse, true)?;
        self.wire.drive(self.time_pulse, false)
    }
}

/// Passes each level the SoC drives on its lines into the receiver to `changed`, on a thread
/// of its own, until it returns false: first their levels now, then every change, in order. A
/// line the SoC doesn't drive is low (the receiver's inputs are pulled down). The levels now
/// come as changes from low: a daemon restarted while ON_OFF is high takes that as the pulse
/// that woke the module, so a running receiver goes on running. A failure ends the watch,
/// reported to `failed`.
pub fn watch_soc(
    changed: impl Fn(Input, bool) -> bool + Send + 'static,
    failed: impl Fn(io::Error) + Send + 'static,
) -> io::Result<()> {
    let mut wire = GpioWire::open()?;
    let inputs = [
        (line("gnss-on-off"), Input::OnOff),
        (line("gnss-reset"), Input::Reset),
        (line("gnss-boot"), Input::Boot),
    ];
    thread::Builder::new().name("soc-lines".into()).spawn(move || {
        loop {
            let record = match wire.next(IDLE) {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                Err(err) => {
                    failed(err);
                    return;
                }
            };
            if let Some(&(_, input)) = inputs.iter().find(|(line, _)| *line == record.line)
                && !changed(input, record.output && record.level)
            {
                return;
            }
        }
    })?;
    Ok(())
}
