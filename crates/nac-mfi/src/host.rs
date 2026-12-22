//! The host's end of the chip link: a [`Chip`] answers what the firmware's transfers ask.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;

use nac_i2c::{Device, Message, Nack, Transfer};
use nac_link::{LinkClient, Traffic};

use crate::link::{GuestMessage, HostMessage, VERSION};

/// An authentication chip: a device on the I2C bus with a reset line.
pub trait Chip: Device + Send {
    /// Holds the chip in reset, or lets it start afresh.
    fn hold_reset(&mut self, held: bool);
}

/// A chip connected to a running machine, served on a thread of its own until dropped. While no
/// chip is connected, the firmware's transfers fail as on a unit without one.
pub struct ChipLink {
    events: Sender<Event>,
}

enum Event {
    Line(String),
    Close,
}

impl ChipLink {
    /// Connects `chip` to the machine whose chip link is at `addr`.
    pub fn spawn(addr: SocketAddr, mut chip: Box<dyn Chip>) -> Self {
        let (events, inbox) = mpsc::channel();
        let lines = events.clone();
        let link = LinkClient::spawn_receiving(
            addr,
            HostMessage::Hello { version: VERSION }.line(),
            |line| {
                matches!(GuestMessage::parse(line), Ok(GuestMessage::Hello { version: VERSION }))
            },
            Arc::new(Traffic::default()),
            move |line| {
                let _ = lines.send(Event::Line(line.to_owned()));
            },
        );
        thread::spawn(move || {
            while let Ok(Event::Line(line)) = inbox.recv() {
                match GuestMessage::parse(&line) {
                    Ok(GuestMessage::Hello { version: VERSION }) => {
                        log::info!("authentication chip connected");
                        link.send(HostMessage::Chip.line());
                    }
                    Ok(GuestMessage::Hello { version }) => log::warn!(
                        "authentication chip: the guest speaks version {version} of the link, \
                         not {VERSION}"
                    ),
                    Ok(GuestMessage::Reset { high }) => chip.hold_reset(!high),
                    Ok(GuestMessage::Transfer(transfer)) => {
                        link.send(answer(chip.as_mut(), &transfer).line());
                    }
                    Err(err) => log::warn!("authentication chip: {err}"),
                }
            }
        });
        Self { events }
    }
}

impl Drop for ChipLink {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Close);
    }
}

/// Carries out a transfer on the chip; the first message it refuses ends it.
fn answer(chip: &mut dyn Chip, transfer: &Transfer) -> HostMessage {
    let seq = transfer.seq;
    let mut read = Vec::new();
    let result = transfer.messages.iter().try_for_each(|message| match message {
        Message::Write { data, .. } => chip.write(data),
        Message::Read { len, .. } => {
            let start = read.len();
            read.resize(start + len, 0);
            chip.read(&mut read[start..])
        }
    });
    chip.stop();
    match result {
        Ok(()) => HostMessage::Done { seq, read },
        Err(Nack) => HostMessage::Nack { seq },
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use nac_link::testing::accept;

    use super::*;

    /// Reads back the last byte written; refuses everything while in reset.
    #[derive(Default)]
    struct Echo {
        last: u8,
        held: bool,
    }

    impl Device for Echo {
        fn write(&mut self, data: &[u8]) -> Result<(), Nack> {
            self.last = *data.last().filter(|_| !self.held).ok_or(Nack)?;
            Ok(())
        }

        fn read(&mut self, buf: &mut [u8]) -> Result<(), Nack> {
            buf.fill(self.last);
            Ok(())
        }
    }

    impl Chip for Echo {
        fn hold_reset(&mut self, held: bool) {
            self.held = held;
        }
    }

    #[test]
    fn the_chip_answers_the_guests_transfers_and_follows_its_reset() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = ChipLink::spawn(listener.local_addr().unwrap(), Box::new(Echo::default()));
        let mut guest = accept(&listener);
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        let mut line = || lines.next().map(Result::unwrap);
        assert_eq!(line().as_deref(), Some("hello 1"));

        guest.write_all(b"hello 1\nreset high\ntransfer 1 w3005 r2\n").unwrap();
        assert_eq!(line().as_deref(), Some("chip"));
        assert_eq!(line().as_deref(), Some("done 1 0505"));
        guest.write_all(b"reset low\ntransfer 2 w30 r2\nreset high\ntransfer 3 w30\n").unwrap();
        assert_eq!(line().as_deref(), Some("nack 2"));
        assert_eq!(line().as_deref(), Some("done 3 "));

        drop(link);
        assert_eq!(line(), None, "disconnected when dropped");
    }

    #[test]
    fn a_guest_that_starts_again_on_the_same_connection_is_answered_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _link = ChipLink::spawn(listener.local_addr().unwrap(), Box::new(Echo::default()));
        let mut guest = accept(&listener);
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
        for seq in 1..=2 {
            let started = format!("hello 1\nreset high\ntransfer {seq} w30\n");
            guest.write_all(started.as_bytes()).unwrap();
            assert_eq!(lines.next().unwrap().unwrap(), "chip");
            assert_eq!(lines.next().unwrap().unwrap(), format!("done {seq} "));
        }
    }

    #[test]
    fn a_guest_of_another_version_gets_no_chip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _link = ChipLink::spawn(listener.local_addr().unwrap(), Box::new(Echo::default()));
        let mut guest = accept(&listener);
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
        guest.write_all(b"hello 2\n").unwrap();
        guest.write_all(b"hello 1\ntransfer 1 w30\n").unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), "chip", "once, for version 1");
        assert_eq!(lines.next().unwrap().unwrap(), "done 1 ");
    }
}
