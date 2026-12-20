//! The vehicle's end of the VUC link: a TCP connection to the machine's VUC port.

use std::io::{self, Read};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use nac_link::deadline::{Deadline, Stop, stopped};
use nac_link::{Line, LineBuffer, Traffic};

use crate::can::{Ignition, LifePhase};
use crate::protocol::{GuestMessage, HostMessage, VERSION};

/// A connection to the emulated VUC.
#[derive(Debug)]
pub struct VucLink {
    stream: TcpStream,
    lines: LineBuffer,
    /// Messages received but not yet taken.
    received: std::collections::VecDeque<GuestMessage>,
    traffic: Arc<Traffic>,
}

/// How a VUC shutdown ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shutdown {
    /// The head unit shut down and the VUC cut its power.
    PoweredOff,
    /// The VUC didn't report the power off in time.
    TimedOut,
    /// The link closed first: the machine stopped, or the shutdown was [stopped](Stop).
    Closed,
}

/// How a failing supply ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupplyFail {
    /// The VUC was told of the undervoltage (and held up until `holdup` elapsed, the link closed,
    /// or [`Stop::stop`] cut the hold-up short).
    Announced,
    /// [`Stop::stop`] cut it short before the VUC was told.
    Aborted,
}

impl VucLink {
    /// Connects to the VUC at `addr` and greets it, within `deadline`. Fails unless the VUC
    /// answers in that time with this protocol version.
    pub fn connect(addr: SocketAddr, deadline: Deadline<'_>) -> io::Result<Self> {
        let mut link = Self::open(addr, deadline, Arc::default())?;
        link.greet(deadline)?;
        Ok(link)
    }

    /// The TCP connection, not yet greeted, counting into `traffic`.
    fn open(addr: SocketAddr, deadline: Deadline<'_>, traffic: Arc<Traffic>) -> io::Result<Self> {
        let stream = deadline.connect(addr)?;
        stream.set_nodelay(true)?;
        Ok(Self { stream, lines: LineBuffer::default(), received: Default::default(), traffic })
    }

    /// Says `hello` and waits within `deadline` for the VUC's.
    fn greet(&mut self, deadline: Deadline<'_>) -> io::Result<()> {
        self.send(&HostMessage::Hello { version: VERSION }, deadline)?;
        loop {
            match self.receive(deadline)? {
                Some(GuestMessage::Hello { version: VERSION }) => return Ok(()),
                Some(GuestMessage::Hello { version }) => {
                    return Err(io::Error::other(format!(
                        "the VUC speaks protocol version {version}, not {VERSION}"
                    )));
                }
                Some(_) => {}
                None => {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "the VUC didn't answer"));
                }
            }
        }
    }

    /// Sends `message` within `deadline`, counting it once written.
    pub fn send(&mut self, message: &HostMessage, deadline: Deadline<'_>) -> io::Result<()> {
        self.traffic.sent.write_all(&mut deadline.io(&mut self.stream), message.line().as_bytes())
    }

    /// The next message, waiting within `deadline`; `None` once it has expired. A closed link is
    /// an [`io::ErrorKind::UnexpectedEof`] error, and a set [`Stop`] returns a [`stopped`] error.
    pub fn receive(&mut self, deadline: Deadline<'_>) -> io::Result<Option<GuestMessage>> {
        let mut buffer = [0; 1024];
        let mut io = deadline.io(&mut self.stream);
        loop {
            if let Some(message) = self.received.pop_front() {
                return Ok(Some(message));
            }
            let read = match io.read(&mut buffer) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => read,
                Err(err) if err.kind() == io::ErrorKind::TimedOut => return Ok(None),
                Err(err) => return Err(err),
            };
            let lines = self.lines.push(&buffer[..read]);
            self.traffic.received.arrived(read, lines.len());
            for line in lines {
                // Unknown and malformed lines are skipped: the VUC may be newer.
                if let Line::Text(text) = line
                    && let Ok(Some(message)) = GuestMessage::parse(&text)
                {
                    self.received.push_back(message);
                }
            }
        }
    }

    /// Waits within `deadline` for a message `until` accepts, unless the VUC closes the link or
    /// `deadline`'s [`Stop`] cuts the wait short.
    fn wait(
        &mut self,
        deadline: Deadline<'_>,
        mut until: impl FnMut(&GuestMessage) -> bool,
    ) -> io::Result<Waited> {
        loop {
            match self.receive(deadline) {
                Ok(Some(message)) if until(&message) => return Ok(Waited::Matched),
                Ok(Some(_)) => {}
                Ok(None) => return Ok(Waited::Deadline),
                Err(err) if stopped(&err) => return Ok(Waited::Stopped),
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok(Waited::Closed);
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Sends `messages` within `send_deadline`, then waits within `wait_deadline` for `power off`,
    /// unless [`Stop`] cuts it short.
    fn shutdown(
        &mut self,
        messages: &[HostMessage],
        send_deadline: Deadline<'_>,
        wait_deadline: Deadline<'_>,
    ) -> io::Result<Shutdown> {
        for message in messages {
            self.send(message, send_deadline)?;
        }
        let powered_off = |message: &GuestMessage| matches!(message, GuestMessage::PowerOff);
        Ok(match self.wait(wait_deadline, powered_off)? {
            Waited::Matched => Shutdown::PoweredOff,
            Waited::Deadline => Shutdown::TimedOut,
            Waited::Stopped | Waited::Closed => Shutdown::Closed,
        })
    }
}

/// How [`VucLink::wait`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waited {
    /// The message waited for came.
    Matched,
    Deadline,
    /// The deadline's [`Stop`] was set.
    Stopped,
    /// The VUC closed the link.
    Closed,
}

/// How long a running VUC takes at most to answer a greeting; one that doesn't isn't running
/// (yet).
pub const GREETING_TIMEOUT: Duration = Duration::from_secs(5);

/// Connects to the VUC at `addr`, sends `messages`, and waits up to `timeout` in all for
/// `power off`, unless `stop` cuts it short.
fn run_shutdown(
    addr: SocketAddr,
    messages: &[HostMessage],
    timeout: Duration,
    stop: &Stop,
    traffic: Arc<Traffic>,
) -> io::Result<Shutdown> {
    let overall = Deadline::after(timeout).with_stop(stop);
    let greeting = overall.cap(GREETING_TIMEOUT);
    greeted(addr, greeting, traffic, Shutdown::Closed, |link| {
        link.shutdown(messages, overall, overall)
    })
}

/// Asks the VUC at `addr` for a normal ignition-off → standby shutdown (`VisualOff` → `01 02 01`,
/// flushing persistence to flash), as when closing the desktop app once the unit is fully
/// operational, and waits up to `timeout` in all for `power off`, unless `stop` cuts it short.
/// Fails if the VUC doesn't answer within [`GREETING_TIMEOUT`]. Counts into `traffic`.
pub fn normal_shutdown(
    addr: SocketAddr,
    timeout: Duration,
    stop: &Stop,
    traffic: Arc<Traffic>,
) -> io::Result<Shutdown> {
    // Both Ignition(Off) and ShutdownMedia(true) are sent before LifePhase(Standby):
    // - with OPTION_SHUTDOWN_MEDIA_EVO off, Ignition(Off) requests VisualOff and ShutdownMedia
    //   is ignored;
    // - with OPTION_SHUTDOWN_MEDIA_EVO on, Ignition(Off) keeps the screen on until the rising
    //   ShutdownMedia(true) edge (which requires ignition off) requests VisualOff.
    // LifePhase(Standby) then commits the VUC to normal shutdown (01 02 01) once VisualOff is
    // acknowledged (or at once if already in VisualOff).
    run_shutdown(
        addr,
        &[
            HostMessage::Ignition(Ignition::Off),
            HostMessage::ShutdownMedia { active: true },
            HostMessage::LifePhase(LifePhase::Standby),
        ],
        timeout,
        stop,
        traffic,
    )
}

/// Asks the VUC at `addr` for a fast shutdown without SPY (`01 11`, 12 s), as when closing the
/// desktop app during early boot before the unit is fully operational, and waits up to `timeout`
/// in all for `power off`, unless `stop` cuts it short. Fails if the VUC doesn't answer within
/// [`GREETING_TIMEOUT`]. Counts into `traffic`.
pub fn fast_shutdown(
    addr: SocketAddr,
    timeout: Duration,
    stop: &Stop,
    traffic: Arc<Traffic>,
) -> io::Result<Shutdown> {
    run_shutdown(addr, &[HostMessage::FastShutdown], timeout, stop, traffic)
}

/// How long a VUC told of a failing supply has to answer the greeting. A machine whose VUC
/// daemon isn't up yet still accepts the link (QEMU's port is there), but nobody answers: then
/// there is no firmware to warn, and the power goes without a hold-up after this short wait.
pub const SUPPLY_GREETING_TIMEOUT: Duration = Duration::from_millis(500);

/// Lets the supply of the machine whose VUC is at `addr` fail without a shutdown, as when the
/// battery is disconnected: tells the VUC that the supply is low, then holds the power up for
/// `holdup`, the time the head unit has before it is gone, unless `stop` cuts it short or the
/// link closes. Returns [`SupplyFail::Announced`] once the undervoltage was sent and the power may
/// be cut, or [`SupplyFail::Aborted`] if `stop` fired before the VUC was told. Fails, without
/// sending anything, if the VUC doesn't answer within [`SUPPLY_GREETING_TIMEOUT`]. Counts into
/// `traffic`.
pub fn supply_fails(
    addr: SocketAddr,
    holdup: Duration,
    stop: &Stop,
    traffic: Arc<Traffic>,
) -> io::Result<SupplyFail> {
    supply_fails_with(addr, SUPPLY_GREETING_TIMEOUT, holdup, stop, traffic)
}

fn supply_fails_with(
    addr: SocketAddr,
    greeting_timeout: Duration,
    holdup: Duration,
    stop: &Stop,
    traffic: Arc<Traffic>,
) -> io::Result<SupplyFail> {
    let greeting = Deadline::after(greeting_timeout).with_stop(stop);
    greeted(addr, greeting, traffic, SupplyFail::Aborted, |link| {
        let send_deadline = Deadline::after(greeting_timeout).with_stop(stop);
        link.send(&HostMessage::Supply { low: true }, send_deadline)?;
        link.wait(Deadline::after(holdup).with_stop(stop), |_| false).map(|_| SupplyFail::Announced)
    })
}

/// Connects to the VUC at `addr`, counting into `traffic`, greets it within `greeting` and runs
/// `talk` on the link. Stopping before or during the greeting ends as `aborted`.
fn greeted<T>(
    addr: SocketAddr,
    greeting: Deadline<'_>,
    traffic: Arc<Traffic>,
    aborted: T,
    talk: impl FnOnce(&mut VucLink) -> io::Result<T>,
) -> io::Result<T> {
    if greeting.is_stopped() {
        return Ok(aborted);
    }
    let outcome = VucLink::open(addr, greeting, traffic).and_then(|mut link| {
        link.greet(greeting)?;
        talk(&mut link)
    });
    match outcome {
        Err(err) if stopped(&err) => Ok(aborted),
        outcome => outcome,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    /// Generous deadline for loopback handshakes that must succeed regardless of host load.
    const GENEROUS: Duration = Duration::from_secs(60);
    /// Short timeout for deliberate timeout paths once the handshake has completed.
    const SHORT_TIMEOUT: Duration = Duration::from_millis(50);

    fn read_line(reader: &mut BufReader<TcpStream>) -> String {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF while waiting for host line");
        line
    }

    /// Reads to EOF so the peer never drops the socket before the client finishes reading.
    fn drain_until_eof(reader: &mut BufReader<TcpStream>) {
        let mut rest = Vec::new();
        let _ = reader.read_to_end(&mut rest);
    }

    /// A loopback VUC that answers `hello 1\n` with `hello {version}\nmode user-on\n`, then reads
    /// one command line, writes `script`, and waits for the host to close the link.
    fn scripted_vuc(
        version: u32,
        script: &'static str,
    ) -> (SocketAddr, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut received = read_line(&mut reader);
            stream.write_all(format!("hello {version}\nmode user-on\n").as_bytes()).unwrap();
            let mut command = String::new();
            if reader.read_line(&mut command).unwrap() > 0 {
                received.push_str(&command);
                stream.write_all(script.as_bytes()).unwrap();
                drain_until_eof(&mut reader);
            }
            received
        });
        (addr, guest)
    }

    #[test]
    fn fast_shutdown_sends_fast_shutdown_and_waits_for_power_off() {
        let script = "something new\nmode shutdown\npower off\n";
        let (addr, guest) = scripted_vuc(VERSION, script);
        let traffic = Arc::new(Traffic::default());
        assert_eq!(
            fast_shutdown(addr, GENEROUS, &Stop::default(), traffic.clone()).unwrap(),
            Shutdown::PoweredOff
        );
        assert_eq!(guest.join().unwrap(), "hello 1\nfast-shutdown\n");
        // Counted: two lines sent; the greeting, its mode and the script's three lines.
        assert_eq!(traffic.sent.total().messages, 2);
        assert_eq!(traffic.received.total().messages, 5);
    }

    #[test]
    fn a_vuc_that_never_cuts_the_power_times_out_or_closes() {
        // 1. Peer stays open without sending `power off`: times out after greeting succeeds.
        let (addr, guest) = scripted_vuc(VERSION, "mode shutdown\n");
        let stop = Stop::default();
        let outcome = greeted(
            addr,
            Deadline::after(GENEROUS).with_stop(&stop),
            Arc::default(),
            Shutdown::Closed,
            |link| {
                link.shutdown(
                    &[HostMessage::FastShutdown],
                    Deadline::after(GENEROUS).with_stop(&stop),
                    Deadline::after(SHORT_TIMEOUT).with_stop(&stop),
                )
            },
        )
        .unwrap();
        assert_eq!(outcome, Shutdown::TimedOut);
        assert_eq!(guest.join().unwrap(), "hello 1\nfast-shutdown\n");

        // 2. Peer closes the link without sending `power off`: returns `Closed` immediately.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            assert_eq!(read_line(&mut reader), "hello 1\n");
            stream.write_all(b"hello 1\n").unwrap();
            assert_eq!(read_line(&mut reader), "fast-shutdown\n");
            stream.write_all(b"mode shutdown\n").unwrap();
        });
        assert_eq!(
            fast_shutdown(addr, GENEROUS, &Stop::default(), Arc::default()).unwrap(),
            Shutdown::Closed
        );
        guest.join().unwrap();
    }

    #[test]
    fn a_fast_shutdown_can_be_cut_short() {
        // A VUC that greets, reads `fast-shutdown`, signals the test, then stays silent until EOF.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            assert_eq!(read_line(&mut reader), "hello 1\n");
            stream.write_all(b"hello 1\n").unwrap();
            assert_eq!(read_line(&mut reader), "fast-shutdown\n");
            waiting_tx.send(()).unwrap();
            drain_until_eof(&mut reader);
        });
        let stop = Stop::default();
        let stopper = stop.clone();
        let shutting_down =
            thread::spawn(move || fast_shutdown(addr, GENEROUS, &stop, Arc::default()));
        waiting_rx.recv().unwrap();
        stopper.stop();
        assert_eq!(shutting_down.join().unwrap().unwrap(), Shutdown::Closed);
        guest.join().unwrap();

        // Stopped before it began: nothing connects, nothing waits.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let outcome =
            fast_shutdown(listener.local_addr().unwrap(), GENEROUS, &stopper, Arc::default());
        assert_eq!(outcome.unwrap(), Shutdown::Closed);
        assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn a_fast_shutdown_can_be_cut_short_during_a_silent_greeting() {
        // A VUC port that accepts and receives `hello 1`, signals the test, and never answers.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let guest = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            assert_eq!(read_line(&mut reader), "hello 1\n");
            waiting_tx.send(()).unwrap();
            drain_until_eof(&mut reader);
        });
        let stop = Stop::default();
        let stopper = stop.clone();
        let shutting_down =
            thread::spawn(move || fast_shutdown(addr, GENEROUS, &stop, Arc::default()));
        waiting_rx.recv().unwrap();
        stopper.stop();
        assert_eq!(shutting_down.join().unwrap().unwrap(), Shutdown::Closed);
        guest.join().unwrap();
    }

    #[test]
    fn a_failing_supply_is_announced_and_held_up() {
        let (addr, guest) = scripted_vuc(VERSION, "");
        let outcome =
            supply_fails_with(addr, GENEROUS, SHORT_TIMEOUT, &Stop::default(), Arc::default())
                .unwrap();
        assert_eq!(outcome, SupplyFail::Announced);
        assert_eq!(guest.join().unwrap(), "hello 1\nsupply low\n");
    }

    #[test]
    fn a_hold_up_can_be_cut_short() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (announced_tx, announced_rx) = mpsc::channel();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            assert_eq!(read_line(&mut reader), "hello 1\n");
            stream.write_all(b"hello 1\nmode user-on\n").unwrap();
            let line = read_line(&mut reader);
            announced_tx.send(()).unwrap();
            drain_until_eof(&mut reader);
            line
        });
        let stop = Stop::default();
        let stopper = stop.clone();
        let failing = thread::spawn(move || {
            supply_fails_with(addr, GENEROUS, GENEROUS, &stop, Arc::default())
        });
        announced_rx.recv().unwrap();
        stopper.stop();
        assert_eq!(failing.join().unwrap().unwrap(), SupplyFail::Announced);
        assert_eq!(guest.join().unwrap(), "supply low\n");

        // Stopped before it began: nothing connects, nothing is sent, nothing waits.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let outcome = supply_fails_with(
            listener.local_addr().unwrap(),
            GENEROUS,
            GENEROUS,
            &stopper,
            Arc::default(),
        )
        .unwrap();
        assert_eq!(outcome, SupplyFail::Aborted);
        assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn a_silent_vuc_gets_no_hold_up() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let err = supply_fails_with(
            listener.local_addr().unwrap(),
            SHORT_TIMEOUT,
            GENEROUS,
            &Stop::default(),
            Arc::default(),
        );
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn another_protocol_version_is_refused() {
        let (addr, guest) = scripted_vuc(2, "");
        let err = VucLink::connect(addr, Deadline::after(GENEROUS)).unwrap_err();
        assert!(err.to_string().contains("version 2"), "{err}");
        assert_eq!(guest.join().unwrap(), "hello 1\n");
    }

    #[test]
    fn a_silent_vuc_is_not_connected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let err = VucLink::connect(listener.local_addr().unwrap(), Deadline::after(SHORT_TIMEOUT));
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn fast_shutdown_returns_immediately_when_vuc_greets_with_power_off() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            assert_eq!(read_line(&mut reader), "hello 1\n");
            stream.write_all(b"hello 1\nmode shutdown\npower off\n").unwrap();
            // Keep socket open until the host closes; ignoring the buffered PowerOff would block.
            drain_until_eof(&mut reader);
        });
        assert_eq!(
            fast_shutdown(addr, GENEROUS, &Stop::default(), Arc::default()).unwrap(),
            Shutdown::PoweredOff
        );
        guest.join().unwrap();
    }

    #[test]
    fn fast_shutdown_timeout_releases_socket_for_supply_fails_while_stop_lives() {
        // A single-client VUC port (like QEMU's): accepts connection 2 only after connection 1
        // reaches EOF cleanly.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(first.try_clone().unwrap());
            assert_eq!(read_line(&mut reader), "hello 1\n");
            first.write_all(b"hello 1\nmode shutdown\n").unwrap();
            assert_eq!(read_line(&mut reader), "fast-shutdown\n");
            drain_until_eof(&mut reader);
            drop((reader, first));

            let (mut second, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(second.try_clone().unwrap());
            assert_eq!(read_line(&mut reader), "hello 1\n");
            second.write_all(b"hello 1\n").unwrap();
            let supply = read_line(&mut reader);
            drain_until_eof(&mut reader);
            supply
        });

        let stop_shutdown = Stop::default();
        let outcome = greeted(
            addr,
            Deadline::after(GENEROUS).with_stop(&stop_shutdown),
            Arc::default(),
            Shutdown::Closed,
            |link| {
                link.shutdown(
                    &[HostMessage::FastShutdown],
                    Deadline::after(GENEROUS).with_stop(&stop_shutdown),
                    Deadline::after(SHORT_TIMEOUT).with_stop(&stop_shutdown),
                )
            },
        )
        .unwrap();
        assert_eq!(outcome, Shutdown::TimedOut);
        // `stop_shutdown` stays alive here (as in `QemuMachine`), yet `supply_fails_with` must
        // immediately connect and deliver `supply low`.
        supply_fails_with(addr, GENEROUS, SHORT_TIMEOUT, &Stop::default(), Arc::default()).unwrap();
        drop(stop_shutdown);
        assert_eq!(guest.join().unwrap(), "supply low\n");
    }

    #[test]
    fn normal_shutdown_sends_ignition_off_shutdown_media_and_standby_and_waits_for_power_off() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut received = read_line(&mut reader);
            stream.write_all(b"hello 1\nmode user-on\n").unwrap();
            for _ in 0..3 {
                received.push_str(&read_line(&mut reader));
            }
            stream
                .write_all(b"mode visual-off\nreached visual-off\nmode shutdown\npower off\n")
                .unwrap();
            drain_until_eof(&mut reader);
            received
        });
        let traffic = Arc::new(Traffic::default());
        assert_eq!(
            normal_shutdown(addr, GENEROUS, &Stop::default(), traffic.clone()).unwrap(),
            Shutdown::PoweredOff
        );
        assert_eq!(
            guest.join().unwrap(),
            "hello 1\nignition off\nshutdown-media on\nphase standby\n"
        );
        assert_eq!(traffic.sent.total().messages, 4);
        assert_eq!(traffic.received.total().messages, 6);
    }

    #[test]
    fn normal_shutdown_returns_immediately_when_vuc_greets_with_power_off_and_respects_stop() {
        // Already powered off on greeting.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            assert_eq!(read_line(&mut reader), "hello 1\n");
            stream.write_all(b"hello 1\nmode shutdown\npower off\n").unwrap();
            drain_until_eof(&mut reader);
        });
        assert_eq!(
            normal_shutdown(addr, GENEROUS, &Stop::default(), Arc::default()).unwrap(),
            Shutdown::PoweredOff
        );
        guest.join().unwrap();

        // Cut short by Stop while waiting for power off.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (sent_tx, sent_rx) = mpsc::channel();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            assert_eq!(read_line(&mut reader), "hello 1\n");
            stream.write_all(b"hello 1\nmode user-on\n").unwrap();
            for expected in ["ignition off\n", "shutdown-media on\n", "phase standby\n"] {
                assert_eq!(read_line(&mut reader), expected);
            }
            sent_tx.send(()).unwrap();
            drain_until_eof(&mut reader);
        });
        let stop = Stop::default();
        let worker_stop = stop.clone();
        let handle =
            thread::spawn(move || normal_shutdown(addr, GENEROUS, &worker_stop, Arc::default()));
        sent_rx.recv_timeout(GENEROUS).unwrap();
        stop.stop();
        assert_eq!(handle.join().unwrap().unwrap(), Shutdown::Closed);
        guest.join().unwrap();
    }
}
