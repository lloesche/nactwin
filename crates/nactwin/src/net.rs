//! A TCP connection to one of the emulator's servers that keeps itself up: it connects on a
//! background thread, hands each connection to a session body (the protocol spoken on it), and
//! reconnects whenever the connection fails, as servers appear only once QEMU runs and go away
//! whenever the guest is restarted. The display ([`crate::vnc`]) and the serial console
//! ([`crate::console`]) are both such lines.
//!
//! Closing a line never waits for its thread: the thread may be in the middle of a connection
//! attempt (a refused one takes seconds on Windows). It sees the line closed at its next step and
//! ends by itself; until then it holds nothing but its own state.

use std::fmt::Display;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use nac_link::deadline::{Deadline, Stop};
use nac_link::traffic::Counter;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How often a waiting reader checks whether its line was closed or a write failed.
const READ_POLL: Duration = Duration::from_millis(100);
/// How long a write on a line may block before it fails and the line reconnects.
const WRITE_TIMEOUT: Duration = Duration::from_millis(250);

/// Where a line stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Trying to connect; `last_error` says why the previous attempt failed.
    Connecting { attempt: u32, last_error: Option<String> },
    /// Connected, and the session body says its protocol is up.
    Connected,
    /// Closed for good.
    Closed,
}

/// A line to one address. Dropping it closes it.
pub struct Line {
    addr: SocketAddr,
    shared: Arc<Shared>,
}

impl Line {
    /// Starts the line to `addr` on a thread named `name`, beginning with `first` if given (a
    /// connection made beforehand). Each connection is handed to `session`, which speaks the
    /// protocol until the connection fails (an error) or the other end closes it (`Ok`); either
    /// way the line reconnects. `notify` is called from the line's thread whenever the status
    /// changed, and by the session body whenever it has news, e.g. to request a repaint.
    pub fn spawn<E: Display>(
        name: &str,
        addr: SocketAddr,
        first: Option<TcpStream>,
        notify: impl Fn() + Send + Sync + 'static,
        session: impl FnMut(&Context<'_>, TcpStream) -> Result<(), E> + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            stop: Stop::default(),
            write_failed: AtomicBool::new(false),
            status: Mutex::new(Status::Connecting { attempt: 1, last_error: None }),
            writer: Mutex::new(None),
            notify: Box::new(notify),
        });
        thread::Builder::new()
            .name(format!("{name} {addr}"))
            .spawn({
                let shared = Arc::clone(&shared);
                move || run(&shared, addr, first, session)
            })
            .expect("spawning a connection thread");
        Self { addr, shared }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    /// Sends bytes to the other end, counting them into `counter` once written. Writes are
    /// bounded to 250 ms overall (a stalled peer can stall the caller — including the UI thread —
    /// for up to 250 ms per send, rather than freezing it indefinitely); on failure or timeout,
    /// the connection is closed so the line reconnects. Dropped while disconnected, as on a serial
    /// line.
    pub fn send(&self, bytes: &[u8], counter: &Counter) {
        let _ = self.shared.send(bytes, Some(counter));
    }

    /// Closes the line for good, right away.
    pub fn close(&self) {
        let mut status = lock(&self.shared.status);
        self.shared.stop.stop();
        *status = Status::Closed;
        drop(status);
        // After `stop`: a session body publishing its writer either sees it or is undone here.
        lock(&self.shared.writer).take();
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.close();
    }
}

/// What a session body works with: the line's reader, writer and status.
pub struct Context<'a> {
    shared: &'a Shared,
}

impl Context<'_> {
    /// Reads `stream` until the line is closed or a write fails, ending the input (`Ok(0)`).
    /// Replaces any previous read timeout.
    pub fn reader(&self, stream: TcpStream) -> io::Result<Reader<'_>> {
        stream.set_read_timeout(Some(READ_POLL))?;
        Ok(Reader { stream, shared: self.shared })
    }

    /// Declares the session's protocol up: `stream` becomes the line's writer (for
    /// [`Line::send`] and [`Context::send`]) and the status [`Status::Connected`].
    pub fn connected(&self, stream: &TcpStream) -> io::Result<()> {
        let writer = stream.try_clone()?;
        let mut slot = lock(&self.shared.writer);
        if !self.shared.stop.is_stopped() {
            *slot = Some(writer);
        }
        drop(slot);
        self.shared.set_status(Status::Connected);
        Ok(())
    }

    /// Sends bytes through the line's writer, in turn with [`Line::send`].
    pub fn send(&self, bytes: &[u8]) -> io::Result<()> {
        self.shared.send(bytes, None)
    }

    /// Passes news on to whoever started the line.
    pub fn notify(&self) {
        (self.shared.notify)();
    }
}

/// A connection's input that ends on close or write failure. Reads never time out: waiting reads
/// check the line every `READ_POLL`, so framing readers (`BufReader`, `read_exact`) only see
/// data, the end of the input or a real error.
pub struct Reader<'a> {
    stream: TcpStream,
    shared: &'a Shared,
}

impl Reader<'_> {
    /// The underlying socket, e.g. to publish to [`Context::connected`] after read timeouts are set.
    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.shared.stopped() || self.shared.write_failed.load(Ordering::Acquire) {
                return Ok(0);
            }
            match self.stream.read(buf) {
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                result => return result,
            }
        }
    }
}

struct Shared {
    stop: Stop,
    /// Signals the reader to end the session after a failed write. Shutting a socket down cannot
    /// be relied on to wake a pending read on any OS, so the reader polls this flag directly.
    write_failed: AtomicBool,
    status: Mutex<Status>,
    /// The socket to send through, while connected.
    writer: Mutex<Option<TcpStream>>,
    notify: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.is_stopped()
    }

    /// Changes the status, unless the line was closed: that is final.
    fn set_status(&self, status: Status) {
        let mut current = lock(&self.status);
        if !self.stopped() {
            *current = status;
            drop(current);
            (self.notify)();
        }
    }

    /// Writes through the writer within one overall [`WRITE_TIMEOUT`] (never extended by partial
    /// writes), counting into `counter` if given. On error, signals the reader to reconnect.
    fn send(&self, bytes: &[u8], counter: Option<&Counter>) -> io::Result<()> {
        let mut slot = lock(&self.writer);
        let Some(stream) = slot.as_mut() else {
            return Err(ErrorKind::NotConnected.into());
        };
        let mut io = Deadline::after(WRITE_TIMEOUT).with_stop(&self.stop).io(&mut *stream);
        let written = match counter {
            Some(counter) => counter.write_all(&mut io, bytes),
            None => io.write_all(bytes),
        };
        drop(io);
        if let Err(err) = written {
            self.write_failed.store(true, Ordering::Release);
            *slot = None;
            return Err(err);
        }
        Ok(())
    }
}

/// Locks a mutex shared with a connection thread, which never panics while holding one;
/// recovers anyway.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run<E: Display>(
    shared: &Shared,
    addr: SocketAddr,
    mut first: Option<TcpStream>,
    mut session: impl FnMut(&Context<'_>, TcpStream) -> Result<(), E>,
) {
    let context = Context { shared };
    let mut reconnect = Reconnect::default();
    while !shared.stopped() {
        let started = Instant::now();
        let stream = match first.take() {
            Some(stream) => Ok(stream),
            None => Deadline::after(CONNECT_TIMEOUT).with_stop(&shared.stop).connect(addr),
        };
        let result = match stream.and_then(|stream| stream.set_nodelay(true).map(|()| stream)) {
            Ok(stream) => session(&context, stream).map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        // Retire the writer before clearing its flag. The next handshake may read first.
        *lock(&shared.writer) = None;
        let write_failed = shared.write_failed.swap(false, Ordering::AcqRel);
        let error = if write_failed {
            "write failed".to_owned()
        } else {
            match result {
                Ok(()) => "the other end closed the connection".to_owned(),
                Err(error) => error,
            }
        };
        if shared.stopped() {
            break;
        }
        let delay = reconnect.after_failure(started.elapsed());
        log::debug!("{addr}: {error}");
        let attempt = reconnect.attempt();
        shared.set_status(Status::Connecting { attempt, last_error: Some(error) });
        let _ = Deadline::after(delay).with_stop(&shared.stop).sleep(delay);
    }
}

/// How long to wait before reconnecting: quickly at first, as a starting QEMU is about to
/// listen, then at a calmer pace. A connection that lasted counts as a fresh start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reconnect {
    failures: u32,
}

impl Reconnect {
    const QUICK: Duration = Duration::from_millis(100);
    const CALM: Duration = Duration::from_secs(1);
    const QUICK_ATTEMPTS: u32 = 20;
    const LASTED: Duration = Duration::from_secs(5);

    /// Takes in a failed attempt or a dropped connection that was up for `connected` and
    /// returns the delay before the next attempt.
    fn after_failure(&mut self, connected: Duration) -> Duration {
        if connected >= Self::LASTED {
            self.failures = 0;
        }
        self.failures += 1;
        if self.failures <= Self::QUICK_ATTEMPTS { Self::QUICK } else { Self::CALM }
    }

    /// The attempt about to be made, counting from 1.
    fn attempt(&self) -> u32 {
        self.failures + 1
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::io::ErrorKind;
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::{Duration, Instant};

    /// Accepts a test connection with bounded waits for both the handshake and subsequent I/O.
    pub(crate) fn accept_peer(listener: &TcpListener, timeout: Duration) -> TcpStream {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok((peer, _)) => {
                    peer.set_nonblocking(false).unwrap();
                    peer.set_read_timeout(Some(timeout)).unwrap();
                    peer.set_write_timeout(Some(timeout)).unwrap();
                    return peer;
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "line did not connect");
                    thread::sleep(Duration::from_millis(20));
                }
                Err(err) => panic!("{err}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Shutdown, TcpListener};
    use std::sync::mpsc;

    use super::test_support::accept_peer;
    use super::*;

    const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn reconnects_quickly_then_calmly() {
        let mut reconnect = Reconnect::default();
        assert_eq!(reconnect.attempt(), 1);
        for _ in 0..Reconnect::QUICK_ATTEMPTS {
            assert_eq!(reconnect.after_failure(Duration::ZERO), Reconnect::QUICK);
        }
        assert_eq!(reconnect.after_failure(Duration::ZERO), Reconnect::CALM);
        assert_eq!(reconnect.attempt(), Reconnect::QUICK_ATTEMPTS + 2);
        // A connection that was up for a while starts over.
        assert_eq!(reconnect.after_failure(Duration::from_secs(60)), Reconnect::QUICK);
        assert_eq!(reconnect.attempt(), 2);
    }

    /// A session body that echoes back what it reads, upper-cased.
    fn shouting(context: &Context<'_>, stream: TcpStream) -> io::Result<()> {
        let mut reader = context.reader(stream)?;
        context.connected(reader.stream())?;
        let mut buffer = [0; 64];
        loop {
            match reader.read(&mut buffer)? {
                0 => return Ok(()),
                read => context.send(&buffer[..read].to_ascii_uppercase())?,
            }
        }
    }

    fn notifier() -> (mpsc::Receiver<()>, impl Fn() + Send + Sync + 'static) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        (rx, move || {
            let _ = lock(&tx).send(());
        })
    }

    fn wait_for(line: &Line, rx: &mpsc::Receiver<()>, status: &Status) {
        let deadline = Instant::now() + SOCKET_TIMEOUT;
        while line.status() != *status {
            assert!(Instant::now() < deadline, "timed out; status {:?}", line.status());
            let _ = rx.recv_timeout(Duration::from_millis(50));
        }
    }

    #[test]
    fn speaks_through_its_session_and_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (rx, notify) = notifier();
        let line = Line::spawn("test", addr, None, notify, shouting);

        let mut peer = accept_peer(&listener, SOCKET_TIMEOUT);
        wait_for(&line, &rx, &Status::Connected);
        peer.write_all(b"hello").unwrap();
        let mut echo = [0; 5];
        peer.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"HELLO");

        // The other end hangs up: the line comes back.
        drop(peer);
        let mut peer = accept_peer(&listener, SOCKET_TIMEOUT);
        wait_for(&line, &rx, &Status::Connected);
        let sent = Counter::default();
        line.send(b"typed", &sent);
        peer.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"typed");
        assert_eq!(sent.total().bytes, 5);
    }

    /// Waits for the session to close `peer` within `timeout`, accepting both a clean FIN (`Ok(0)`)
    /// and a Windows RST (`ConnectionReset` / `ConnectionAborted`), which Winsock can emit when a
    /// peer closes a socket without a graceful shutdown or with unread/unsent data.
    fn assert_peer_closed(peer: &mut TcpStream, timeout: Duration) {
        match io::copy(&mut Deadline::after(timeout).io(peer), &mut io::sink()) {
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                ) => {}
            Err(err) => panic!("expected peer close within {timeout:?}, got {err:?}"),
        }
    }

    #[test]
    fn closing_ends_a_waiting_session_promptly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (rx, notify) = notifier();
        let line = Line::spawn("test", addr, None, notify, shouting);
        let mut peer = accept_peer(&listener, SOCKET_TIMEOUT);
        wait_for(&line, &rx, &Status::Connected);

        let closing = Instant::now();
        drop(line);
        assert!(closing.elapsed() < Duration::from_millis(50), "closing doesn't wait");
        // The session's reader notices and lets go of the connection: the peer sees its end.
        assert_peer_closed(&mut peer, Duration::from_secs(2));
    }

    #[test]
    fn closing_while_connecting_is_immediate_and_final() {
        // Nothing listens here once the listener is gone.
        let addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (_rx, notify) = notifier();
        let line = Line::spawn("test", addr, None, notify, shouting);
        thread::sleep(Duration::from_millis(20));
        let closing = Instant::now();
        line.close();
        assert!(closing.elapsed() < Duration::from_millis(50));
        thread::sleep(Duration::from_millis(200));
        assert_eq!(line.status(), Status::Closed, "a failing attempt doesn't reopen it");
    }

    /// Spawns a line whose session waits for a one-byte handshake before marking itself connected
    /// and handing the reader to `body`, so tests can inspect the `Connecting` status before the
    /// replacement session comes up.
    fn spawn_gated(
        addr: SocketAddr,
        mut body: impl FnMut(&mut Reader<'_>) -> io::Result<()> + Send + 'static,
    ) -> (Line, mpsc::Receiver<()>) {
        let (rx, notify) = notifier();
        let line =
            Line::spawn("test", addr, None, notify, move |context, stream| -> io::Result<()> {
                let mut reader = context.reader(stream)?;
                let mut gate = [0];
                reader.read_exact(&mut gate)?;
                context.connected(reader.stream())?;
                body(&mut reader)
            });
        (line, rx)
    }

    /// Unblocks one gated session and waits for the line to report [`Status::Connected`] instead
    /// of echoing through [`Context::send`] (whose [`WRITE_TIMEOUT`] deadline can expire under
    /// heavy CPU load and close the socket before the echo arrives).
    fn connect_gated(peer: &mut TcpStream, line: &Line, rx: &mpsc::Receiver<()>) {
        peer.write_all(&[0]).unwrap();
        wait_for(line, rx, &Status::Connected);
    }

    fn assert_reconnecting_with(line: &Line, expected: &str) {
        let status = line.status();
        assert!(
            matches!(&status, Status::Connecting { last_error: Some(err), .. } if err == expected),
            "expected Connecting({expected:?}), got {status:?}",
        );
    }

    /// Replaces `line`'s writer with a half-closed socket on a private loopback listener and
    /// triggers a failing send without touching the active peer or `line`'s listener.
    fn trigger_write_failure(line: &Line) {
        let sink = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = sink.local_addr().unwrap();
        let writer = TcpStream::connect_timeout(&addr, SOCKET_TIMEOUT).unwrap();
        let _other = accept_peer(&sink, SOCKET_TIMEOUT);
        writer.shutdown(Shutdown::Write).unwrap();
        *lock(&line.shared.writer) = Some(writer);
        let sent = Counter::default();
        line.send(b"x", &sent);
        assert_eq!(sent.total().bytes, 0);
    }

    #[test]
    fn a_failed_write_ends_the_read_even_when_the_peer_stays_open() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (line, rx) = spawn_gated(addr, |reader| io::copy(reader, &mut io::sink()).map(|_| ()));
        let mut peer = accept_peer(&listener, SOCKET_TIMEOUT);
        connect_gated(&mut peer, &line, &rx);

        // Fail writes on a separate socket so even a successful shutdown cannot wake the reader.
        trigger_write_failure(&line);

        // The replacement must read its handshake byte before publishing a new writer.
        let mut next = accept_peer(&listener, SOCKET_TIMEOUT);
        assert_reconnecting_with(&line, "write failed");
        connect_gated(&mut next, &line, &rx);
    }

    #[test]
    fn a_failed_write_reports_write_failed_ahead_of_the_readers_eof_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (line, rx) = spawn_gated(addr, |reader| {
            let mut frame = [0; 4];
            loop {
                reader.read_exact(&mut frame)?;
            }
        });
        let mut peer = accept_peer(&listener, SOCKET_TIMEOUT);
        connect_gated(&mut peer, &line, &rx);

        // Failing a send ends `Reader::read` with `Ok(0)`, which makes `read_exact` return
        // `UnexpectedEof("failed to fill whole buffer")`. The write failure must win.
        trigger_write_failure(&line);

        let mut next = accept_peer(&listener, SOCKET_TIMEOUT);
        assert_reconnecting_with(&line, "write failed");

        // Once reconnected, a genuine peer EOF without a write failure still reports the reader's
        // error, confirming the flag was cleared.
        connect_gated(&mut next, &line, &rx);
        next.shutdown(Shutdown::Write).unwrap();

        let _third = accept_peer(&listener, SOCKET_TIMEOUT);
        assert_reconnecting_with(&line, "failed to fill whole buffer");
    }

    #[test]
    fn sending_to_a_stalled_peer_returns_promptly_and_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (rx, notify) = notifier();
        let line = Line::spawn("test", addr, None, notify, shouting);

        // Accept and never read so the peer's receive buffer eventually fills.
        let _stalled = accept_peer(&listener, SOCKET_TIMEOUT);
        wait_for(&line, &rx, &Status::Connected);

        let sent = Counter::default();
        let chunk = vec![b'a'; 256 * 1024];
        let mut timed_out = false;
        let started = Instant::now();
        for _ in 0..128 {
            let before = sent.total().bytes;
            let call = Instant::now();
            line.send(&chunk, &sent);
            if sent.total().bytes == before {
                assert!(call.elapsed() < Duration::from_secs(2), "send hung: {:?}", call.elapsed());
                timed_out = true;
                break;
            }
        }
        assert!(timed_out, "writes should hit WRITE_TIMEOUT against a peer that never reads");
        assert!(sent.total().bytes > 0, "should fill the socket buffer before timing out");
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());

        let _reconnected = accept_peer(&listener, SOCKET_TIMEOUT);
    }
}
