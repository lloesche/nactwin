//! The vehicle's end of the VUC link: a TCP connection to the machine's VUC port.

use std::io::{self, Read};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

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
    /// The link closed first: the machine stopped, or the switch-off was [aborted](Abort).
    Closed,
}

/// How a failing supply ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupplyFail {
    /// The VUC was told of the undervoltage (and held up until `holdup` elapsed, the link closed,
    /// or [`Abort::abort`] cut the hold-up short).
    Announced,
    /// [`Abort::abort`] cut it short before the VUC was told.
    Aborted,
}

/// Cuts a [`switch_off`] or the hold-up of a failing supply ([`supply_fails`]) short from another
/// thread, e.g. when the machine is to stop at once: the link is closed, a switch-off ends as
/// [`SwitchOff::Closed`], and a failing supply ends as [`SupplyFail::Aborted`] if aborted before
/// undervoltage was announced.
#[derive(Clone, Debug, Default)]
pub struct Abort(Arc<Mutex<AbortState>>);

#[derive(Debug, Default)]
struct AbortState {
    aborted: bool,
    /// The link of the switch-off in progress.
    link: Option<TcpStream>,
}

impl Abort {
    pub fn abort(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.aborted = true;
        if let Some(link) = state.link.take() {
            let _ = link.shutdown(Shutdown::Both);
        }
    }

    fn is_aborted(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).aborted
    }

    /// Lets [`abort`](Self::abort) close `stream`; false if it has been called already.
    fn watch(&self, stream: &TcpStream) -> io::Result<bool> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.aborted {
            state.link = Some(stream.try_clone()?);
        }
        Ok(!state.aborted)
    }
}

impl VucLink {
    /// Connects to the VUC at `addr` and greets it, within `timeout`. Fails unless the VUC
    /// answers in that time with this protocol version.
    pub fn connect(addr: SocketAddr, timeout: Duration) -> io::Result<Self> {
        let deadline = Instant::now() + timeout;
        let mut link = Self::open(addr, timeout, Arc::default())?;
        link.greet(deadline)?;
        Ok(link)
    }

    /// The TCP connection, not yet greeted, counting into `traffic`.
    fn open(addr: SocketAddr, timeout: Duration, traffic: Arc<Traffic>) -> io::Result<Self> {
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_nodelay(true)?;
        Ok(Self { stream, lines: LineBuffer::default(), received: Default::default(), traffic })
    }

    /// Says `hello` and waits until `deadline` for the VUC's.
    fn greet(&mut self, deadline: Instant) -> io::Result<()> {
        self.send(&HostMessage::Hello { version: VERSION })?;
        loop {
            match self.receive_until(deadline)? {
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

    pub fn send(&mut self, message: &HostMessage) -> io::Result<()> {
        self.traffic.sent.write_all(&mut self.stream, message.line().as_bytes())
    }

    /// The next message, waiting until `deadline`; `None` once it has passed. A closed link is
    /// an [`io::ErrorKind::UnexpectedEof`] error.
    pub fn receive_until(&mut self, deadline: Instant) -> io::Result<Option<GuestMessage>> {
        let mut buffer = [0; 1024];
        loop {
            if let Some(message) = self.received.pop_front() {
                return Ok(Some(message));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.stream.set_read_timeout(Some(left))?;
            let read = match self.stream.read(&mut buffer) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => read,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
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

    /// Waits until `deadline` for a message `until` accepts, unless the VUC closes the link
    /// or `abort` cuts the wait short.
    fn wait(
        &mut self,
        deadline: Instant,
        abort: &Abort,
        mut until: impl FnMut(&GuestMessage) -> bool,
    ) -> io::Result<Waited> {
        loop {
            // The abort also closes the link, but a read already waiting isn't woken by that on
            // every platform (Windows): the wait goes in slices, looking at the abort between.
            if abort.is_aborted() {
                return Ok(Waited::Aborted);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(Waited::Deadline);
            }
            match self.receive_until(deadline.min(now + ABORT_SLICE)) {
                Ok(Some(message)) if until(&message) => return Ok(Waited::Matched),
                Ok(_) => {}
                Err(_) if abort.is_aborted() => return Ok(Waited::Aborted),
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok(Waited::Closed);
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Switches the ignition off and waits, until `deadline`, for the head unit to shut down
    /// and the VUC to cut its power, unless `abort` cuts it short.
    fn switch_off(&mut self, deadline: Instant, abort: &Abort) -> io::Result<SwitchOff> {
        self.send(&HostMessage::Ignition { on: false })?;
        let powered_off = |message: &GuestMessage| matches!(message, GuestMessage::PowerOff);
        Ok(match self.wait(deadline, abort, powered_off)? {
            Waited::Matched => SwitchOff::PoweredOff,
            Waited::Deadline => SwitchOff::TimedOut,
            Waited::Aborted | Waited::Closed => SwitchOff::Closed,
        })
    }
}

/// How [`VucLink::wait`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waited {
    /// The message waited for came.
    Matched,
    Deadline,
    /// [`Abort::abort`] was called.
    Aborted,
    /// The VUC closed the link.
    Closed,
}

/// How often a wait on the link (a switch-off, a hold-up) looks whether it has been
/// [aborted](Abort).
const ABORT_SLICE: Duration = Duration::from_millis(200);

/// How long a running VUC takes at most to answer a greeting; one that doesn't isn't running
/// (yet).
pub const GREETING_TIMEOUT: Duration = Duration::from_secs(5);

/// Switches off the ignition of the machine whose VUC is at `addr`, as the driver does, and
/// waits up to `timeout` in all for the head unit to shut down, unless `abort` cuts it short.
/// Fails if the VUC doesn't answer within [`GREETING_TIMEOUT`]. Counts into `traffic`.
pub fn switch_off(
    addr: SocketAddr,
    timeout: Duration,
    abort: &Abort,
    traffic: Arc<Traffic>,
) -> io::Result<SwitchOff> {
    let deadline = Instant::now() + timeout;
    let greeting = timeout.min(GREETING_TIMEOUT);
    greeted(addr, greeting, traffic, abort, SwitchOff::Closed, |link| {
        link.switch_off(deadline, abort)
    })
}

/// How long a VUC told of a failing supply has to answer the greeting. A machine whose VUC
/// daemon isn't up yet still accepts the link (QEMU's port is there), but nobody answers: then
/// there is no firmware to warn, and the power goes without a hold-up after this short wait.
pub const SUPPLY_GREETING_TIMEOUT: Duration = Duration::from_millis(500);

/// Lets the supply of the machine whose VUC is at `addr` fail without a shutdown, as when the
/// battery is disconnected: tells the VUC that the supply is low, then holds the power up for
/// `holdup`, the time the head unit has before it is gone, unless `abort` cuts it short or the
/// link closes. Returns [`SupplyFail::Announced`] once the undervoltage was sent and the power may
/// be cut, or [`SupplyFail::Aborted`] if `abort` fired before the VUC was told. Fails, without
/// sending anything, if the VUC doesn't answer within [`SUPPLY_GREETING_TIMEOUT`]. Counts into
/// `traffic`.
pub fn supply_fails(
    addr: SocketAddr,
    holdup: Duration,
    abort: &Abort,
    traffic: Arc<Traffic>,
) -> io::Result<SupplyFail> {
    greeted(addr, SUPPLY_GREETING_TIMEOUT, traffic, abort, SupplyFail::Aborted, |link| {
        link.send(&HostMessage::Supply { low: true })?;
        link.wait(Instant::now() + holdup, abort, |_| false).map(|_| SupplyFail::Announced)
    })
}

/// Connects to the VUC at `addr` on a link `abort` can close, counting into `traffic`, greets it
/// within `greeting` and runs `talk` on the link. A link closed by `abort`, before or during it,
/// ends as `aborted`.
fn greeted<T>(
    addr: SocketAddr,
    greeting: Duration,
    traffic: Arc<Traffic>,
    abort: &Abort,
    aborted: T,
    talk: impl FnOnce(&mut VucLink) -> io::Result<T>,
) -> io::Result<T> {
    if abort.is_aborted() {
        return Ok(aborted);
    }
    let mut link = VucLink::open(addr, greeting, traffic)?;
    if !abort.watch(&link.stream)? {
        return Ok(aborted);
    }
    match link.greet(Instant::now() + greeting).and_then(|()| talk(&mut link)) {
        // However the closed link showed (an error, an end of stream), it was the abort.
        Err(_) if abort.is_aborted() => Ok(aborted),
        outcome => outcome,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread;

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
            switch_off(addr, Duration::from_secs(5), &Abort::default(), traffic.clone()).unwrap(),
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
            switch_off(addr, Duration::from_secs(2), &Abort::default(), Arc::default()).unwrap();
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
        let abort = Abort::default();
        let aborter = abort.clone();
        let start = Instant::now();
        let switching = thread::spawn(move || {
            switch_off(addr, Duration::from_secs(30), &abort, Arc::default())
        });
        thread::sleep(Duration::from_millis(300));
        aborter.abort();
        assert_eq!(switching.join().unwrap().unwrap(), SwitchOff::Closed);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
        guest.join().unwrap();

        // Aborted before it began: nothing waits.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let outcome = switch_off(
            listener.local_addr().unwrap(),
            Duration::from_secs(30),
            &aborter,
            Arc::default(),
        );
        assert_eq!(outcome.unwrap(), SwitchOff::Closed);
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
            supply_fails(addr, Duration::from_millis(300), &Abort::default(), Arc::default())
                .unwrap();
        assert_eq!(outcome, SupplyFail::Announced);
        assert!(start.elapsed() >= Duration::from_millis(300));
        assert_eq!(guest.join().unwrap(), "supply low\n");
    }

    #[test]
    fn a_hold_up_can_be_cut_short() {
        let (addr, guest) = listening_vuc();
        let abort = Abort::default();
        let aborter = abort.clone();
        let start = Instant::now();
        let failing = thread::spawn(move || {
            supply_fails(addr, Duration::from_secs(30), &abort, Arc::default())
        });
        thread::sleep(Duration::from_millis(300));
        aborter.abort();
        assert_eq!(failing.join().unwrap().unwrap(), SupplyFail::Announced);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
        assert_eq!(guest.join().unwrap(), "supply low\n");

        // Aborted before it began: nothing connects, nothing is sent, nothing waits.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let outcome = supply_fails(
            listener.local_addr().unwrap(),
            Duration::from_secs(30),
            &aborter,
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
            &Abort::default(),
            Arc::default(),
        );
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    }

    #[test]
    fn another_protocol_version_is_refused() {
        let (addr, _guest) = vuc(2, "");
        let err = VucLink::connect(addr, Duration::from_secs(5)).unwrap_err();
        assert!(err.to_string().contains("version 2"), "{err}");
    }

    #[test]
    fn a_silent_vuc_is_not_connected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let err = VucLink::connect(listener.local_addr().unwrap(), Duration::from_millis(200));
        assert_eq!(err.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
}
