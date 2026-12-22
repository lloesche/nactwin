//! Passive non-blocking observer on the emulated VUC link (`nac-vuc`).
//!
//! Sends `hello 1` without altering the ignition or vehicle state, and records every lifecycle
//! mode transition (`reached <mode>`) and watchdog notification (`watchdog reset` / `watchdog
//! logged`) sent by `nac-vucd`. Reuses [`nac_link::LineBuffer`] for bounded line framing.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use nac_link::{Line, LineBuffer};
use nac_vuc::protocol::{GuestMessage, HostMessage, VERSION};
use nac_vuc::sys::AppMode;

/// Maximum number of distinct reached lifecycle modes recorded per start.
const MAX_MODES_RECORDED: usize = 32;
/// Maximum bytes drained per poll tick so a flooding guest cannot starve the main loop.
const MAX_BYTES_PER_POLL: usize = 256 * 1024;

/// Summary of events observed on the VUC link during one start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VucObservation {
    pub watchdog_resets: u32,
    pub watchdog_logged: u32,
    pub modes_reached: Vec<String>,
}

impl VucObservation {
    /// Whether the unit reached the `user-on` application mode in this start.
    pub fn reached_user_on(&self) -> bool {
        self.modes_reached.iter().any(|mode| mode == AppMode::UserOn.name())
    }
}

/// Non-blocking client watching the VUC link of the active start.
pub(crate) struct VucWatch {
    addr: SocketAddr,
    stream: Option<TcpStream>,
    lines: LineBuffer,
    observed: VucObservation,
}

impl VucWatch {
    /// Creates an unconnected watcher targeting `addr`.
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            stream: None,
            lines: LineBuffer::default(),
            observed: VucObservation::default(),
        }
    }

    /// Connects if disconnected and drains up to [`MAX_BYTES_PER_POLL`] bytes without blocking.
    pub fn poll(&mut self) {
        if self.stream.is_none() {
            let Ok(mut stream) = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100))
            else {
                return;
            };
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            if stream.write_all(HostMessage::Hello { version: VERSION }.line().as_bytes()).is_err()
            {
                return;
            }
            if stream.set_nonblocking(true).is_err() {
                return;
            }
            self.lines.reset();
            self.stream = Some(stream);
        }
        self.drain();
    }

    /// Drains any buffered bytes from an already-open connection without ever reconnecting
    /// (preventing accidental connection to a newly spawned start on the same port).
    pub fn drain(&mut self) {
        let mut buf = [0u8; 2048];
        let mut drained = 0usize;
        let mut disconnect = false;
        if let Some(stream) = self.stream.as_mut() {
            while drained < MAX_BYTES_PER_POLL {
                match stream.read(&mut buf) {
                    Ok(0) => {
                        disconnect = true;
                        break;
                    }
                    Ok(read) => {
                        drained += read;
                        for line in self.lines.push(&buf[..read]) {
                            handle_line(&mut self.observed, line);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        disconnect = true;
                        break;
                    }
                }
            }
        }
        if disconnect {
            self.stream = None;
            self.lines.reset();
        }
    }

    /// Whether the unit has reported `reached user-on` over the VUC link in this start.
    pub fn reached_user_on(&self) -> bool {
        self.observed.reached_user_on()
    }

    /// Drains remaining bytes from the current connection (without reconnecting) and returns the
    /// final [`VucObservation`].
    pub fn finish(mut self) -> VucObservation {
        self.drain();
        self.observed
    }
}

fn handle_line(observed: &mut VucObservation, line: Line) {
    let Line::Text(text) = line else {
        return;
    };
    match GuestMessage::parse(&text) {
        Ok(Some(GuestMessage::Watchdog { reset: true })) => {
            observed.watchdog_resets = observed.watchdog_resets.saturating_add(1);
        }
        Ok(Some(GuestMessage::Watchdog { reset: false })) => {
            observed.watchdog_logged = observed.watchdog_logged.saturating_add(1);
        }
        Ok(Some(GuestMessage::Reached(mode))) => {
            let name = mode.name().to_owned();
            if observed.modes_reached.len() < MAX_MODES_RECORDED
                && observed.modes_reached.last() != Some(&name)
            {
                observed.modes_reached.push(name);
            }
        }
        Ok(Some(_)) | Ok(None) => {}
        Err(err) => log::debug!("ignoring malformed VUC link message: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::net::TcpListener;
    use std::thread;

    use nac_link::testing::accept;

    use super::*;

    #[test]
    fn records_modes_and_watchdog_events_from_vuc_link() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut reader = io::BufReader::new(stream.try_clone().unwrap());
            let mut hello = String::new();
            reader.read_line(&mut hello).unwrap();
            assert_eq!(hello.trim(), "hello 1");
            let payload = concat!(
                "hello 1\n",
                "mode user-on\n",
                "reached user-on\n",
                "watchdog logged\n",
                "watchdog reset\n",
                "malformed_line\n",
            );
            stream.write_all(payload.as_bytes()).unwrap();
        });

        let mut watch = VucWatch::new(addr);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            watch.poll();
            if watch.observed.watchdog_resets == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        server.join().unwrap();

        assert!(watch.reached_user_on());
        let obs = watch.finish();
        assert_eq!(obs.modes_reached, vec!["user-on"]);
        assert_eq!(obs.watchdog_logged, 1);
        assert_eq!(obs.watchdog_resets, 1);
    }

    #[test]
    fn finish_never_reconnects_to_a_subsequent_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let watch = VucWatch::new(addr);
        assert!(!watch.reached_user_on());
        let obs = watch.finish();
        assert_eq!(obs, VucObservation::default());
        assert!(listener.accept().is_err(), "finish must not open a new connection");
    }
}
