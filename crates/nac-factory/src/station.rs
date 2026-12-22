//! The factory server on its end of the link: a TCP/IP stack of its own on the Ethernet frames
//! a QEMU `stream` netdev carries, and the FTP server on top.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant as StdInstant};

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp;
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpCidr};

use crate::connection::{DataConnection, Download, Line, LineReader, Outbox};
use crate::ftp::{Folder, Reply, Session, Transfer};
use crate::link::StreamLink;
use crate::script::{SCRIPT_NAME, install_script};
use crate::{FTP_PORT, PASSIVE_PORT, PREFIX, SERVER_ADDRESS};

/// The factory server's Ethernet address.
const SERVER_MAC: [u8; 6] = [0x02, 0x4e, 0x41, 0x43, 0xfa, 0xc7];
/// How long a read of the link waits before the stack runs again.
const TICK: Duration = Duration::from_millis(5);
/// How long the station waits for QEMU to serve the link.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const SOCKET_BUFFER: usize = 64 << 10;

/// What the factory serves: its script and the files it names.
#[derive(Debug, Clone, Default)]
pub struct Files {
    files: BTreeMap<String, Vec<u8>>,
}

impl Files {
    /// The factory of a firmware update: its script installing the resource tables `rct`
    /// (named `rct_name` on the server).
    pub fn for_update(rct_name: &str, rct: Vec<u8>) -> Self {
        let mut files = BTreeMap::new();
        files.insert(SCRIPT_NAME.to_owned(), install_script(rct_name).into_bytes());
        files.insert(rct_name.to_owned(), rct);
        Self { files }
    }
}

impl Folder for Files {
    fn get(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }
}

/// The running factory station; dropping it stops it.
///
/// The station runs until it is stopped or QEMU closes the link, when the machine ends. An
/// error ends it early: it is written to the station's log, and [`stop`](Self::stop) returns it.
pub struct Station {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

impl Station {
    /// Starts the station on the link QEMU serves at `link`, serving `files`, its log in `log`.
    pub fn start(link: SocketAddr, files: Files, mut log: impl Write + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let result = run(link, &files, &mut log, &stopping);
            if let Err(err) = &result {
                let _ = writeln!(log, "the factory station failed: {err}");
            }
            result
        });
        Self { stop, thread: Some(thread) }
    }

    /// Whether the station has ended, by an error or because QEMU closed the link; doesn't
    /// wait. [`stop`](Self::stop) then returns how it ended.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the station and returns how it ended: the error that ended it, if one did. Once
    /// it has returned that, it returns `Ok`.
    pub fn stop(&mut self) -> io::Result<()> {
        self.stop.store(true, Ordering::SeqCst);
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err(io::Error::other("the factory station panicked")),
            None => Ok(()),
        }
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// The FTP server's connections: the sockets and, while a client is connected, its state.
struct Server {
    control: SocketHandle,
    data: SocketHandle,
    client: Option<Client>,
}

/// A client's state: its session, the line it is sending, the replies on their way to it and
/// the file on its way over the data connection.
struct Client {
    session: Session,
    lines: LineReader,
    replies: Outbox,
    download: Option<Download>,
    /// The client said goodbye: the control connection closes once the replies are sent.
    closing: bool,
}

impl Client {
    fn new() -> Self {
        let session = Session::new(SERVER_ADDRESS, PASSIVE_PORT);
        let mut replies = Outbox::default();
        replies.queue(&session.greeting());
        Self { session, lines: LineReader::default(), replies, download: None, closing: false }
    }

    /// Takes a byte from the control connection, and answers the line it ends.
    fn receive(&mut self, byte: u8, files: &Files, log: &mut impl Write) -> io::Result<()> {
        match self.lines.push(byte) {
            None => {}
            Some(Line::TooLong) => {
                writeln!(log, "> (a line too long)\n< {}", Reply::LINE_TOO_LONG.trim_end())?;
                self.replies.queue(Reply::LINE_TOO_LONG);
            }
            Some(Line::Command(line)) => {
                let Reply { line: reply, transfer, close } = self.session.handle(&line, files);
                writeln!(log, "> {}< {}", line, reply.trim_end())?;
                self.replies.queue(&reply);
                self.closing |= close;
                if let Some(Transfer::Send(content)) = transfer {
                    self.download = Some(Download::new(content));
                }
            }
        }
        Ok(())
    }
}

impl DataConnection for tcp::Socket<'_> {
    fn may_send(&self) -> bool {
        tcp::Socket::may_send(self)
    }

    fn send(&mut self, data: &[u8]) -> io::Result<usize> {
        self.send_slice(data).map_err(io::Error::other)
    }

    fn close(&mut self) {
        tcp::Socket::close(self);
    }

    fn is_closed(&self) -> bool {
        // Past `FIN-WAIT-1` the client has everything up to the close.
        matches!(self.state(), tcp::State::FinWait2 | tcp::State::TimeWait | tcp::State::Closed)
    }
}

fn listening(sockets: &mut SocketSet<'_>) -> SocketHandle {
    let buffer = || tcp::SocketBuffer::new(vec![0; SOCKET_BUFFER]);
    sockets.add(tcp::Socket::new(buffer(), buffer()))
}

fn run(
    address: SocketAddr,
    files: &Files,
    log: &mut impl Write,
    stop: &AtomicBool,
) -> io::Result<()> {
    let Some(stream) = connect(address, stop)? else { return Ok(()) };
    stream.set_read_timeout(Some(TICK))?;
    let mut link = StreamLink::new(stream);
    let started = StdInstant::now();
    let now = || Instant::from_millis(started.elapsed().as_millis() as i64);

    let config = Config::new(HardwareAddress::Ethernet(EthernetAddress(SERVER_MAC)));
    let mut iface = Interface::new(config, &mut link, now());
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(SERVER_ADDRESS.into(), PREFIX));
    });
    let mut sockets = SocketSet::new(Vec::new());
    let mut server =
        Server { control: listening(&mut sockets), data: listening(&mut sockets), client: None };
    while !stop.load(Ordering::SeqCst) {
        if !link.read_stream()? {
            return Ok(()); // QEMU closed the link: the machine ended.
        }
        iface.poll(now(), &mut link, &mut sockets);
        serve(&mut server, &mut sockets, files, log)?;
        iface.poll(now(), &mut link, &mut sockets);
        if !link.write_stream()? {
            return Ok(());
        }
    }
    Ok(())
}

/// Connects to the link QEMU serves, retrying until it does; `None` if the station is stopped
/// first.
fn connect(link: SocketAddr, stop: &AtomicBool) -> io::Result<Option<TcpStream>> {
    let deadline = StdInstant::now() + CONNECT_TIMEOUT;
    loop {
        match TcpStream::connect_timeout(&link, Duration::from_secs(1)) {
            Ok(stream) => return Ok(Some(stream)),
            Err(_) if stop.load(Ordering::SeqCst) => return Ok(None),
            Err(err) if StdInstant::now() > deadline => return Err(err),
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Runs the FTP server's connections one step.
fn serve(
    server: &mut Server,
    sockets: &mut SocketSet<'_>,
    files: &Files,
    log: &mut impl Write,
) -> io::Result<()> {
    let control = sockets.get_mut::<tcp::Socket>(server.control);
    if !control.is_open() {
        // Ready for the next client.
        control.listen(FTP_PORT).map_err(io::Error::other)?;
        server.client = None;
    }
    if control.may_send() && server.client.is_none() {
        server.client = Some(Client::new());
    }
    if let Some(client) = &mut server.client {
        let mut chunk = [0; 1024];
        while control.can_recv() {
            let read = control.recv_slice(&mut chunk).map_err(io::Error::other)?;
            if read == 0 {
                break;
            }
            for &byte in &chunk[..read] {
                client.receive(byte, files, log)?;
            }
        }
    }

    // The download, before the data connection listens again: its close completes it.
    let data = sockets.get_mut::<tcp::Socket>(server.data);
    if let Some(client) = &mut server.client
        && let Some(download) = &mut client.download
        && download.step(&mut *data)?
    {
        client.download = None;
        client.replies.queue(Reply::TRANSFERRED);
    }
    if !data.is_open() {
        data.listen(PASSIVE_PORT).map_err(io::Error::other)?;
    }

    let control = sockets.get_mut::<tcp::Socket>(server.control);
    if let Some(client) = &mut server.client {
        if control.may_send() {
            client.replies.flush(|reply| control.send_slice(reply).map_err(io::Error::other))?;
        }
        if client.closing && client.replies.is_empty() && control.send_queue() == 0 {
            control.close();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};

    use nac_link::testing::accept;
    use smoltcp::wire::IpAddress;

    use super::*;
    use crate::UNIT_ADDRESS;

    /// The unit's end of the link: a stack of its own, as a client.
    struct Unit {
        link: StreamLink,
        iface: Interface,
        sockets: SocketSet<'static>,
        started: StdInstant,
    }

    impl Unit {
        fn now(&self) -> Instant {
            Instant::from_millis(self.started.elapsed().as_millis() as i64)
        }

        fn step(&mut self) {
            self.link.read_stream().unwrap();
            let now = self.now();
            self.iface.poll(now, &mut self.link, &mut self.sockets);
            assert!(self.link.write_stream().unwrap());
        }

        /// Runs until `done` gives a result, at most ten seconds.
        fn until<T>(&mut self, mut done: impl FnMut(&mut SocketSet<'static>) -> Option<T>) -> T {
            let deadline = StdInstant::now() + Duration::from_secs(10);
            loop {
                self.step();
                if let Some(result) = done(&mut self.sockets) {
                    return result;
                }
                assert!(StdInstant::now() < deadline, "timed out");
            }
        }
    }

    fn read_all(socket: &mut tcp::Socket, into: &mut Vec<u8>) {
        while socket.can_recv() {
            let mut chunk = [0; 4096];
            let read = socket.recv_slice(&mut chunk).unwrap();
            into.extend_from_slice(&chunk[..read]);
        }
    }

    #[test]
    fn the_unit_fetches_the_script_and_its_file() {
        // The test plays QEMU (serving the link) and the unit (a client stack on it).
        let qemu = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let link = qemu.local_addr().unwrap();
        let rct: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut station =
            Station::start(link, Files::for_update("rct.tar.gz", rct.clone()), io::sink());
        let stream = accept(&qemu);
        stream.set_read_timeout(Some(TICK)).unwrap();

        let mut link = StreamLink::new(stream);
        let mac = EthernetAddress([0x02, 0, 0, 0, 0, 4]);
        let mut iface = Interface::new(Config::new(mac.into()), &mut link, Instant::ZERO);
        iface.update_ip_addrs(|addrs| {
            addrs.push(IpCidr::new(UNIT_ADDRESS.into(), PREFIX)).unwrap();
        });
        let mut sockets = SocketSet::new(Vec::new());
        let control = listening(&mut sockets);
        let data = listening(&mut sockets);
        let mut unit = Unit { link, iface, sockets, started: StdInstant::now() };
        let server = |port| (IpAddress::from(SERVER_ADDRESS), port);
        let cx = unit.iface.context();
        unit.sockets.get_mut::<tcp::Socket>(control).connect(cx, server(FTP_PORT), 49152).unwrap();

        let mut said = Vec::new();
        let mut converse = |unit: &mut Unit, command: &str, expect: &str| {
            if !command.is_empty() {
                socket_send(unit, control, command);
            }
            unit.until(|sockets| {
                read_all(sockets.get_mut::<tcp::Socket>(control), &mut said);
                let text = String::from_utf8_lossy(&said).into_owned();
                text.contains(expect).then_some(())
            });
        };
        converse(&mut unit, "", "220 ");
        converse(&mut unit, "USER anonymous\r\n", "331 ");
        converse(&mut unit, "PASS x\r\n", "230 ");
        converse(&mut unit, "SIZE install.txt\r\n", "213 ");
        converse(&mut unit, &format!("SIZE {}\r\n", "x".repeat(2000)), "500 ");
        converse(&mut unit, "EPSV\r\n", "|||20021|");
        let cx = unit.iface.context();
        unit.sockets.get_mut::<tcp::Socket>(data).connect(cx, server(PASSIVE_PORT), 49153).unwrap();
        unit.until(|sockets| sockets.get_mut::<tcp::Socket>(data).may_send().then_some(()));
        socket_send(&mut unit, control, "RETR rct.tar.gz\r\n");
        // The file arrives on the data connection, read as it comes; then the transfer is done.
        let mut received = Vec::new();
        unit.until(|sockets| {
            read_all(sockets.get_mut::<tcp::Socket>(data), &mut received);
            read_all(sockets.get_mut::<tcp::Socket>(control), &mut said);
            let done = String::from_utf8_lossy(&said).contains("226 ");
            (done && !sockets.get_mut::<tcp::Socket>(data).may_recv()).then_some(())
        });
        assert_eq!(received, rct);
        drop(unit);
        station.stop().unwrap();
    }

    fn socket_send(unit: &mut Unit, handle: SocketHandle, text: &str) {
        unit.until(|sockets| sockets.get_mut::<tcp::Socket>(handle).may_send().then_some(()));
        let socket = unit.sockets.get_mut::<tcp::Socket>(handle);
        assert_eq!(socket.send_slice(text.as_bytes()).unwrap(), text.len());
    }
}
