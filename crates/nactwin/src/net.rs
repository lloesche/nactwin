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

use nac_link::traffic::Counter;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How often a waiting reader checks whether its line was closed. (Shutting a socket down
/// doesn't end a pending read on every platform, so readers don't wait for that.)
const READ_POLL: Duration = Duration::from_millis(100);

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
            stop: AtomicBool::new(false),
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

    /// Sends bytes to the other end, counting them into `counter` once written. Dropped while
    /// disconnected, as on a serial line.
    pub fn send(&self, bytes: &[u8], counter: &Counter) {
        // A failed write also fails the session's reads, and the line reconnects.
        let _ = self.shared.send(bytes, Some(counter));
    }

    /// Closes the line for good, right away.
    pub fn close(&self) {
        let mut status = lock(&self.shared.status);
        self.shared.stop.store(true, Ordering::SeqCst);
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
    /// Reads `stream` until the line is closed, which ends the input (`Ok(0)`); timeouts set on
    /// `stream` before are replaced.
    pub fn reader(&self, stream: TcpStream) -> io::Result<Reader<'_>> {
        stream.set_read_timeout(Some(READ_POLL))?;
        Ok(Reader { stream, stop: &self.shared.stop })
    }

    /// Declares the session's protocol up: `stream` becomes the line's writer (for
    /// [`Line::send`] and [`Context::send`]) and the status [`Status::Connected`].
    pub fn connected(&self, stream: &TcpStream) -> io::Result<()> {
        let writer = stream.try_clone()?;
        let mut slot = lock(&self.shared.writer);
        if !self.shared.stop.load(Ordering::SeqCst) {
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

/// A connection's input that ends when its line is closed. Reads never time out: waiting reads
/// check the line every `READ_POLL`, so framing readers (`BufReader`, `read_exact`) only see
/// data, the end of the input or a real error.
pub struct Reader<'a> {
    stream: TcpStream,
    stop: &'a AtomicBool,
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.stop.load(Ordering::SeqCst) {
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
    stop: AtomicBool,
    status: Mutex<Status>,
    /// The socket to send through, while connected.
    writer: Mutex<Option<TcpStream>>,
    notify: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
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

    /// Writes through the writer, counting into `counter` if given.
    fn send(&self, bytes: &[u8], counter: Option<&Counter>) -> io::Result<()> {
        match (lock(&self.writer).as_mut(), counter) {
            (Some(stream), Some(counter)) => counter.write_all(stream, bytes),
            (Some(stream), None) => stream.write_all(bytes),
            (None, _) => Err(ErrorKind::NotConnected.into()),
        }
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
            None => TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT),
        };
        let error = match stream.and_then(|stream| stream.set_nodelay(true).map(|()| stream)) {
            Ok(stream) => match session(&context, stream) {
                Ok(()) => "the other end closed the connection".to_owned(),
                Err(error) => error.to_string(),
            },
            Err(error) => error.to_string(),
        };
        *lock(&shared.writer) = None;
        if shared.stopped() {
            break;
        }
        let delay = reconnect.after_failure(started.elapsed());
        log::debug!("{addr}: {error}");
        let attempt = reconnect.attempt();
        shared.set_status(Status::Connecting { attempt, last_error: Some(error) });
        sleep_unless_stopped(shared, delay);
    }
}

fn sleep_unless_stopped(shared: &Shared, total: Duration) {
    let step = Duration::from_millis(50);
    let deadline = Instant::now() + total;
    while !shared.stopped() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        thread::sleep(step.min(left));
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
mod tests {
    use std::net::TcpListener;
    use std::sync::mpsc;

    use super::*;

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
        context.connected(&stream)?;
        let mut reader = context.reader(stream)?;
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
        let deadline = Instant::now() + Duration::from_secs(5);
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

        let (mut peer, _) = listener.accept().unwrap();
        wait_for(&line, &rx, &Status::Connected);
        peer.write_all(b"hello").unwrap();
        let mut echo = [0; 5];
        peer.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"HELLO");

        // The other end hangs up: the line comes back.
        drop(peer);
        let (mut peer, _) = listener.accept().unwrap();
        wait_for(&line, &rx, &Status::Connected);
        let sent = Counter::default();
        line.send(b"typed", &sent);
        peer.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"typed");
        assert_eq!(sent.total().bytes, 5);
    }

    #[test]
    fn closing_ends_a_waiting_session_promptly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (rx, notify) = notifier();
        let line = Line::spawn("test", addr, None, notify, shouting);
        let (mut peer, _) = listener.accept().unwrap();
        wait_for(&line, &rx, &Status::Connected);

        let closing = Instant::now();
        drop(line);
        assert!(closing.elapsed() < Duration::from_millis(50), "closing doesn't wait");
        // The session's reader notices and lets go of the connection: the peer sees its end.
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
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
}
