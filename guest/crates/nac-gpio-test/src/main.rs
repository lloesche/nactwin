//! nac-gpio-test: a smoke test of the guest kernel's GPIOs (the `nac-gpio` driver), both ends of
//! one line: the SoC's through sysfs, as the firmware uses it, and the peripherals' through
//! `/dev/nac-gpio`.
//!
//! ```text
//! nac-gpio-test [line]
//! ```
//!
//! The line (a number or `GPIO1_2`, by default GPIO1_2, which the board leaves unused) must be
//! free: the test exports it and unexports it at the end. It prints each check and fails if one
//! does. See `docs/gpio.md`.

use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::os::fd::AsRawFd;
use std::process::ExitCode;
use std::time::Duration;

use guest_daemon::GpioWire;
use nac_gpio::{LINES, Line, Record};

/// How long a change may take to be reported.
const TIMEOUT: Duration = Duration::from_secs(2);

fn main() -> ExitCode {
    let line = match std::env::args().nth(1).map(|arg| arg.parse::<Line>()) {
        None => Line::new(1, 2).expect("GPIO1_2"),
        Some(Ok(line)) => line,
        Some(Err(err)) => {
            eprintln!("usage: nac-gpio-test [line]: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut failed = 0;
    let mut check = |what: &str, ok: io::Result<bool>| {
        let verdict = match ok {
            Ok(true) => "ok".to_owned(),
            Ok(false) => {
                failed += 1;
                "FAILED".to_owned()
            }
            Err(err) => {
                failed += 1;
                format!("FAILED ({err})")
            }
        };
        println!("{verdict:>6}  {what}");
    };
    if let Err(err) = run(line, &mut check) {
        check("the test ran to its end", Err(err));
    }
    let _ = fs::write("/sys/class/gpio/unexport", line.number().to_string());
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn run(line: Line, check: &mut impl FnMut(&str, io::Result<bool>)) -> io::Result<()> {
    let mut wire = GpioWire::open()?;
    let snapshot = (0..LINES).map(|_| wire.next(TIMEOUT)).collect::<io::Result<Vec<_>>>()?;
    check(
        "a new reader gets every line, as a snapshot",
        Ok(snapshot.iter().enumerate().all(|(number, record)| {
            record.is_some_and(|r| r.snapshot && usize::from(r.line.number()) == number)
        })),
    );

    let sysfs = Sysfs(line);
    fs::write("/sys/class/gpio/export", line.number().to_string())?;
    check("export: the line is held", expect(&mut wire, line, |r| r.requested));

    sysfs.write("direction", "high")?;
    check("output high: the wire sees it", expect(&mut wire, line, |r| r.output && r.level));
    wire.drive(line, false)?;
    check("an output ignores the peripheral", Ok(sysfs.read("value")? == "1"));

    sysfs.write("direction", "in")?;
    check(
        "input: the wire sees the peripheral's low",
        expect(&mut wire, line, |r| !r.output && !r.level),
    );
    wire.drive(line, true)?;
    check("the peripheral drives the input high", Ok(sysfs.read("value")? == "1"));
    check("the wire reports the change", expect(&mut wire, line, |r| r.level));

    sysfs.write("edge", "falling")?;
    let mut value = File::open(sysfs.path("value"))?;
    let mut text = String::new();
    value.read_to_string(&mut text)?;
    wire.drive(line, false)?;
    check("a falling edge wakes poll()", wait_priority(&value));
    text.clear();
    value.rewind()?;
    value.read_to_string(&mut text)?;
    check("and the value reads low", Ok(text.trim() == "0"));
    check("the wire reports it", expect(&mut wire, line, |r| !r.level));
    sysfs.write("edge", "none")?;

    fs::write("/sys/class/gpio/unexport", line.number().to_string())?;
    check("unexport: the line is free", expect(&mut wire, line, |r| !r.requested));
    Ok(())
}

/// The line's sysfs attributes.
struct Sysfs(Line);

impl Sysfs {
    fn path(&self, attribute: &str) -> String {
        format!("/sys/class/gpio/gpio{}/{attribute}", self.0.number())
    }

    fn read(&self, attribute: &str) -> io::Result<String> {
        Ok(fs::read_to_string(self.path(attribute))?.trim().to_owned())
    }

    fn write(&self, attribute: &str, value: &str) -> io::Result<()> {
        fs::write(self.path(attribute), value)
    }
}

/// Whether the wire's next record of `line` (other lines' are skipped) satisfies `holds`.
fn expect(wire: &mut GpioWire, line: Line, holds: impl Fn(&Record) -> bool) -> io::Result<bool> {
    while let Some(record) = wire.next(TIMEOUT)? {
        if record.line == line {
            return Ok(holds(&record));
        }
    }
    Ok(false)
}

/// Waits for sysfs to signal an edge on `value` (`POLLPRI`).
fn wait_priority(value: &File) -> io::Result<bool> {
    let mut pollfd = libc::pollfd { fd: value.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
    let millis = TIMEOUT.as_millis() as libc::c_int;
    // SAFETY: `pollfd` is a valid, exclusively borrowed array of one element for the call.
    match unsafe { libc::poll(&mut pollfd, 1, millis) } {
        ..0 => Err(io::Error::last_os_error()),
        ready => Ok(ready > 0 && pollfd.revents & libc::POLLPRI != 0),
    }
}
