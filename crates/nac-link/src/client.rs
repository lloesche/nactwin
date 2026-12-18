//! The host's end of a link, kept connected on a thread of its own.

use std::io::Read;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use crate::{Line, LineBuffer, Traffic};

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
///
/// What passes is counted into the client's [`Traffic`], over all its connections: lines sent
/// (the greeting included) once written, and what the guest sends as it arrives. The guest's
/// lines that the client was told to keep wait for [`heard`](LinkClient::heard).
pub struct LinkClient {
    addr: SocketAddr,
    commands: Sender<Command>,
    ready: Arc<AtomicBool>,
    traffic: Arc<Traffic>,
    kept: Receiver<String>,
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
    /// that `greeted` accepts makes the link ready. Counts into `traffic`, which others may
    /// share (e.g. further connections to the same port).
    pub fn spawn(
        addr: SocketAddr,
        hello: String,
        greeted: fn(&str) -> bool,
        traffic: Arc<Traffic>,
    ) -> Self {
        Self::spawn_keeping(addr, hello, greeted, |_| false, traffic)
    }

    /// As [`spawn`](Self::spawn), keeping the guest's lines that `keep` accepts for
    /// [`heard`](Self::heard).
    pub fn spawn_keeping(
        addr: SocketAddr,
        hello: String,
        greeted: fn(&str) -> bool,
        keep: fn(&str) -> bool,
        traffic: Arc<Traffic>,
    ) -> Self {
        let (commands, inbox) = mpsc::channel();
        let (keeper, kept) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let link = Link {
            addr,
            hello,
            greeted,
            keep,
            keeper,
            inbox,
            reader: commands.clone(),
            ready: Arc::clone(&ready),
            traffic: Arc::clone(&traffic),
        };
        thread::spawn(move || link.run());
        Self { addr, commands, ready, traffic, kept }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The guest is listening.
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }

    /// What the link has carried each way.
    pub fn traffic(&self) -> &Arc<Traffic> {
        &self.traffic
    }

    /// The kept lines the guest has sent since the last call, in order.
    pub fn heard(&self) -> Vec<String> {
        self.kept.try_iter().collect()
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
    keep: fn(&str) -> bool,
    keeper: Sender<String>,
    inbox: Receiver<Command>,
    /// For the connections' readers.
    reader: Sender<Command>,
    ready: Arc<AtomicBool>,
    traffic: Arc<Traffic>,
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
                Ok(Command::Send(line)) if self.ready.load(Ordering::Relaxed) => {
                    if self.write(stream, &line).is_err() {
                        return false;
                    }
                }
                Ok(Command::Send(_)) => {}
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
        self.write(&mut stream, &self.hello)?;
        let reader = stream.try_clone()?;
        let (news, traffic) = (self.reader.clone(), Arc::clone(&self.traffic));
        let wanted = Wanted { greeted: self.greeted, keep: self.keep, keeper: self.keeper.clone() };
        thread::spawn(move || listen(reader, connection, &wanted, &news, &traffic));
        Ok(stream)
    }

    /// Writes a line, counting it.
    fn write(&self, stream: &mut TcpStream, line: &str) -> std::io::Result<()> {
        self.traffic.sent.write_all(stream, line.as_bytes())
    }
}

/// What a connection's reader looks out for: the greeting, and the lines to keep.
struct Wanted {
    greeted: fn(&str) -> bool,
    keep: fn(&str) -> bool,
    keeper: Sender<String>,
}

/// Reads the guest's lines until the connection ends: reports its greeting and keeps the lines
/// wanted, then reports the end.
fn listen(
    mut stream: TcpStream,
    connection: u64,
    wanted: &Wanted,
    news: &Sender<Command>,
    traffic: &Traffic,
) {
    let mut lines = LineBuffer::default();
    let mut buffer = [0; 256];
    while let Ok(read @ 1..) = stream.read(&mut buffer) {
        let complete = lines.push(&buffer[..read]);
        traffic.received.arrived(read, complete.len());
        for line in complete {
            let Line::Text(text) = line else { continue };
            if (wanted.greeted)(&text) {
                let _ = news.send(Command::Greeted(connection));
            } else if (wanted.keep)(&text) {
                let _ = wanted.keeper.send(text);
            }
        }
    }
    let _ = news.send(Command::Lost(connection));
}

#[cfg(test)]
mod tests {
    use crate::testing::wait_for;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use super::*;
    use crate::traffic::Total;

    #[test]
    fn lines_pass_once_the_guest_has_greeted_and_the_link_reconnects_and_closes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let traffic = Arc::new(Traffic::default());
        let addr = listener.local_addr().unwrap();
        let link = LinkClient::spawn(addr, "hi\n".into(), |line| line == "hi", traffic.clone());
        let (mut guest, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hi");

        link.send("early\n".into());
        guest.write_all(b"noise\nhi\n").unwrap();
        wait_for(|| link.is_ready());
        link.send("on time\n".into());
        assert_eq!(lines.next().unwrap().unwrap(), "on time", "the early line is dropped");
        // Counted: the greeting and the line on time each way, not the early line.
        wait_for(|| traffic.sent.total().messages == 2);
        assert_eq!(traffic.sent.total(), Total { messages: 2, bytes: 11 });
        assert_eq!(traffic.received.total(), Total { messages: 2, bytes: 9 });

        drop((guest, lines));
        wait_for(|| !link.is_ready());
        let (again, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(again).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hi");
        drop(link);
        assert!(lines.next().is_none(), "closed when dropped");
    }

    #[test]
    fn the_guests_lines_asked_for_are_kept() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (greeted, keep) = (|line: &str| line == "hi", |line: &str| line.starts_with("news"));
        let link = LinkClient::spawn_keeping(addr, "hi\n".into(), greeted, keep, Arc::default());
        let (mut guest, _) = listener.accept().unwrap();
        guest.write_all(b"hi\nnews 1\nnoise\nnews 2\n").unwrap();
        wait_for(|| link.traffic().received.total().messages == 4);
        assert_eq!(link.heard(), ["news 1", "news 2"]);
        assert!(link.heard().is_empty(), "heard once");
    }
}
