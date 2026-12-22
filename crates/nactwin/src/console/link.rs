//! The serial line: a [`Line`] to the emulator's console port, feeding everything it receives
//! into a [`Terminal`] and sending the keyboard's bytes back.
//!
//! The link stays connected for the machine's whole life, whether a window shows it or not, so
//! the terminal holds the console's output from the start. It reconnects when the connection
//! drops; QEMU serves one console client at a time, so another client (e.g. `ncat`) waits until
//! the link lets go.

use std::io::{self, Read};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};

use nac_link::Traffic;

use super::terminal::Terminal;
use crate::net::{self, Context, Line, Status};

/// A console connection to one address. Dropping it disconnects.
pub struct SerialLink {
    line: Line,
    terminal: Arc<Mutex<Terminal>>,
    /// Bytes each way (a byte stream: no messages).
    traffic: Arc<Traffic>,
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
        let terminal = Arc::new(Mutex::new(Terminal::default()));
        let traffic = Arc::new(Traffic::default());
        let line = Line::spawn("console", addr, connected, notify, {
            let (terminal, traffic) = (Arc::clone(&terminal), Arc::clone(&traffic));
            move |context: &Context<'_>, stream| receive(context, stream, &terminal, &traffic)
        });
        Self { line, terminal, traffic }
    }

    pub fn addr(&self) -> SocketAddr {
        self.line.addr()
    }

    pub fn status(&self) -> Status {
        self.line.status()
    }

    /// The terminal the console's output is drawn into.
    pub fn terminal(&self) -> MutexGuard<'_, Terminal> {
        net::lock(&self.terminal)
    }

    /// The bytes the line has carried each way, over all its connections.
    pub fn traffic(&self) -> &Arc<Traffic> {
        &self.traffic
    }

    /// Sends bytes to the guest, as typed. Dropped while disconnected, as on a serial line.
    pub fn send(&self, bytes: &[u8]) {
        self.line.send(bytes, &self.traffic.sent);
    }

    /// Disconnects for good; the terminal stays readable.
    pub fn close(&self) {
        self.line.close();
    }
}

/// Feeds the terminal until the connection ends or the link is closed.
fn receive(
    context: &Context<'_>,
    stream: TcpStream,
    terminal: &Mutex<Terminal>,
    traffic: &Traffic,
) -> io::Result<()> {
    let mut reader = context.reader(stream)?;
    context.connected(reader.stream())?;
    let mut buffer = vec![0; 1 << 16];
    loop {
        match reader.read(&mut buffer)? {
            0 => return Ok(()),
            read => {
                traffic.received.arrived(read, 0);
                net::lock(terminal).feed(&buffer[..read]);
                context.notify();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use nac_link::testing::accept;

    use super::*;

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
    fn carries_both_ways_and_keeps_the_screen_across_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        // The first connection is made before the link starts, as for a paused machine.
        let first = TcpStream::connect(addr).unwrap();
        let link = SerialLink::spawn(addr, Some(first), move || {
            let _ = net::lock(&tx).send(());
        });

        let mut guest = accept(&listener);
        guest.write_all(b"Booting Linux\r\n").unwrap();
        wait_for(&link, &rx, |link| screen_text(link).starts_with("Booting Linux"));
        link.send(b"uname\r");
        let mut typed = [0; 6];
        guest.read_exact(&mut typed).unwrap();
        assert_eq!(&typed, b"uname\r");
        assert_eq!(link.traffic().sent.total().bytes, 6);
        assert_eq!(link.traffic().received.total().bytes, 15);

        // The emulator drops the connection: the link comes back, keeping what it had.
        drop(guest);
        let mut guest = accept(&listener);
        guest.write_all(b"login: ").unwrap();
        wait_for(&link, &rx, |link| screen_text(link).contains("login:"));
        assert!(screen_text(&link).starts_with("Booting Linux"));
        assert_eq!(link.status(), Status::Connected);

        link.close();
        assert_eq!(link.status(), Status::Closed);
        assert!(screen_text(&link).contains("login:"), "the terminal stays readable");
    }
}
