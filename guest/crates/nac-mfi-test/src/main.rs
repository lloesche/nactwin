//! nac-mfi-test: asks the Apple authentication chip on `/dev/i2c-3` for its certificate and for
//! signatures, with the accesses the firmware's library makes.
//!
//! ```text
//! nac-mfi-test <folder>
//! ```
//!
//! It writes `certificate.p7b`, and for a challenge of 32 bytes and one of 20 `challenge-<n>.bin`
//! and `signature-<n>.bin`, into the folder, to be verified with any tool. The reset line must be
//! free: the test exports it and unexports it at the end. See `docs/carplay-chip.md`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

use guest_daemon::context;
use nac_mfi::board;

/// i2c-dev's request to address a device with plain reads and writes.
const I2C_SLAVE: libc::Ioctl = 0x0703;
const PAGE: usize = 128;

fn main() -> ExitCode {
    let Some(folder) = std::env::args().nth(1) else {
        eprintln!("usage: nac-mfi-test <folder>");
        return ExitCode::FAILURE;
    };
    let result = run(Path::new(&folder));
    let _ = fs::write("/sys/class/gpio/unexport", board::reset_line().number().to_string());
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nac-mfi-test: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(folder: &Path) -> io::Result<()> {
    reset()?;
    let mut chip = Chip::open()?;
    println!("registers 0 to 5: {:02x?}", chip.read(0x00, 9)?);

    let length = chip.read_length(0x30)?;
    let mut certificate = Vec::new();
    for register in 0x31.. {
        let left = length - certificate.len();
        if left == 0 {
            break;
        }
        certificate.extend(chip.read(register, left.min(PAGE))?);
    }
    println!("certificate: {length} bytes");
    fs::write(folder.join("certificate.p7b"), certificate)?;

    let mut random = File::open("/dev/urandom")?;
    for size in [32, 20] {
        let mut challenge = vec![0; size];
        random.read_exact(&mut challenge)?;
        let signature = chip.sign(&challenge)?;
        println!("challenge of {size} bytes: signature of {} bytes", signature.len());
        fs::write(folder.join(format!("challenge-{size}.bin")), challenge)?;
        fs::write(folder.join(format!("signature-{size}.bin")), signature)?;
    }
    Ok(())
}

/// Resets the chip over its GPIO.
fn reset() -> io::Result<()> {
    let line = board::reset_line().number();
    let gpio = format!("/sys/class/gpio/gpio{line}");
    if !Path::new(&gpio).exists() {
        fs::write("/sys/class/gpio/export", line.to_string()).map_err(context("the reset line"))?;
    }
    fs::write(format!("{gpio}/direction"), "out")?;
    fs::write(format!("{gpio}/value"), "0")?;
    sleep(Duration::from_millis(10));
    fs::write(format!("{gpio}/value"), "1")?;
    sleep(Duration::from_millis(100));
    Ok(())
}

struct Chip(File);

impl Chip {
    fn open() -> io::Result<Self> {
        let path = format!("/dev/i2c-{}", board::BUS);
        let bus = OpenOptions::new().read(true).write(true).open(&path).map_err(context(&path))?;
        // SAFETY: I2C_SLAVE takes the address as a value; it accesses no memory of ours.
        let result =
            unsafe { libc::ioctl(bus.as_raw_fd(), I2C_SLAVE, libc::c_ulong::from(board::ADDRESS)) };
        if result < 0 { Err(io::Error::last_os_error()) } else { Ok(Self(bus)) }
    }

    fn read(&mut self, register: u8, len: usize) -> io::Result<Vec<u8>> {
        let what = format!("reading register {register:#04x}");
        self.0.write_all(&[register]).map_err(context(&what))?;
        sleep(Duration::from_millis(10));
        let mut data = vec![0; len];
        self.0.read_exact(&mut data).map_err(context(&what))?;
        Ok(data)
    }

    fn read_length(&mut self, register: u8) -> io::Result<usize> {
        let length = self.read(register, 2)?;
        Ok(usize::from(u16::from_be_bytes([length[0], length[1]])))
    }

    fn sign(&mut self, challenge: &[u8]) -> io::Result<Vec<u8>> {
        let length = (challenge.len() as u16).to_be_bytes();
        self.0.write_all(&[&[0x20], &length[..], challenge].concat())?;
        self.0.write_all(&[0x10, 1])?;
        sleep(Duration::from_millis(500));
        let status = self.read(0x10, 1)?[0];
        if status != 0x10 {
            let error = self.read(0x05, 1)?[0];
            return Err(io::Error::other(format!("status {status:#04x}, error {error}")));
        }
        let length = self.read_length(0x11)?;
        self.read(0x12, length)
    }
}
