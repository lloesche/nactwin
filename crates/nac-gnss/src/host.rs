//! The host's end of the position link: where the car is and the host's true UTC wall clock, told
//! to the emulated receiver.
//!
//! [`PositionLink`] keeps the link to a machine's position port connected
//! ([`nac_link::LinkClient`]), sends the car's fix and the host's UTC time whenever the receiver
//! greets (it started, or the link came back), sends the fix when the car moves, and repeats both
//! at least every [`REPEAT`]. Without the link the receiver reports its default, a car parked in
//! Hamburg ([`Fix::PARKED`]).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use nac_link::{LinkClient, Traffic};

use crate::fix::Fix;
use crate::protocol::{GuestMessage, HostMessage, VERSION};

/// How often the fix and host UTC time are repeated (at least every `REPEAT`, even while moving).
pub const REPEAT: Duration = Duration::from_secs(10);

/// Tells a machine's receiver where the car is, on a thread of its own until dropped.
pub struct PositionLink {
    commands: Sender<Command>,
}

enum Command {
    /// The receiver greeted.
    Greeted,
    Moved {
        fix: Fix,
        sky_open: bool,
    },
    Close,
}

impl PositionLink {
    /// Connects to the position port at `addr` with the car at `fix`.
    pub fn spawn(addr: SocketAddr, fix: Fix) -> Self {
        let (commands, inbox) = mpsc::channel();
        let greeted = commands.clone();
        let link = LinkClient::spawn_receiving(
            addr,
            HostMessage::Hello { version: VERSION }.line(),
            greets,
            Arc::new(Traffic::default()),
            move |line| {
                if greets(line) {
                    let _ = greeted.send(Command::Greeted);
                }
            },
        );
        thread::spawn(move || {
            let mut fix = fix;
            let mut sky_open = true;
            let mut last_time: Option<Instant> = None;
            loop {
                let due_time = match inbox.recv_timeout(REPEAT) {
                    Ok(Command::Moved { fix: moved, sky_open: open }) => {
                        fix = moved;
                        sky_open = open;
                        last_time.is_some_and(|sent| sent.elapsed() >= REPEAT)
                    }
                    Ok(Command::Greeted) | Err(RecvTimeoutError::Timeout) => true,
                    // dropping the link closes its connection
                    Ok(Command::Close) | Err(RecvTimeoutError::Disconnected) => return,
                };
                if due_time {
                    link.send(HostMessage::Time(SystemTime::now()).line());
                    last_time = Some(Instant::now());
                }
                let msg = if sky_open { HostMessage::Fix(fix) } else { HostMessage::BlindFix(fix) };
                link.send(msg.line());
            }
        });
        PositionLink { commands }
    }

    /// The car is at `fix` now, with `sky_open` indicating whether GNSS satellites are visible.
    pub fn move_to(&self, fix: Fix, sky_open: bool) {
        let _ = self.commands.send(Command::Moved { fix, sky_open });
    }
}

impl Drop for PositionLink {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

/// Whether a line of the guest is the receiver's greeting.
fn greets(line: &str) -> bool {
    matches!(GuestMessage::parse(line), Ok(Some(GuestMessage::Hello { .. })))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use nac_link::testing::accept;

    use super::*;

    #[test]
    fn the_receiver_is_told_the_fix_when_it_greets_and_when_the_car_moves() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = PositionLink::spawn(listener.local_addr().unwrap(), Fix::PARKED);
        let mut guest = accept(&listener);
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
        let before = SystemTime::now();
        guest.write_all(b"hello 1\n").unwrap();
        let time_line = lines.next().unwrap().unwrap();
        let after = SystemTime::now();
        let Ok(Some(HostMessage::Time(sent_utc))) = HostMessage::parse(&time_line) else {
            panic!("expected host UTC time on greet, got {time_line:?}");
        };
        assert!(
            sent_utc + Duration::from_millis(1) > before && sent_utc <= after,
            "sent {sent_utc:?} outside host clock ({before:?}..={after:?})"
        );
        assert_eq!(lines.next().unwrap().unwrap(), HostMessage::Fix(Fix::PARKED).to_string());
        let moved = Fix { latitude: 53.55, longitude: 9.99, ..Fix::PARKED };
        link.move_to(moved, true);
        assert_eq!(lines.next().unwrap().unwrap(), HostMessage::Fix(moved).to_string());
        let tunnel = Fix { latitude: 53.54, longitude: 9.92, speed: 22.0, ..Fix::PARKED };
        link.move_to(tunnel, false);
        assert_eq!(lines.next().unwrap().unwrap(), HostMessage::BlindFix(tunnel).to_string());
        drop(link);
        assert!(lines.next().is_none(), "closed with the owner");
    }
}
