//! The peripherals' end of the SoC's GPIO lines: `/dev/nac-gpio` of the guest kernel's
//! `nac-gpio` driver (see `docs/gpio.md`).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::time::Duration;

use nac_gpio::{Line, Record, WIRE_DEVICE};

use crate::poll::{Readiness, wait_readable};

/// The wire: what the SoC does with its lines, and the levels the peripheral drives.
///
/// A new wire first reads a snapshot of every line, then each change, in order.
pub struct GpioWire {
    device: File,
    /// Records read but not yet returned.
    pending: Vec<Record>,
}

impl GpioWire {
    pub fn open() -> io::Result<Self> {
        let device = OpenOptions::new().read(true).write(true).open(WIRE_DEVICE)?;
        Ok(Self { device, pending: Vec::new() })
    }

    /// Sets the level the peripheral drives on `line`: what the SoC reads while the line is an
    /// input.
    pub fn drive(&mut self, line: Line, level: bool) -> io::Result<()> {
        self.device.write_all(&Record::drive(line, level).encode())
    }

    /// The next record, waiting up to `timeout` for one; `None` when none came.
    pub fn next(&mut self, timeout: Duration) -> io::Result<Option<Record>> {
        if self.pending.is_empty() {
            if wait_readable(&self.device, timeout)? == Readiness::TimedOut {
                return Ok(None);
            }
            self.fill()?;
        }
        Ok(self.pending.pop())
    }

    /// Reads what the device has, in reverse into `pending`, so that `pop` keeps the order.
    fn fill(&mut self) -> io::Result<()> {
        let mut buffer = [0; 64 * Record::SIZE];
        let read = self.device.read(&mut buffer)?;
        let records = buffer[..read].as_chunks::<{ Record::SIZE }>().0.iter().map(|&bytes| {
            Record::decode(bytes)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed GPIO record"))
        });
        let mut records = records.collect::<io::Result<Vec<_>>>()?;
        records.reverse();
        self.pending = records;
        Ok(())
    }
}
