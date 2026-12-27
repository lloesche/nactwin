//! Reads and writes on a TCP stream that wait only so long, without the socket's own timeouts.
//!
//! On Windows, a blocking call that runs into the socket's receive or send timeout
//! (`TcpStream::set_read_timeout`, `set_write_timeout`) leaves the connection in an undefined
//! state: data that arrives in that moment can be lost, and nobody learns how much of a write went
//! out. That is fine for a connection that is given up then, but not for one that is used on. Here,
//! the wait is for the socket to become ready, which takes nothing from it, and only then comes the
//! read or write, which has no need to wait. The stream's own timeouts are neither used nor changed.
//!
//! One reader and one writer at a time per connection, whatever the number of its handles
//! (`try_clone`): what another takes in between, a read or write would wait for without a limit.
//!
//! This is the only place in the crate with `unsafe`: the system calls in `sys`.

use std::io::{self, Read};
use std::net::TcpStream;
use std::time::Duration;

/// Reads what has arrived on `stream` as soon as there is something: `Some(0)` at its end, `None`
/// if nothing came within `limit`. A signal may end the wait early. The connection's only reader
/// meanwhile.
pub fn read_within(
    mut stream: &TcpStream,
    buf: &mut [u8],
    limit: Duration,
) -> io::Result<Option<usize>> {
    if !sys::wait(stream, Ready::Read, limit)? {
        return Ok(None);
    }
    unless_not_ready(stream.read(buf))
}

/// Writes as much of `buf` as `stream` takes at once, as soon as it takes any: `None` if it took
/// nothing within `limit`. A signal may end the wait early. The connection's only writer meanwhile.
pub fn write_within(stream: &TcpStream, buf: &[u8], limit: Duration) -> io::Result<Option<usize>> {
    if !sys::wait(stream, Ready::Write, limit)? {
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

/// What to wait for.
#[derive(Clone, Copy)]
enum Ready {
    Read,
    Write,
}

#[cfg(windows)]
mod sys {
    use std::io::{self, Write};
    use std::net::TcpStream;
    use std::os::windows::io::AsRawSocket;
    use std::ptr;
    use std::time::Duration;

    use windows_sys::Win32::Networking::WinSock::{
        FD_SET, SOCKET, SOCKET_ERROR, TIMEVAL, WSAGetLastError, select,
    };

    use super::Ready;

    /// Whether `stream` is ready, or has failed or (for reading) ended, within `limit`.
    ///
    /// Not with `WSAPoll`: once the peer has closed its sending side, that returns at once,
    /// whether or not there is room to write.
    pub fn wait(stream: &TcpStream, ready: Ready, limit: Duration) -> io::Result<bool> {
        let mut set = FD_SET { fd_count: 1, ..Default::default() };
        set.fd_array[0] = stream.as_raw_socket() as SOCKET;
        let (read, write) = match ready {
            Ready::Read => (&raw mut set, ptr::null_mut()),
            Ready::Write => (ptr::null_mut(), &raw mut set),
        };
        let limit = TIMEVAL {
            tv_sec: i32::try_from(limit.as_secs()).unwrap_or(i32::MAX),
            tv_usec: limit.subsec_micros() as i32,
        };
        // SAFETY: the sets are null or `set`, which holds one socket that `stream` keeps open, and
        // like `limit` it lives through the call. Windows ignores the first argument.
        match unsafe { select(0, read, write, ptr::null_mut(), &limit) } {
            // SAFETY: only reads the thread's last error.
            SOCKET_ERROR => Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() })),
            count => Ok(count > 0),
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

    use super::Ready;

    /// A blocking `send` waits until it has taken all it was given; this one takes what fits. On
    /// Linux, it raises no signal when the peer is gone; elsewhere, the standard library has
    /// turned that off for the socket.
    #[cfg(target_os = "linux")]
    const SEND_FLAGS: libc::c_int = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    #[cfg(not(target_os = "linux"))]
    const SEND_FLAGS: libc::c_int = libc::MSG_DONTWAIT;

    /// The most to give one `send` on Apple's systems. It ignores `MSG_DONTWAIT` there, so it must
    /// get no more than surely fits: a socket is reported ready once it has room for its low-water
    /// mark (`SO_SNDLOWAT`), which is this unless changed.
    const APPLE_MAX_SEND: usize = 2048;

    /// Whether `stream` is ready, or has failed or ended, within `limit`.
    pub fn wait(stream: &TcpStream, ready: Ready, limit: Duration) -> io::Result<bool> {
        let events = match ready {
            Ready::Read => libc::POLLIN,
            Ready::Write => libc::POLLOUT,
        };
        let mut poll = libc::pollfd { fd: stream.as_raw_fd(), events, revents: 0 };
        // Rounded up, so that a short limit doesn't become a busy loop.
        let limit = i32::try_from(limit.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
        // SAFETY: `poll` is one valid entry for the call's duration, and `stream` keeps its socket
        // open.
        match unsafe { libc::poll(&mut poll, 1, limit) } {
            -1 => match io::Error::last_os_error() {
                err if err.kind() == io::ErrorKind::Interrupted => Ok(false),
                err => Err(err),
            },
            count => Ok(count > 0),
        }
    }

    /// Writes to a socket that is ready for it.
    pub fn write_ready(stream: &TcpStream, buf: &[u8]) -> io::Result<usize> {
        let len =
            if cfg!(target_vendor = "apple") { buf.len().min(APPLE_MAX_SEND) } else { buf.len() };
        // SAFETY: `buf` has at least `len` bytes.
        let sent = unsafe { libc::send(stream.as_raw_fd(), buf.as_ptr().cast(), len, SEND_FLAGS) };
        usize::try_from(sent).map_err(|_| io::Error::last_os_error())
    }
}
