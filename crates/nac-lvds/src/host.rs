//! The host's end of the touch link: a TCP connection to the machine's touch port.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use nac_link::{Line, LineBuffer};

use crate::panel::Finger;
use crate::protocol::{GuestMessage, HostMessage, VERSION};

/// How long a connection attempt may take, and how long to wait before the next.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// The touchscreen of a machine, fed from the host on a thread of its own: it connects (again
/// when the connection is lost) and passes touches on once the guest has greeted it. Touches
/// before that are dropped, as a screen without its driver loses them: they are never played
/// back late.
///
/// One connection at a time: its reader reports the guest's greeting and the connection's end,
/// tagged with the connection's number, so news of an earlier connection is ignored. Leaving a
/// connection shuts it down, which frees the machine's port (it takes one client at a time).
pub struct TouchLink {
    addr: SocketAddr,
    commands: Sender<Command>,
    ready: Arc<AtomicBool>,
}

enum Command {
    Touch(Vec<Finger>),
    /// The guest greeted on connection `n`.
    Greeted(u64),
    /// Connection `n` ended.
    Lost(u64),
    Close,
}

impl TouchLink {
    pub fn spawn(addr: SocketAddr) -> Self {
        let (commands, inbox) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let link = Link { addr, inbox, reader: commands.clone(), ready: Arc::clone(&ready) };
        thread::spawn(move || link.run());
        Self { addr, commands, ready }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The guest is listening.
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }

    /// The fingers touching the screen now.
    pub fn touch(&self, fingers: Vec<Finger>) {
        let _ = self.commands.send(Command::Touch(fingers));
    }
}

impl Drop for TouchLink {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

/// The link's thread: the only one that writes to the connection and sets `ready`.
struct Link {
    addr: SocketAddr,
    inbox: Receiver<Command>,
    /// For the connections' readers.
    reader: Sender<Command>,
    ready: Arc<AtomicBool>,
}

impl Link {
    fn run(self) {
        for connection in 1.. {
            let Some(mut stream) = self.connect(connection) else { return };
            let closed = self.serve(connection, &mut stream);
            self.ready.store(false, Ordering::Relaxed);
            let _ = stream.shutdown(Shutdown::Both);
            if closed {
                return;
            }
        }
    }

    /// Passes touches on over connection `connection` until it ends (false) or the link is
    /// closed (true).
    fn serve(&self, connection: u64, stream: &mut TcpStream) -> bool {
        loop {
            match self.inbox.recv() {
                Ok(Command::Touch(fingers)) => {
                    let line = HostMessage::Touch(fingers).line();
                    if self.ready.load(Ordering::Relaxed)
                        && stream.write_all(line.as_bytes()).is_err()
                    {
                        return false;
                    }
                }
                Ok(Command::Greeted(greeted)) if greeted == connection => {
                    self.ready.store(true, Ordering::Relaxed);
                }
                Ok(Command::Lost(lost)) if lost == connection => return false,
                Ok(Command::Greeted(_) | Command::Lost(_)) => {}
                Ok(Command::Close) | Err(_) => return true,
            }
        }
    }

    /// Connects (as connection `connection`) and greets the guest; `None` once the link is to
    /// close. Touches and news of earlier connections meanwhile are dropped.
    fn connect(&self, connection: u64) -> Option<TcpStream> {
        loop {
            loop {
                match self.inbox.try_recv() {
                    Ok(Command::Touch(_) | Command::Greeted(_) | Command::Lost(_)) => {}
                    Ok(Command::Close) | Err(TryRecvError::Disconnected) => return None,
                    Err(TryRecvError::Empty) => break,
                }
            }
            match self.open(connection) {
                Ok(stream) => return Some(stream),
                Err(_) => thread::sleep(RETRY_INTERVAL),
            }
        }
    }

    fn open(&self, connection: u64) -> std::io::Result<TcpStream> {
        let mut stream = TcpStream::connect_timeout(&self.addr, CONNECT_TIMEOUT)?;
        stream.set_nodelay(true)?;
        stream.write_all(HostMessage::Hello { version: VERSION }.line().as_bytes())?;
        let reader = stream.try_clone()?;
        let news = self.reader.clone();
        thread::spawn(move || listen(reader, connection, &news));
        Ok(stream)
    }
}

/// Reads the guest's lines until the connection ends: reports its `hello`, then the end.
fn listen(mut stream: TcpStream, connection: u64, news: &Sender<Command>) {
    let mut lines = LineBuffer::default();
    let mut buffer = [0; 256];
    while let Ok(read @ 1..) = stream.read(&mut buffer) {
        for line in lines.push(&buffer[..read]) {
            if let Line::Text(text) = line
                && let Ok(Some(GuestMessage::Hello { version: VERSION })) =
                    GuestMessage::parse(&text)
            {
                let _ = news.send(Command::Greeted(connection));
            }
        }
    }
    let _ = news.send(Command::Lost(connection));
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Lines};
    use std::net::TcpListener;
    use std::time::Instant;

    use super::*;

    fn wait_for(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// The guest's end of a connection: its stream and the lines from the host.
    fn accept(listener: &TcpListener) -> (TcpStream, Lines<BufReader<TcpStream>>) {
        let (guest, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
        (guest, lines)
    }

    #[test]
    fn touches_pass_once_the_guest_has_greeted() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap());
        let (mut guest, mut lines) = accept(&listener);

        // Sent before the greeting can have been read: dropped.
        link.touch(vec![Finger { slot: 0, x: 1, y: 2 }]);
        guest.write_all(b"hello 1\n").unwrap();
        wait_for(|| link.is_ready());
        link.touch(vec![Finger { slot: 0, x: 3, y: 4 }]);
        link.touch(Vec::new());
        assert_eq!(lines.next().unwrap().unwrap(), "touch 0:3,4");
        assert_eq!(lines.next().unwrap().unwrap(), "touch");
    }

    #[test]
    fn a_lost_connection_is_made_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap());
        let (mut guest, lines) = accept(&listener);
        guest.write_all(b"hello 1\n").unwrap();
        wait_for(|| link.is_ready());

        drop((guest, lines));
        let (mut guest, mut lines) = accept(&listener);
        wait_for(|| !link.is_ready());
        guest.write_all(b"hello 1\n").unwrap();
        wait_for(|| link.is_ready());
        link.touch(Vec::new());
        assert_eq!(lines.next().unwrap().unwrap(), "touch");
    }

    #[test]
    fn closing_the_link_frees_the_port() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap());
        let (_guest, mut lines) = accept(&listener);
        drop(link);
        assert!(lines.next().is_none(), "the connection ends");
    }
}
