//! The vehicle's end of the VUC link: a TCP connection to the machine's VUC port.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use nac_link::{Line, LineBuffer};

use crate::protocol::{GuestMessage, HostMessage, VERSION};

/// A connection to the emulated VUC.
#[derive(Debug)]
pub struct VucLink {
    stream: TcpStream,
    lines: LineBuffer,
    /// Messages received but not yet taken.
    received: std::collections::VecDeque<GuestMessage>,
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

/// Cuts a [`switch_off`] short from another thread, e.g. when the machine is to stop at once:
/// the link is closed, and the switch-off ends as [`SwitchOff::Closed`].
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
        let mut link = Self::open(addr, timeout)?;
        link.greet(deadline)?;
        Ok(link)
    }

    /// The TCP connection, not yet greeted.
    fn open(addr: SocketAddr, timeout: Duration) -> io::Result<Self> {
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_nodelay(true)?;
        Ok(Self { stream, lines: LineBuffer::default(), received: Default::default() })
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
        self.stream.write_all(message.line().as_bytes())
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
            for line in self.lines.push(&buffer[..read]) {
                // Unknown and malformed lines are skipped: the VUC may be newer.
                if let Line::Text(text) = line
                    && let Ok(Some(message)) = GuestMessage::parse(&text)
                {
                    self.received.push_back(message);
                }
            }
        }
    }

    /// Switches the ignition off and waits, until `deadline`, for the head unit to shut down
    /// and the VUC to cut its power, unless `abort` cuts it short.
    fn switch_off(&mut self, deadline: Instant, abort: &Abort) -> io::Result<SwitchOff> {
        self.send(&HostMessage::Ignition { on: false })?;
        loop {
            // The abort also closes the link, but a read already waiting isn't woken by that on
            // every platform (Windows): the wait goes in slices, looking at the abort between.
            if abort.is_aborted() {
                return Ok(SwitchOff::Closed);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(SwitchOff::TimedOut);
            }
            match self.receive_until(deadline.min(now + ABORT_SLICE)) {
                Ok(Some(GuestMessage::PowerOff)) => return Ok(SwitchOff::PoweredOff),
                Ok(Some(_) | None) => {}
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok(SwitchOff::Closed);
                }
                Err(err) => return Err(err),
            }
        }
    }
}

/// How often a switch-off in progress looks whether it has been [aborted](Abort).
const ABORT_SLICE: Duration = Duration::from_millis(200);

/// How long a running VUC takes at most to answer a greeting; one that doesn't isn't running
/// (yet).
pub const GREETING_TIMEOUT: Duration = Duration::from_secs(5);

/// Switches off the ignition of the machine whose VUC is at `addr`, as the driver does, and
/// waits up to `timeout` in all for the head unit to shut down, unless `abort` cuts it short.
/// Fails if the VUC doesn't answer within [`GREETING_TIMEOUT`].
pub fn switch_off(addr: SocketAddr, timeout: Duration, abort: &Abort) -> io::Result<SwitchOff> {
    let deadline = Instant::now() + timeout;
    let greeting = timeout.min(GREETING_TIMEOUT);
    let mut link = VucLink::open(addr, greeting)?;
    if !abort.watch(&link.stream)? {
        return Ok(SwitchOff::Closed);
    }
    let outcome =
        link.greet(Instant::now() + greeting).and_then(|()| link.switch_off(deadline, abort));
    match outcome {
        // However the closed link showed (an error, an end of stream), it was the abort.
        Err(_) if abort.is_aborted() => Ok(SwitchOff::Closed),
        outcome => outcome,
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!(
            switch_off(addr, Duration::from_secs(5), &Abort::default()).unwrap(),
            SwitchOff::PoweredOff
        );
        assert_eq!(guest.join().unwrap(), "hello 1\nignition off\n");
    }

    #[test]
    fn a_vuc_that_never_cuts_the_power_times_out_or_closes() {
        let (addr, guest) = vuc(VERSION, "mode visual-off\n");
        let outcome = switch_off(addr, Duration::from_millis(300), &Abort::default()).unwrap();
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
        let switching = thread::spawn(move || switch_off(addr, Duration::from_secs(30), &abort));
        thread::sleep(Duration::from_millis(300));
        aborter.abort();
        assert_eq!(switching.join().unwrap().unwrap(), SwitchOff::Closed);
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
        guest.join().unwrap();

        // Aborted before it began: nothing waits.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let outcome = switch_off(listener.local_addr().unwrap(), Duration::from_secs(30), &aborter);
        assert_eq!(outcome.unwrap(), SwitchOff::Closed);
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
