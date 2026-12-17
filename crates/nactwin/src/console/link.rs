//! The serial line: a TCP connection to the emulator's console port on a background thread,
//! feeding everything it receives into a [`Terminal`] and sending the keyboard's bytes back.
//!
//! The link stays connected for the machine's whole life, whether a window shows it or not, so
//! the terminal holds the console's output from the start. It reconnects when the connection
//! drops; QEMU serves one console client at a time, so another client (e.g. `ncat`) waits until
//! the link lets go.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::terminal::Terminal;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How often a waiting reader checks whether the link is being closed (shutting the socket down
/// doesn't end a pending read on every platform).
const READ_POLL: Duration = Duration::from_millis(200);

/// Where the link stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkStatus {
    /// Trying to connect; `last_error` says why the previous attempt failed.
    Connecting {
        attempt: u32,
        last_error: Option<String>,
    },
    Connected,
    /// Closed for good (the machine is gone); the terminal keeps what it received.
    Closed,
}

/// How long to wait before reconnecting: quickly at first, as a starting QEMU is about to
/// listen, then at a calmer pace. A connection that lasted counts as a fresh start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reconnect {
    failures: u32,
}

impl Reconnect {
    const QUICK: Duration = Duration::from_millis(100);
    const CALM: Duration = Duration::from_secs(1);
    const QUICK_ATTEMPTS: u32 = 20;
    const LASTED: Duration = Duration::from_secs(5);

    /// Takes in a failed attempt or a dropped connection that was up for `connected` and
    /// returns the delay before the next attempt.
    pub fn after_failure(&mut self, connected: Duration) -> Duration {
        if connected >= Self::LASTED {
            self.failures = 0;
        }
        self.failures += 1;
        if self.failures <= Self::QUICK_ATTEMPTS { Self::QUICK } else { Self::CALM }
    }

    /// The attempt about to be made, counting from 1.
    pub fn attempt(&self) -> u32 {
        self.failures + 1
    }
}

struct Shared {
    stop: AtomicBool,
    status: Mutex<LinkStatus>,
    terminal: Mutex<Terminal>,
    /// The socket for the keyboard's bytes, while connected.
    writer: Mutex<Option<TcpStream>>,
    notify: Box<dyn Fn() + Send + Sync>,
}

/// A console connection to one address. Dropping it disconnects.
pub struct SerialLink {
    addr: SocketAddr,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl SerialLink {
    /// Starts the link to `addr`, beginning with `connected` if given (a connection made before
    /// the guest started). `notify` is called from the link's thread whenever the terminal or
    /// the status changed, e.g. to request a repaint.
    pub fn spawn(
        addr: SocketAddr,
        connected: Option<TcpStream>,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            status: Mutex::new(LinkStatus::Connecting { attempt: 1, last_error: None }),
            terminal: Mutex::new(Terminal::default()),
            writer: Mutex::new(None),
            notify: Box::new(notify),
        });
        let thread = thread::Builder::new()
            .name(format!("console {addr}"))
            .spawn({
                let shared = Arc::clone(&shared);
                move || run(&shared, addr, connected)
            })
            .expect("spawning the console thread");
        Self { addr, shared, thread: Some(thread) }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn status(&self) -> LinkStatus {
        lock(&self.shared.status).clone()
    }

    /// The terminal the console's output is drawn into.
    pub fn terminal(&self) -> MutexGuard<'_, Terminal> {
        lock(&self.shared.terminal)
    }

    /// Sends bytes to the guest, as typed. Dropped while disconnected, as on a serial line.
    pub fn send(&self, bytes: &[u8]) {
        if let Some(stream) = lock(&self.shared.writer).as_mut() {
            // A failed write also fails the reader, which then reconnects.
            let _ = stream.write_all(bytes);
        }
    }

    /// Disconnects for good; the terminal stays readable.
    pub fn close(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(stream) = lock(&self.shared.writer).take() {
            // Unblocks the reader.
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
            *lock(&self.shared.status) = LinkStatus::Closed;
        }
    }
}

impl Drop for SerialLink {
    fn drop(&mut self) {
        self.close();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The link's thread never panics while holding a lock; recover anyway.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run(shared: &Shared, addr: SocketAddr, mut connected: Option<TcpStream>) {
    let mut reconnect = Reconnect::default();
    while !shared.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        let stream = match connected.take() {
            Some(stream) => Ok(stream),
            None => TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT),
        };
        let error = match stream.and_then(|stream| receive(shared, stream)) {
            Ok(()) => "the emulator closed the console".to_owned(),
            Err(error) => error.to_string(),
        };
        *lock(&shared.writer) = None;
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let delay = reconnect.after_failure(started.elapsed());
        log::debug!("console {addr}: {error}");
        *lock(&shared.status) =
            LinkStatus::Connecting { attempt: reconnect.attempt(), last_error: Some(error) };
        (shared.notify)();
        sleep_unless_stopped(shared, delay);
    }
}

/// Feeds the terminal until the connection ends or the link is closed.
fn receive(shared: &Shared, mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(READ_POLL))?;
    *lock(&shared.writer) = Some(stream.try_clone()?);
    // Closing takes the writer to unblock this thread: it may just have missed this one.
    if shared.stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    *lock(&shared.status) = LinkStatus::Connected;
    (shared.notify)();
    let mut buffer = vec![0; 1 << 16];
    while !shared.stop.load(Ordering::SeqCst) {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                lock(&shared.terminal).feed(&buffer[..read]);
                (shared.notify)();
            }
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn sleep_unless_stopped(shared: &Shared, total: Duration) {
    let step = Duration::from_millis(50);
    let mut slept = Duration::ZERO;
    while slept < total && !shared.stop.load(Ordering::SeqCst) {
        thread::sleep(step.min(total));
        slept += step;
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

    /// Waits until `done` holds for the link, polling on its notifications.
    fn wait_for(link: &SerialLink, rx: &mpsc::Receiver<()>, done: impl Fn(&SerialLink) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(link) {
            assert!(Instant::now() < deadline, "timed out; status {:?}", link.status());
            let _ = rx.recv_timeout(Duration::from_millis(50));
        }
    }

    fn screen_text(link: &SerialLink) -> String {
        link.terminal().screen().contents()
    }

    #[test]
    fn carries_both_ways_and_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        // The first connection is made before the link starts, as for a paused machine.
        let first = TcpStream::connect(addr).unwrap();
        let link = SerialLink::spawn(addr, Some(first), move || {
            let _ = lock(&tx).send(());
        });

        let (mut guest, _) = listener.accept().unwrap();
        guest.write_all(b"Booting Linux\r\n").unwrap();
        wait_for(&link, &rx, |link| screen_text(link).starts_with("Booting Linux"));
        link.send(b"uname\r");
        let mut typed = [0; 6];
        guest.read_exact(&mut typed).unwrap();
        assert_eq!(&typed, b"uname\r");

        // The emulator drops the connection: the link comes back, keeping what it had.
        drop(guest);
        let (mut guest, _) = listener.accept().unwrap();
        guest.write_all(b"login: ").unwrap();
        wait_for(&link, &rx, |link| screen_text(link).contains("login:"));
        assert!(screen_text(&link).starts_with("Booting Linux"));
        assert_eq!(link.status(), LinkStatus::Connected);

        let mut link = link;
        link.close();
        assert_eq!(link.status(), LinkStatus::Closed);
        assert!(screen_text(&link).contains("login:"), "the terminal stays readable");
    }
}
