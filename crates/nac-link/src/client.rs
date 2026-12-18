//! The host's end of a link, kept connected on a thread of its own.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use crate::{Line, LineBuffer};

/// How long a connection attempt may take, and how long to wait before the next.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// A link the host feeds: it connects (again when the connection is lost), greets the guest and
/// passes lines on once the guest has greeted back. Lines before that are dropped, as the
/// hardware behind a daemon that isn't there yet would lose them: they are never played back
/// late.
///
/// One connection at a time: its reader reports the guest's greeting and the connection's end,
/// tagged with the connection's number, so news of an earlier connection is ignored. Leaving a
/// connection, or dropping the client, shuts it down, which frees the machine's port (it takes
/// one client at a time).
pub struct LinkClient {
    addr: SocketAddr,
    commands: Sender<Command>,
    ready: Arc<AtomicBool>,
}

enum Command {
    Send(String),
    /// The guest greeted on connection `n`.
    Greeted(u64),
    /// Connection `n` ended.
    Lost(u64),
    Close,
}

impl LinkClient {
    /// Connects to `addr` and says `hello` (a line, newline included); a line from the guest
    /// that `greeted` accepts makes the link ready.
    pub fn spawn(addr: SocketAddr, hello: String, greeted: fn(&str) -> bool) -> Self {
        let (commands, inbox) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let link = Link {
            addr,
            hello,
            greeted,
            inbox,
            reader: commands.clone(),
            ready: Arc::clone(&ready),
        };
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

    /// Sends `line` (newline included) if the guest is listening.
    pub fn send(&self, line: String) {
        let _ = self.commands.send(Command::Send(line));
    }
}

impl Drop for LinkClient {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

/// The link's thread: the only one that writes to the connection and sets `ready`.
struct Link {
    addr: SocketAddr,
    hello: String,
    greeted: fn(&str) -> bool,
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

    /// Passes lines on over connection `connection` until it ends (false) or the link is
    /// closed (true).
    fn serve(&self, connection: u64, stream: &mut TcpStream) -> bool {
        loop {
            match self.inbox.recv() {
                Ok(Command::Send(line)) => {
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
    /// close. Lines and news of earlier connections meanwhile are dropped.
    fn connect(&self, connection: u64) -> Option<TcpStream> {
        loop {
            loop {
                match self.inbox.try_recv() {
                    Ok(Command::Send(_) | Command::Greeted(_) | Command::Lost(_)) => {}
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
        stream.write_all(self.hello.as_bytes())?;
        let reader = stream.try_clone()?;
        let (news, greeted) = (self.reader.clone(), self.greeted);
        thread::spawn(move || listen(reader, connection, greeted, &news));
        Ok(stream)
    }
}

/// Reads the guest's lines until the connection ends: reports its greeting, then the end.
fn listen(
    mut stream: TcpStream,
    connection: u64,
    greeted: fn(&str) -> bool,
    news: &Sender<Command>,
) {
    let mut lines = LineBuffer::default();
    let mut buffer = [0; 256];
    while let Ok(read @ 1..) = stream.read(&mut buffer) {
        for line in lines.push(&buffer[..read]) {
            if let Line::Text(text) = line
                && greeted(&text)
            {
                let _ = news.send(Command::Greeted(connection));
            }
        }
    }
    let _ = news.send(Command::Lost(connection));
}

#[cfg(test)]
mod tests {
    use crate::testing::wait_for;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn lines_pass_once_the_guest_has_greeted_and_the_link_reconnects_and_closes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link =
            LinkClient::spawn(listener.local_addr().unwrap(), "hi\n".into(), |line| line == "hi");
        let (mut guest, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hi");

        link.send("early\n".into());
        guest.write_all(b"noise\nhi\n").unwrap();
        wait_for(|| link.is_ready());
        link.send("on time\n".into());
        assert_eq!(lines.next().unwrap().unwrap(), "on time", "the early line is dropped");

        drop((guest, lines));
        wait_for(|| !link.is_ready());
        let (again, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(again).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hi");
        drop(link);
        assert!(lines.next().is_none(), "closed when dropped");
    }
}
