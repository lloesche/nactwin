//! The host's end of a link, kept connected on a thread of its own.

use std::io::Read;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use crate::{Deadline, Line, LineBuffer, Traffic};

/// How long a connection attempt may take, and how long to wait before the next.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_millis(500);
/// Emulator limit for one local line. Reconnect a stalled peer before the next 1 Hz update.
const WRITE_TIMEOUT: Duration = Duration::from_millis(750);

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
/// (the greeting included) once written, and what the guest sends as it arrives. A client
/// that wants the guest's lines gets each of them, the greeting included, once the link knows
/// of it ([`LinkClient::spawn_receiving`]).
pub struct LinkClient {
    addr: SocketAddr,
    commands: Sender<Command>,
    ready: Arc<AtomicBool>,
    traffic: Arc<Traffic>,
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
        Self::spawn_receiving(addr, hello, greeted, traffic, |_| {})
    }

    /// The same, passing each line the guest sends to `receive` (on the link's reader thread).
    /// A greeting reaches it after the link is ready, so a line sent in answer to it passes.
    pub fn spawn_receiving(
        addr: SocketAddr,
        hello: String,
        greeted: fn(&str) -> bool,
        traffic: Arc<Traffic>,
        receive: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        Self::spawn_with_greeting(addr, hello, greeted, traffic, Vec::new, receive)
    }

    /// The same, calling `on_greet` on the link thread whenever the guest greets and writing the
    /// returned lines atomically as the link becomes ready, strictly ahead of any concurrent
    /// [`Self::send`] calls (including on reconnect).
    pub fn spawn_with_greeting(
        addr: SocketAddr,
        hello: String,
        greeted: fn(&str) -> bool,
        traffic: Arc<Traffic>,
        on_greet: impl Fn() -> Vec<String> + Send + Sync + 'static,
        receive: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        let (commands, inbox) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let link = Link {
            addr,
            hello,
            greeted,
            on_greet: Box::new(on_greet),
            receive: Arc::new(receive),
            inbox,
            reader: commands.clone(),
            ready: Arc::clone(&ready),
            traffic: Arc::clone(&traffic),
        };
        thread::spawn(move || link.run());
        Self { addr, commands, ready, traffic }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The guest is listening.
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    /// What the link has carried each way.
    pub fn traffic(&self) -> &Arc<Traffic> {
        &self.traffic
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

/// Produces initial lines to send atomically whenever the guest greets.
type OnGreet = dyn Fn() -> Vec<String> + Send + Sync;
/// What takes the guest's lines.
type Receive = dyn Fn(&str) + Send + Sync;

/// The link's thread: the only one that writes to the connection and sets `ready`.
struct Link {
    addr: SocketAddr,
    hello: String,
    greeted: fn(&str) -> bool,
    on_greet: Box<OnGreet>,
    receive: Arc<Receive>,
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
            self.ready.store(false, Ordering::Release);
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
                Ok(Command::Send(line)) if self.ready.load(Ordering::Acquire) => {
                    if self.write(stream, &line).is_err() {
                        return false;
                    }
                }
                Ok(Command::Send(_)) => {}
                Ok(Command::Greeted(greeted)) if greeted == connection => {
                    // Sample `on_greet` on the link thread so any `Command::Send` dropped just
                    // before `Greeted` strictly happens-before this snapshot, and flip `ready`
                    // only once the initial sync has been written.
                    for line in (self.on_greet)() {
                        if self.write(stream, &line).is_err() {
                            return false;
                        }
                    }
                    self.ready.store(true, Ordering::Release);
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
        let (news, greeted, traffic) =
            (self.reader.clone(), self.greeted, Arc::clone(&self.traffic));
        let receive = Arc::clone(&self.receive);
        thread::spawn(move || listen(reader, connection, greeted, &*receive, &news, &traffic));
        Ok(stream)
    }

    /// Writes a line, counting it.
    fn write(&self, stream: &mut TcpStream, line: &str) -> std::io::Result<()> {
        let mut writer = Deadline::after(WRITE_TIMEOUT).io(stream);
        self.traffic.sent.write_all(&mut writer, line.as_bytes())
    }
}

/// Reads the guest's lines until the connection ends: reports its greeting, passes each line
/// on, then reports the end.
fn listen(
    mut stream: TcpStream,
    connection: u64,
    greeted: fn(&str) -> bool,
    receive: &Receive,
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
            if greeted(&text) {
                // the link thread takes this before any line `receive` sends in answer
                let _ = news.send(Command::Greeted(connection));
            }
            receive(&text);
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
    fn the_guest_s_lines_are_received_and_an_answer_to_its_greeting_passes() {
        use std::sync::Mutex;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let answer: Arc<Mutex<Option<Sender<String>>>> = Arc::default();
        let (to_link, answers) = mpsc::channel::<String>();
        *answer.lock().unwrap() = Some(to_link);
        let (heard_by_link, answer_by_link) = (Arc::clone(&heard), Arc::clone(&answer));
        let link = LinkClient::spawn_receiving(
            addr,
            "hi\n".into(),
            |line| line == "hi",
            Arc::default(),
            move |line| {
                heard_by_link.lock().unwrap().push(line.to_owned());
                if line == "hi" {
                    let _ = answer_by_link.lock().unwrap().as_ref().unwrap().send("state\n".into());
                }
            },
        );
        let (mut guest, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hi");
        guest.write_all(b"before\nhi\nafter\n").unwrap();
        // the answer is sent from the receiving side as soon as the greeting arrives
        link.send(answers.recv_timeout(Duration::from_secs(5)).unwrap());
        assert_eq!(lines.next().unwrap().unwrap(), "state", "the answer passes");
        wait_for(|| heard.lock().unwrap().len() == 3);
        assert_eq!(*heard.lock().unwrap(), ["before", "hi", "after"]);
    }

    #[test]
    fn greeting_replies_pass_atomically_on_connect_and_reconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let link = LinkClient::spawn_with_greeting(
            addr,
            "hi\n".into(),
            |line| line == "hi",
            Arc::default(),
            || vec!["sync-1\n".into(), "sync-2\n".into()],
            |_| {},
        );
        for _ in 0..2 {
            let (mut guest, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "hi");
            // Sent before greeting: dropped, never interleaves ahead of `on_greet`.
            link.send("dropped\n".into());
            guest.write_all(b"hi\n").unwrap();
            assert_eq!(lines.next().unwrap().unwrap(), "sync-1");
            assert_eq!(lines.next().unwrap().unwrap(), "sync-2");
            wait_for(|| link.is_ready());
            link.send("after\n".into());
            assert_eq!(lines.next().unwrap().unwrap(), "after");
            drop((guest, lines));
            wait_for(|| !link.is_ready());
        }
    }
}
