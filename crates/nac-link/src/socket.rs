//! Reads and writes on a TCP stream that wait only so long, without the socket's own timeouts.
//!
//! On Windows, a blocking call that runs into the socket's receive or send timeout
//! (`TcpStream::set_read_timeout`, `set_write_timeout`) leaves the connection in an undefined
//! state: data that arrives in that moment can be lost, and nobody learns how much of a write went
//! out. That is fine for a connection that is given up then, but not for one that is used on. Here,
//! the wait is for the socket to become ready, which takes nothing from it, and only then comes the
//! read or write, which has no need to wait. The stream's own timeouts are neither used nor changed.
//!
//! This is the only place in the crate with `unsafe`: the system calls in `sys`.

use std::io::{self, Read};
use std::net::TcpStream;
use std::time::Duration;

/// Reads what has arrived on `stream` as soon as there is something: `Some(0)` at its end, `None`
/// if nothing came within `limit`. A signal may end the wait early.
pub fn read_within(
    mut stream: &TcpStream,
    buf: &mut [u8],
    limit: Duration,
) -> io::Result<Option<usize>> {
    if !sys::wait(stream, sys::READABLE, limit)? {
        return Ok(None);
    }
    unless_not_ready(stream.read(buf))
}

/// Writes as much of `buf` as `stream` takes at once, as soon as it takes any: `None` if it took
/// nothing within `limit`. A signal may end the wait early.
pub fn write_within(stream: &TcpStream, buf: &[u8], limit: Duration) -> io::Result<Option<usize>> {
    if !sys::wait(stream, sys::WRITABLE, limit)? {
        return Ok(None);
    }
    unless_not_ready(sys::write_ready(stream, buf))
}

/// `None` for a call that did nothing, though the socket was reported ready.
fn unless_not_ready(result: io::Result<usize>) -> io::Result<Option<usize>> {
    match result {
        Ok(count) => Ok(Some(count)),
        Err(err)
            if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// `limit` for a poll call: in milliseconds, rounded up so that a short one doesn't become a busy
/// loop.
fn poll_timeout(limit: Duration) -> i32 {
    i32::try_from(limit.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
}

#[cfg(windows)]
mod sys {
    use std::io::{self, Write};
    use std::net::TcpStream;
    use std::os::windows::io::AsRawSocket;
    use std::time::Duration;

    use windows_sys::Win32::Networking::WinSock::{
        POLLRDNORM, POLLWRNORM, SOCKET, SOCKET_ERROR, WSAGetLastError, WSAPOLLFD, WSAPoll,
    };

    pub const READABLE: i16 = POLLRDNORM;
    pub const WRITABLE: i16 = POLLWRNORM;

    /// Whether `stream` is ready for `event`, or has failed or ended, within `limit`.
    pub fn wait(stream: &TcpStream, event: i16, limit: Duration) -> io::Result<bool> {
        let mut poll =
            WSAPOLLFD { fd: stream.as_raw_socket() as SOCKET, events: event, revents: 0 };
        // SAFETY: `poll` is one valid entry for the call's duration, and `stream` keeps its socket
        // open.
        match unsafe { WSAPoll(&mut poll, 1, super::poll_timeout(limit)) } {
            // SAFETY: only reads the thread's last error.
            SOCKET_ERROR => Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() })),
            ready => Ok(ready > 0),
        }
    }

    /// Writes to a socket that is ready for it. Windows then takes all of `buf` at once, however
    /// long, so that this doesn't wait, though the socket is a blocking one.
    pub fn write_ready(mut stream: &TcpStream, buf: &[u8]) -> io::Result<usize> {
        stream.write(buf)
    }
}

#[cfg(unix)]
mod sys {
    use std::io;
    use std::net::TcpStream;
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    pub const READABLE: i16 = libc::POLLIN;
    pub const WRITABLE: i16 = libc::POLLOUT;

    /// A blocking `send` waits until it has taken all it was given; this one takes what fits.
    /// Elsewhere than on Linux, the standard library has turned the signal off for the socket.
    #[cfg(target_os = "linux")]
    const SEND_FLAGS: libc::c_int = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    #[cfg(not(target_os = "linux"))]
    const SEND_FLAGS: libc::c_int = libc::MSG_DONTWAIT;

    /// Whether `stream` is ready for `event`, or has failed or ended, within `limit`.
    pub fn wait(stream: &TcpStream, event: i16, limit: Duration) -> io::Result<bool> {
        let mut poll = libc::pollfd { fd: stream.as_raw_fd(), events: event, revents: 0 };
        // SAFETY: `poll` is one valid entry for the call's duration, and `stream` keeps its socket
        // open.
        match unsafe { libc::poll(&mut poll, 1, super::poll_timeout(limit)) } {
            -1 => match io::Error::last_os_error() {
                err if err.kind() == io::ErrorKind::Interrupted => Ok(false),
                err => Err(err),
            },
            ready => Ok(ready > 0),
        }
    }

    /// Writes to a socket that is ready for it.
    pub fn write_ready(stream: &TcpStream, buf: &[u8]) -> io::Result<usize> {
        // SAFETY: the pointer and length are those of `buf`.
        let sent =
            unsafe { libc::send(stream.as_raw_fd(), buf.as_ptr().cast(), buf.len(), SEND_FLAGS) };
        usize::try_from(sent).map_err(|_| io::Error::last_os_error())
    }
}
