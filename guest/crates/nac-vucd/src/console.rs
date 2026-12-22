//! The size of the terminal on the debug console.
//!
//! A serial line doesn't carry it, so programs on the console would assume 80x24. The host
//! reports its terminal's size over the VUC link (`console <rows> <cols>`), and this module sets
//! it on the console's tty, which tells the program in the foreground (`SIGWINCH`), as a
//! terminal emulator does with its own tty. The console is no part of the VUC: the link only
//! carries the size.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

/// The system console, which is the debug console's UART. Unlike the UART's own node, it stays
/// usable when a login on it ends.
const CONSOLE: &str = "/dev/console";

/// The console's tty, held open: the kernel forgets the size when nobody has it open.
pub struct Console {
    tty: File,
}

impl Console {
    pub fn open() -> io::Result<Self> {
        let tty = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(CONSOLE)?;
        Ok(Self { tty })
    }

    pub fn set_size(&self, rows: u16, cols: u16) -> io::Result<()> {
        let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: the descriptor is open, and TIOCSWINSZ only reads the `winsize` it is given.
        if unsafe { libc::ioctl(self.tty.as_raw_fd(), libc::TIOCSWINSZ as _, &size) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
