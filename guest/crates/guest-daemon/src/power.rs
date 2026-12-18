//! The machine's reset line, for the emulated components that pull it, and the clock its
//! kernel keeps.

use std::convert::Infallible;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::time::Duration;

/// Resets the machine at once, as a reset line pulled from outside the SoC would: nothing is
/// synced or shut down. `why` goes to the kernel log first, where the console shows it. Returns
/// only if the kernel refuses.
pub fn reset_machine(why: &str) -> io::Result<Infallible> {
    log_to_console(why);
    // SAFETY: reboot(2) takes no pointers; RB_AUTOBOOT restarts the machine.
    unsafe { libc::reboot(libc::RB_AUTOBOOT) };
    Err(io::Error::last_os_error())
}

/// Logs `text`, and puts it in the kernel log too, where the console shows it: for what
/// concerns the whole machine.
pub fn log_to_console(text: &str) {
    crate::log!("{text}");
    if let Ok(mut kmsg) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = kmsg.write_all(format!("<2>{text}\n").as_bytes());
    }
}

/// The kernel's monotonic clock (`CLOCK_MONOTONIC`), the time since boot its drivers stamp
/// events with.
pub fn monotonic_clock() -> Duration {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `now` is a valid timespec to write; CLOCK_MONOTONIC always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}
