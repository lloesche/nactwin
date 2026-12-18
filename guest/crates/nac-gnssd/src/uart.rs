//! The receiver's end of its serial line: `/dev/nac-gnss` of the kernel's `nac-positioning`
//! driver, whose other end is the SoC's UART3 (`/dev/ttymxc2`).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};

const DEVICE: &str = "/dev/nac-gnss";

pub struct Uart {
    device: File,
}

impl Uart {
    pub fn open() -> io::Result<Self> {
        let device = OpenOptions::new()
            .read(true)
            .write(true)
            .open(DEVICE)
            .map_err(|err| io::Error::new(err.kind(), format!("{DEVICE}: {err}")))?;
        Ok(Self { device })
    }

    /// Another handle on the same line, for another thread.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self { device: self.device.try_clone()? })
    }

    /// The bytes the SoC sent; waits for some.
    pub fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.device.read(buffer)
    }

    /// Sends bytes to the SoC.
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.device.write_all(bytes)
    }
}
