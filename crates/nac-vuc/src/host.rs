//! The vehicle's end of the VUC link: a TCP connection to the machine's VUC port.

use std::io::{self, Read};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use nac_link::deadline::{Deadline, Stop, stopped};
use nac_link::{Line, LineBuffer, Traffic};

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

/// How a switch-off ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchOff {
    /// The head unit shut down and the VUC cut its power.
    PoweredOff,
    /// The VUC didn't report the power off in time.
    TimedOut,
    /// The link closed first: the machine stopped, or the switch-off was [stopped](Stop).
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

    /// Switches the ignition off and waits, within `deadline`, for the head unit to shut down
    /// and the VUC to cut its power, unless `deadline`'s [`Stop`] cuts it short.
    fn switch_off(&mut self, deadline: Deadline<'_>) -> io::Result<SwitchOff> {
        self.send(&HostMessage::Ignition { on: false }, deadline)?;
        let powered_off = |message: &GuestMessage| matches!(message, GuestMessage::PowerOff);
        Ok(match self.wait(deadline, powered_off)? {
            Waited::Matched => SwitchOff::PoweredOff,
            Waited::Deadline => SwitchOff::TimedOut,
            Waited::Stopped | Waited::Closed => SwitchOff::Closed,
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

/// Switches off the ignition of the machine whose VUC is at `addr`, as the driver does, and
/// waits up to `timeout` in all for the head unit to shut down, unless `stop` cuts it short.
/// Fails if the VUC doesn't answer within [`GREETING_TIMEOUT`]. Counts into `traffic`.
pub fn switch_off(
    addr: SocketAddr,
    timeout: Duration,
    stop: &Stop,
    traffic: Arc<Traffic>,
) -> io::Result<SwitchOff> {
    let overall = Deadline::after(timeout).with_stop(stop);
    let greeting = overall.cap(GREETING_TIMEOUT);
    greeted(addr, greeting, traffic, SwitchOff::Closed, |link| link.switch_off(overall))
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
    let greeting = Deadline::after(SUPPLY_GREETING_TIMEOUT).with_stop(stop);
    greeted(addr, greeting, traffic, SupplyFail::Aborted, |link| {
        let send_deadline = Deadline::after(SUPPLY_GREETING_TIMEOUT).with_stop(stop);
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
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Instant;

    use super::*;

    /// A fake VUC: answers the greeting with `hello` (of `version`), then sends `script` once
    /// it has received `ignition off`. Returns what it received.
    fn vuc(version: u32, script: &'static str) -> (SocketAddr, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut received = Vec::new();
            let mut buffer = [0; 256];
            while !received.ends_with(b"ignition off\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                received.extend(&buffer[..read]);
                if received == b"hello 1\n" {
                    stream
                        .write_all(format!("hello {version}\nmode user-on\n").as_bytes())
                        .unwrap();
                }
            }
            stream.write_all(script.as_bytes()).unwrap();
            thread::sleep(Duration::from_millis(100));
            String::from_utf8(received).unwrap()
        });
        (addr, guest)
    }

    #[test]
    fn switching_off_waits_for_the_power_to_be_cut() {
        let script =
            "mode visual-off\nreached visual-off\nsomething new\nmode shutdown\npower off\n";
        let (addr, guest) = vuc(VERSION, script);
        let traffic = Arc::new(Traffic::default());
        assert_eq!(
            switch_off(addr, Duration::from_secs(5), &Stop::default(), traffic.clone()).unwrap(),
            SwitchOff::PoweredOff
        );
        assert_eq!(guest.join().unwrap(), "hello 1\nignition off\n");
        // Counted: both lines sent; the greeting, its mode and the script's five lines.
        assert_eq!(traffic.sent.total().messages, 2);
        assert_eq!(traffic.received.total().messages, 7);
    }

    #[test]
    fn a_vuc_that_never_cuts_the_power_times_out_or_closes() {
        let (addr, guest) = vuc(VERSION, "mode visual-off\n");
        // The time limit covers the greeting too: long enough for it on a loaded machine.
        let outcome =
            switch_off(addr, Duration::from_secs(2), &Stop::default(), Arc::default()).unwrap();
        assert!(matches!(outcome, SwitchOff::TimedOut | SwitchOff::Closed), "{outcome:?}");
        guest.join().unwrap();
    }

    #[test]
    fn a_switch_off_can_be_cut_short() {
        // A VUC that greets and then keeps the link open, saying nothing.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"hello 1\n").unwrap();
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest);
        });
        let stop = Stop::default();
        let stopper = stop.clone();
        let start = Instant::now();
        let switching =
            thread::spawn(move || switch_off(addr, Duration::from_secs(30), &stop, Arc::default()));
        thread::sleep(Duration::from_millis(300));
        stopper.stop();
        assert_eq!(switching.join().unwrap().unwrap(), SwitchOff::Closed);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
        guest.join().unwrap();

        // Stopped before it began: nothing waits.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let outcome = switch_off(
            listener.local_addr().unwrap(),
            Duration::from_secs(30),
            &stopper,
            Arc::default(),
        );
        assert_eq!(outcome.unwrap(), SwitchOff::Closed);
    }

    #[test]
    fn a_switch_off_can_be_cut_short_during_a_silent_greeting() {
        // A VUC port that accepts but never answers the greeting (e.g. early boot).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest);
        });
        let stop = Stop::default();
        let stopper = stop.clone();
        let start = Instant::now();
        let switching =
            thread::spawn(move || switch_off(addr, Duration::from_secs(30), &stop, Arc::default()));
        thread::sleep(Duration::from_millis(50));
        stopper.stop();
        assert_eq!(switching.join().unwrap().unwrap(), SwitchOff::Closed);
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        guest.join().unwrap();
    }

    /// A fake VUC that greets, then records what it receives until the link closes.
    fn listening_vuc() -> (SocketAddr, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let guest = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut hello = [0; 8];
            stream.read_exact(&mut hello).unwrap();
            stream.write_all(b"hello 1\nmode user-on\n").unwrap();
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest);
            String::from_utf8(rest).unwrap()
        });
        (addr, guest)
    }

    #[test]
    fn a_failing_supply_is_announced_and_held_up() {
        let (addr, guest) = listening_vuc();
        let start = Instant::now();
        let outcome =
            supply_fails(addr, Duration::from_millis(300), &Stop::default(), Arc::default())
                .unwrap();
        assert_eq!(outcome, SupplyFail::Announced);
        assert!(start.elapsed() >= Duration::from_millis(300));
        assert_eq!(guest.join().unwrap(), "supply low\n");
    }

    #[test]
    fn a_hold_up_can_be_cut_short() {
        let (addr, guest) = listening_vuc();
        let stop = Stop::default();
        let stopper = stop.clone();
        let start = Instant::now();
        let failing = thread::spawn(move || {
            supply_fails(addr, Duration::from_secs(30), &stop, Arc::default())
        });
        thread::sleep(Duration::from_millis(300));
        stopper.stop();
        assert_eq!(failing.join().unwrap().unwrap(), SupplyFail::Announced);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
        assert_eq!(guest.join().unwrap(), "supply low\n");

        // Stopped before it began: nothing connects, nothing is sent, nothing waits.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let outcome = supply_fails(
            listener.local_addr().unwrap(),
            Duration::from_secs(30),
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
        let start = Instant::now();
        let err = supply_fails(
            listener.local_addr().unwrap(),
            Duration::from_secs(30),
            &Stop::default(),
            Arc::default(),
        );
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    }

    #[test]
    fn another_protocol_version_is_refused() {
        let (addr, _guest) = vuc(2, "");
        let err = VucLink::connect(addr, Deadline::after(Duration::from_secs(5))).unwrap_err();
        assert!(err.to_string().contains("version 2"), "{err}");
    }

    #[test]
    fn a_silent_vuc_is_not_connected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let err = VucLink::connect(
            listener.local_addr().unwrap(),
            Deadline::after(Duration::from_millis(200)),
        );
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
}
