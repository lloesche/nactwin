//! Shared deadlines and cancellation for blocking host steps.
//!
//! Blocking I/O and subprocess waits (connecting to QEMU, flushing the guest's filesystems,
//! waiting on the VUC link) each run under one [`Deadline`], optionally
//! bound to a shared [`Stop`] flag. Every wait is cut into [`SLICE`] chunks and checks the flag
//! between them, because shutting a socket down does not reliably wake a pending `recv` on
//! Windows. One overall deadline bounds the whole step, so traffic that keeps arriving cannot
//! extend it indefinitely.

use std::borrow::BorrowMut;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, ExitStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::socket::{read_within, write_within};

/// How long a single blocking slice lasts before checking [`Stop`] again.
pub const SLICE: Duration = Duration::from_millis(200);

/// How often [`Deadline::wait`] polls a child process for exit (short so fast commands don't stall
/// behind a full [`SLICE`]).
const WAIT_POLL: Duration = Duration::from_millis(25);

/// A flag shared between threads that ends every wait bound to it at its next slice.
#[derive(Clone, Debug, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    /// Creates a new unset stop flag.
    pub fn new() -> Self {
        Self::default()
    }

    /// Signals every wait bound to this flag to stop at its next slice.
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether [`stop`](Self::stop) has been called.
    pub fn is_stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Marker payload attached to [`io::Error`] when a wait ends because its [`Stop`] was set.
/// Using [`io::ErrorKind::Other`] rather than [`io::ErrorKind::Interrupted`] prevents standard
/// library read/write loops from retrying it forever.
#[derive(Debug)]
struct StoppedError;

impl fmt::Display for StoppedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("stopped")
    }
}

impl std::error::Error for StoppedError {}

fn stopped_error() -> io::Error {
    io::Error::other(StoppedError)
}

/// Whether `err` came from a set [`Stop`] (rather than a timeout or I/O failure).
pub fn stopped(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|inner| inner.is::<StoppedError>())
}

/// When a blocking step has to end: at `at`, or earlier once its optional [`Stop`] is set.
#[derive(Clone, Copy, Debug)]
pub struct Deadline<'a> {
    at: Instant,
    stop: Option<&'a Stop>,
}

impl<'a> Deadline<'a> {
    /// A deadline `timeout` from now, with no [`Stop`].
    pub fn after(timeout: Duration) -> Deadline<'static> {
        Deadline { at: Instant::now() + timeout, stop: None }
    }

    /// Binds this deadline to `stop`, so waits end at the next slice once `stop` is set.
    pub fn with_stop<'b>(self, stop: &'b Stop) -> Deadline<'b> {
        Deadline { at: self.at, stop: Some(stop) }
    }

    /// A tighter deadline bound to the same [`Stop`]: at most `timeout` from now, and never later
    /// than `self`.
    pub fn cap(&self, timeout: Duration) -> Self {
        Self { at: self.at.min(Instant::now() + timeout), stop: self.stop }
    }

    /// Whether the deadline's [`Stop`], if any, has been set.
    pub fn is_stopped(&self) -> bool {
        self.stop.is_some_and(Stop::is_stopped)
    }

    /// Fails with a [`stopped`] error if `stop` is set, or [`io::ErrorKind::TimedOut`] if the
    /// deadline has passed. `stop` takes precedence over expiry.
    pub fn check(&self) -> io::Result<()> {
        if self.is_stopped() {
            return Err(stopped_error());
        }
        if Instant::now() >= self.at {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }
        Ok(())
    }

    /// How long the next blocking syscall may wait: fails if stopped or expired, otherwise
    /// returns a non-zero duration at most [`SLICE`].
    pub fn slice(&self) -> io::Result<Duration> {
        if self.is_stopped() {
            return Err(stopped_error());
        }
        let left = self.at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }
        Ok(left.min(SLICE))
    }

    /// Sleeps for `pause`, checking [`Stop`] every [`SLICE`] and stopping at this deadline.
    pub fn sleep(&self, pause: Duration) -> io::Result<()> {
        let until = self.at.min(Instant::now() + pause);
        loop {
            self.check()?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            thread::sleep(left.min(SLICE));
        }
    }

    /// Connects to `addr` before this deadline, retrying [`SLICE`]-bounded attempts until it
    /// succeeds, the deadline expires, [`Stop`] is set, or a non-timeout error (such as
    /// `ConnectionRefused`) occurs.
    pub fn connect(&self, addr: SocketAddr) -> io::Result<TcpStream> {
        loop {
            let slice = self.slice()?;
            match TcpStream::connect_timeout(&addr, slice) {
                Ok(stream) if self.is_stopped() => {
                    drop(stream);
                    return Err(stopped_error());
                }
                Ok(stream) => return Ok(stream),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) if self.is_stopped() => return Err(stopped_error()),
                Err(err) => return Err(err),
            }
        }
    }

    /// Wraps a borrowed (`&mut TcpStream`) or owned (`TcpStream`) stream in a [`Read`] + [`Write`]
    /// adapter bounded by this deadline, so standard adapters like [`io::BufReader`] and
    /// [`crate::traffic::Counter::write_all`] work directly. The socket's own timeouts are neither
    /// used nor changed, and nothing is lost when a read runs into the deadline: the stream, and
    /// any `try_clone()` of it, can be used on (see [`crate::socket`]).
    pub fn io<S: BorrowMut<TcpStream>>(&self, stream: S) -> DeadlineIo<S> {
        DeadlineIo { stream, at: self.at, stop: self.stop.cloned() }
    }

    /// Waits for `child` to exit before this deadline, polling and checking [`Stop`] between
    /// polls. Does not kill `child` on timeout or stop: the caller decides.
    pub fn wait(&self, child: &mut Child) -> io::Result<ExitStatus> {
        loop {
            if self.is_stopped() {
                return Err(stopped_error());
            }
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            thread::sleep(self.slice()?.min(WAIT_POLL));
        }
    }
}

/// A [`Read`] + [`Write`] adapter returned by [`Deadline::io`] that slices socket operations under
/// one overall deadline.
#[derive(Debug)]
pub struct DeadlineIo<S: BorrowMut<TcpStream>> {
    stream: S,
    at: Instant,
    stop: Option<Stop>,
}

impl<S: BorrowMut<TcpStream>> DeadlineIo<S> {
    /// The active [`Deadline`] governing operations on this adapter.
    pub fn deadline(&self) -> Deadline<'_> {
        Deadline { at: self.at, stop: self.stop.as_ref() }
    }

    /// Updates the deadline for subsequent reads and writes on an owned adapter (such as one held
    /// inside an [`io::BufReader`]).
    pub fn set_deadline(&mut self, deadline: Deadline<'_>) {
        self.at = deadline.at;
        self.stop = deadline.stop.cloned();
    }
}

impl<S: BorrowMut<TcpStream>> Read for DeadlineIo<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let slice = self.deadline().slice()?;
            match read_within(self.stream.borrow(), buf, slice) {
                Ok(None) => {}
                Ok(_) if self.deadline().is_stopped() => return Err(stopped_error()),
                Ok(Some(read)) => return Ok(read),
                Err(_) if self.deadline().is_stopped() => return Err(stopped_error()),
                Err(err) => return Err(err),
            }
        }
    }
}

impl<S: BorrowMut<TcpStream>> Write for DeadlineIo<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return self.deadline().check().map(|()| 0);
        }
        loop {
            let slice = self.deadline().slice()?;
            match write_within(self.stream.borrow(), buf, slice) {
                Ok(None) => {}
                Ok(Some(written)) => return Ok(written),
                Err(_) if self.deadline().is_stopped() => return Err(stopped_error()),
                Err(err) => return Err(err),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.borrow_mut().flush()
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Shutdown, TcpListener};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    use super::*;
    use crate::testing::accept;

    /// Reaps a spawned test child on drop so a failing assertion never leaves an orphan process.
    struct ChildGuard(Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Spawns a child process that stays alive for several seconds so timeout/stop paths can be
    /// tested deterministically without relying on a shell wrapper.
    fn spawn_sleeper() -> ChildGuard {
        let mut command = if cfg!(windows) {
            let mut cmd = Command::new("ping");
            cmd.args(["-n", "30", "127.0.0.1"]);
            cmd
        } else {
            let mut cmd = Command::new("sleep");
            cmd.arg("30");
            cmd
        };
        ChildGuard(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    #[test]
    fn check_slice_cap_connect_and_sleep_prefer_stopped_over_timeout() {
        let stop = Stop::new();
        let expired = Deadline::after(Duration::ZERO).with_stop(&stop);
        let err = expired.check().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(!stopped(&err));
        assert_eq!(expired.slice().unwrap_err().kind(), io::ErrorKind::TimedOut);

        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
        assert_eq!(expired.connect(addr).unwrap_err().kind(), io::ErrorKind::TimedOut);

        // `cap` never extends an outer deadline.
        let capped = expired.cap(Duration::from_secs(30));
        assert_eq!(capped.check().unwrap_err().kind(), io::ErrorKind::TimedOut);

        stop.stop();
        assert!(stop.is_stopped());
        assert!(stopped(&expired.check().unwrap_err()));
        assert!(stopped(&expired.slice().unwrap_err()));
        assert!(stopped(&expired.connect(addr).unwrap_err()));
        assert!(stopped(&expired.sleep(Duration::from_secs(10)).unwrap_err()));
    }

    #[test]
    fn a_stalled_peer_times_out_at_the_deadline_and_stops_within_a_slice() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let s1 = accept(&listener);
            let s2 = accept(&listener);
            // Keep both peers open without sending anything until the test finishes.
            (s1, s2)
        });

        // 1. Stalled peer ends at the deadline with TimedOut (not stopped), and timeouts restore.
        let mut stream = Deadline::after(Duration::from_secs(5)).connect(addr).unwrap();
        let original = Some(Duration::from_secs(12));
        stream.set_read_timeout(original).unwrap();
        stream.set_write_timeout(original).unwrap();
        let start = Instant::now();
        let deadline = Deadline::after(Duration::from_millis(250));
        let err = deadline.io(&mut stream).read(&mut [0; 16]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(!stopped(&err));
        assert!(start.elapsed() >= Duration::from_millis(200), "{:?}", start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        assert_eq!(stream.read_timeout().unwrap(), original);
        assert_eq!(stream.write_timeout().unwrap(), original);

        // 2. Stopping from another thread ends a long wait within roughly one slice.
        let stop = Stop::new();
        let stopper = stop.clone();
        let deadline = Deadline::after(Duration::from_secs(30)).with_stop(&stop);
        let mut stream = deadline.connect(addr).unwrap();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            stopper.stop();
        });
        let start = Instant::now();
        let err = deadline.io(&mut stream).read(&mut [0; 16]).unwrap_err();
        assert!(stopped(&err), "expected stopped error, got {err:?}");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        trigger.join().unwrap();
        drop(server.join().unwrap());
    }

    #[test]
    fn data_trickling_in_does_not_extend_the_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let done = Stop::new();
        let server_done = done.clone();
        let server = thread::spawn(move || {
            let mut peer = accept(&listener);
            while !server_done.is_stopped() {
                if peer.write_all(b"x").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(30));
            }
        });

        let mut stream = Deadline::after(Duration::from_secs(5)).connect(addr).unwrap();
        let start = Instant::now();
        let deadline = Deadline::after(Duration::from_millis(250));
        let mut total = 0usize;
        let mut buf = [0; 16];
        let mut io = deadline.io(&mut stream);
        let err = loop {
            match io.read(&mut buf) {
                Ok(n) => total += n,
                Err(err) => break err,
            }
        };
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(!stopped(&err));
        assert!(total > 0, "should have received trickled bytes before timing out");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        done.stop();
        server.join().unwrap();
    }

    #[test]
    fn write_all_times_out_and_stops_promptly_against_a_stalled_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let s1 = accept(&listener);
            let s2 = accept(&listener);
            (s1, s2)
        });

        let chunk = vec![b'w'; 256 * 1024];

        // 1. Stalled peer fills buffers and times out at the deadline.
        let mut stream = Deadline::after(Duration::from_secs(5)).connect(addr).unwrap();
        let start = Instant::now();
        let mut io = Deadline::after(Duration::from_millis(250)).io(&mut stream);
        let err = loop {
            if let Err(err) = io.write_all(&chunk) {
                break err;
            }
        };
        drop(io);
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(!stopped(&err));
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        assert_eq!(stream.write_timeout().unwrap(), None);

        // 2. Stopping from another thread cuts a long stalled write short within a slice.
        let stop = Stop::new();
        let stopper = stop.clone();
        let mut stream = Deadline::after(Duration::from_secs(5)).connect(addr).unwrap();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            stopper.stop();
        });
        let start = Instant::now();
        let mut io = Deadline::after(Duration::from_secs(30)).with_stop(&stop).io(&mut stream);
        let err = loop {
            if let Err(err) = io.write_all(&chunk) {
                break err;
            }
        };
        assert!(stopped(&err), "expected stopped error, got {err:?}");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        trigger.join().unwrap();
        drop(server.join().unwrap());
    }

    /// A peer that has closed its sending side only can still read, so a write waits for it.
    #[test]
    fn a_write_to_a_half_closed_stalled_peer_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let peer = accept(&listener);
        peer.shutdown(Shutdown::Write).unwrap();
        let (done, outcome) = mpsc::channel();
        thread::spawn(move || {
            let start = Instant::now();
            let mut io = Deadline::after(Duration::from_millis(300)).io(&mut stream);
            let err = loop {
                if let Err(err) = io.write_all(&[b'w'; 64 * 1024]) {
                    break err;
                }
            };
            let _ = done.send((err.kind(), start.elapsed()));
        });
        // A write that hangs fails the test instead of holding it up.
        let (kind, took) = outcome.recv_timeout(Duration::from_secs(10)).expect("the write ends");
        assert_eq!(kind, io::ErrorKind::TimedOut);
        assert!(took >= Duration::from_millis(250), "{took:?}");
        assert!(took < Duration::from_secs(2), "{took:?}");
        drop(peer);
    }

    #[test]
    fn a_write_to_a_peer_that_is_gone_fails_at_once() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut peer = Some(accept(&listener));
        let start = Instant::now();
        let mut io = Deadline::after(Duration::from_secs(20)).io(&mut stream);
        let err = loop {
            if let Err(err) = io.write_all(&[b'w'; 64 * 1024]) {
                break err;
            }
            // With data left unread, closing resets the connection.
            peer.take();
        };
        assert_ne!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    }

    #[test]
    fn a_hanging_child_times_out_and_stops_promptly() {
        let mut child = spawn_sleeper();

        // 1. Times out at the deadline.
        let start = Instant::now();
        let err = Deadline::after(Duration::from_millis(150)).wait(&mut child.0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(!stopped(&err));
        assert!(start.elapsed() >= Duration::from_millis(120), "{:?}", start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());

        // 2. Stops promptly when signaled from another thread.
        let stop = Stop::new();
        let stopper = stop.clone();
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            stopper.stop();
        });
        let start = Instant::now();
        let err = Deadline::after(Duration::from_secs(30))
            .with_stop(&stop)
            .wait(&mut child.0)
            .unwrap_err();
        assert!(stopped(&err), "expected stopped error, got {err:?}");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        trigger.join().unwrap();
    }

    /// They lose data on Windows (see [`crate::socket`]), so they must not even be set for the time
    /// of a read or write and put back afterwards.
    #[test]
    fn deadline_io_leaves_the_sockets_own_timeouts_alone() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _peer = accept(&listener);
        let (read, write) = (Some(Duration::from_secs(7)), Some(Duration::from_secs(9)));
        stream.set_read_timeout(read).unwrap();
        stream.set_write_timeout(write).unwrap();

        let mut io = Deadline::after(Duration::from_millis(50)).io(&mut stream);
        io.write_all(b"hi").unwrap();
        assert_eq!(io.read(&mut [0; 8]).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(io.stream.read_timeout().unwrap(), read);
        assert_eq!(io.stream.write_timeout().unwrap(), write);
    }
}
