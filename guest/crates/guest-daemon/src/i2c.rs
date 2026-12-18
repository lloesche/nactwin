//! The devices' end of an I2C bus: `/dev/nac-i2c-<bus>` of the guest kernel's `nac-i2c` driver
//! (see `docs/i2c.md`). The firmware's transfers on the bus arrive there one at a time, each
//! waiting for its answer.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};

use nac_i2c::{Answer, MAX_RECORD, Transfer};

use crate::{context, log};

/// The host of one bus: the transfers its devices are to answer.
pub struct I2cHost {
    bus: u8,
    device: File,
    buffer: Vec<u8>,
}

impl I2cHost {
    /// Hosts bus `bus` (one host per bus).
    pub fn open(bus: u8) -> io::Result<Self> {
        let path = format!("/dev/nac-i2c-{bus}");
        let device =
            OpenOptions::new().read(true).write(true).open(&path).map_err(context(&path))?;
        Ok(Self { bus, device, buffer: vec![0; MAX_RECORD] })
    }

    /// The next transfer, waiting for one. A record that can't be read is logged and skipped:
    /// the kernel fails that transfer once its time is up, as a device that doesn't answer
    /// would. Only the device host failing is an error.
    pub fn next_transfer(&mut self) -> io::Result<Transfer> {
        loop {
            let read = match self.device.read(&mut self.buffer) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                read => read?,
            };
            match Transfer::parse(&self.buffer[..read]) {
                Ok(transfer) => return Ok(transfer),
                Err(err) => log!("i2c-{}: skipping a transfer: {err}", self.bus),
            }
        }
    }

    /// Answers the transfer last returned. An answer that comes too late, the kernel having
    /// failed the transfer when its time was up (a guest under load), is logged and dropped: the
    /// next transfer is answered in time again.
    pub fn answer(&mut self, answer: &Answer) -> io::Result<()> {
        match self.device.write_all(&answer.encode()) {
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => {
                log!("i2c-{}: answered too late, the transfer has timed out", self.bus);
                Ok(())
            }
            written => written,
        }
    }
}
