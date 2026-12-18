//! The chip's GPIO lines, on the emulated SoC's GPIO controller (`/dev/nac-gpio`, see
//! `docs/gpio.md`): the SoC drives the chip's reset line (`csr_chip_power` raises it to power
//! the chip up), and the chip raises its ready line once it is up. The emulated chip is up as
//! soon as it is out of reset.

use std::io;
use std::thread;
use std::time::Duration;

use guest_daemon::GpioWire;
use nac_gpio::{Line, named_line};

/// How long to wait for a line to change before looking again.
const IDLE: Duration = Duration::from_secs(3600);

/// The board's line called `name` (`nac_gpio::UNIT_LINES`).
fn line(name: &str) -> Line {
    named_line(name).unwrap_or_else(|| panic!("the board has no line {name:?}")).line
}

/// Keeps the ready line at the level the SoC drives the reset line to, on a thread of its own:
/// first as it is now, then at every change. A failure ends it, reported to `failed`.
pub fn follow_reset(failed: impl Fn(io::Error) + Send + 'static) -> io::Result<()> {
    let mut wire = GpioWire::open()?;
    let (reset, ready) = (line("csr-reset"), line("csr-ready"));
    thread::Builder::new().name("chip lines".into()).spawn(move || {
        loop {
            let record = match wire.next(IDLE) {
                Ok(Some(record)) if record.line == reset => record,
                Ok(_) => continue,
                Err(err) => return failed(err),
            };
            // An undriven reset line is low: the chip stays in reset.
            if let Err(err) = wire.drive(ready, record.output && record.level) {
                return failed(err);
            }
        }
    })?;
    Ok(())
}
