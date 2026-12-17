//! The thin unsafe layer: `poll(2)`, which std doesn't wrap.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;

/// What [`wait_readable`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Readable,
    /// The other end is gone (for a virtio port: no host is connected).
    HungUp,
    TimedOut,
}

/// Waits up to `timeout` for `file` to have data.
pub fn wait_readable(file: &File, timeout: Duration) -> io::Result<Readiness> {
    let mut pollfd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let millis = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `pollfd` is a valid, exclusively borrowed array of one element for the call.
    let ready = unsafe { libc::poll(&mut pollfd, 1, millis) };
    match ready {
        ..0 => Err(io::Error::last_os_error()),
        0 => Ok(Readiness::TimedOut),
        // A port without a host reports both: there is nothing to read.
        _ if pollfd.revents & libc::POLLHUP != 0 => Ok(Readiness::HungUp),
        _ if pollfd.revents & libc::POLLIN != 0 => Ok(Readiness::Readable),
        // POLLERR, POLLNVAL: the next read reports the error.
        _ => Ok(Readiness::Readable),
    }
}
