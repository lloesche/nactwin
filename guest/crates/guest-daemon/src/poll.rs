//! The thin unsafe layer: `poll(2)`, which std doesn't wrap.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::time::Duration;

/// What [`wait_readable`], [`wait_writable`] or [`wait_any`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// The file is ready for what was waited for.
    Ready,
    /// The other end is gone (for a virtio port: no host is connected).
    HungUp,
    TimedOut,
}

/// Waits up to `timeout` for `file` to have data.
pub fn wait_readable(file: &File, timeout: Duration) -> io::Result<Readiness> {
    wait(file, libc::POLLIN, timeout)
}

/// Waits up to `timeout` for `file` to take data.
pub fn wait_writable(file: &File, timeout: Duration) -> io::Result<Readiness> {
    wait(file, libc::POLLOUT, timeout)
}

fn wait(file: &File, events: libc::c_short, timeout: Duration) -> io::Result<Readiness> {
    Ok(wait_any(&[Wait { file: file.as_fd(), events }], timeout)?[0])
}

/// One of the things [`wait_any`] waits for.
pub struct Wait<'a> {
    file: BorrowedFd<'a>,
    events: libc::c_short,
}

impl<'a> Wait<'a> {
    /// `file` has data.
    pub fn readable(file: &'a impl AsFd) -> Self {
        Self { file: file.as_fd(), events: libc::POLLIN }
    }

    /// `file` takes data.
    pub fn writable(file: &'a impl AsFd) -> Self {
        Self { file: file.as_fd(), events: libc::POLLOUT }
    }

    /// The sysfs attribute `file` has changed since it was last read.
    pub fn changed(file: &'a impl AsFd) -> Self {
        Self { file: file.as_fd(), events: libc::POLLPRI }
    }
}

/// Waits up to `timeout` for any of `waits`, and says what was found for each.
pub fn wait_any(waits: &[Wait], timeout: Duration) -> io::Result<Vec<Readiness>> {
    let mut polled: Vec<_> = waits
        .iter()
        .map(|wait| libc::pollfd { fd: wait.file.as_raw_fd(), events: wait.events, revents: 0 })
        .collect();
    let millis = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `polled` is a valid, exclusively borrowed array of the length given for the call.
    if unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, millis) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(polled
        .iter()
        .map(|polled| match polled.revents {
            0 => Readiness::TimedOut,
            // A port without a host reports it with whatever else.
            found if found & libc::POLLHUP != 0 => Readiness::HungUp,
            // The events waited for, or POLLERR, POLLNVAL: the next call reports the error.
            _ => Readiness::Ready,
        })
        .collect())
}
