//! The host's end of the position link: where the car is, told to the emulated receiver.
//!
//! [`PositionLink`] keeps the link to a machine's position port connected
//! ([`nac_link::LinkClient`]) and tells the receiver the car's current fix whenever it greets
//! (it started, or the link came back) and when the car moves; and again every
//! [`REPEAT`], for a receiver that missed it. Without the link the receiver reports its default,
//! a car parked in Frankfurt ([`Fix::PARKED`]).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use nac_link::{LinkClient, Traffic};

use crate::fix::Fix;
use crate::protocol::{GuestMessage, HostMessage, VERSION};

/// How often the fix is told again while the car stands still.
pub const REPEAT: Duration = Duration::from_secs(10);

/// Tells a machine's receiver where the car is, on a thread of its own until dropped.
pub struct PositionLink {
    commands: Sender<Command>,
}

enum Command {
    /// The receiver greeted.
    Greeted,
    Moved(Fix),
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
            loop {
                match inbox.recv_timeout(REPEAT) {
                    Ok(Command::Moved(moved)) => fix = moved,
                    Ok(Command::Greeted) | Err(RecvTimeoutError::Timeout) => {}
                    // dropping the link closes its connection
                    Ok(Command::Close) | Err(RecvTimeoutError::Disconnected) => return,
                }
                link.send(HostMessage::Fix(fix).line());
            }
        });
        PositionLink { commands }
    }

    /// The car is at `fix` now.
    pub fn move_to(&self, fix: Fix) {
        let _ = self.commands.send(Command::Moved(fix));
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

    use super::*;

    #[test]
    fn the_receiver_is_told_the_fix_when_it_greets_and_when_the_car_moves() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = PositionLink::spawn(listener.local_addr().unwrap(), Fix::PARKED);
        let (mut guest, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
        guest.write_all(b"hello 1\n").unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), HostMessage::Fix(Fix::PARKED).to_string());
        let moved = Fix { latitude: 53.55, longitude: 9.99, ..Fix::PARKED };
        link.move_to(moved);
        assert_eq!(lines.next().unwrap().unwrap(), HostMessage::Fix(moved).to_string());
        drop(link);
        assert!(lines.next().is_none(), "closed with the owner");
    }
}
