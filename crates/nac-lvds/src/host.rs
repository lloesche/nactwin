//! The host's end of the touch link: a TCP connection to the machine's touch port.

use std::net::SocketAddr;
use std::sync::Arc;

use nac_link::{LinkClient, Traffic};

use crate::panel::Finger;
use crate::protocol::{GuestMessage, HostMessage, VERSION};

/// The touchscreen of a machine, fed from the host on a thread of its own (a [`LinkClient`]):
/// touches before the guest has greeted are dropped, as a screen without its driver loses them.
pub struct TouchLink(LinkClient);

impl TouchLink {
    pub fn spawn(addr: SocketAddr) -> Self {
        let hello = HostMessage::Hello { version: VERSION }.line();
        let greeted = |line: &str| {
            matches!(GuestMessage::parse(line), Ok(Some(GuestMessage::Hello { version: VERSION })))
        };
        Self(LinkClient::spawn(addr, hello, greeted, Arc::default()))
    }

    pub fn addr(&self) -> SocketAddr {
        self.0.addr()
    }

    /// What the link has carried each way.
    pub fn traffic(&self) -> &Arc<Traffic> {
        self.0.traffic()
    }

    /// The fingers touching the screen now.
    pub fn touch(&self, fingers: Vec<Finger>) {
        self.0.send(HostMessage::Touch(fingers).line());
    }
}

#[cfg(test)]
mod tests {
    use nac_link::testing::wait_for;
    use std::io::{BufRead, BufReader, Lines, Write};
    use std::net::{TcpListener, TcpStream};

    use super::*;

    /// The guest's end of a connection: its stream and the lines from the host.
    fn accept(listener: &TcpListener) -> (TcpStream, Lines<BufReader<TcpStream>>) {
        let (guest, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
        (guest, lines)
    }

    #[test]
    fn touches_pass_once_the_guest_has_greeted() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap());
        let (mut guest, mut lines) = accept(&listener);

        // Sent before the greeting can have been read: dropped.
        link.touch(vec![Finger { slot: 0, x: 1, y: 2 }]);
        guest.write_all(b"hello 1\n").unwrap();
        wait_for(|| link.0.is_ready());
        link.touch(vec![Finger { slot: 0, x: 3, y: 4 }]);
        link.touch(Vec::new());
        assert_eq!(lines.next().unwrap().unwrap(), "touch 0:3,4");
        assert_eq!(lines.next().unwrap().unwrap(), "touch");
    }

    #[test]
    fn a_lost_connection_is_made_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap());
        let (mut guest, lines) = accept(&listener);
        guest.write_all(b"hello 1\n").unwrap();
        wait_for(|| link.0.is_ready());

        drop((guest, lines));
        let (mut guest, mut lines) = accept(&listener);
        wait_for(|| !link.0.is_ready());
        guest.write_all(b"hello 1\n").unwrap();
        wait_for(|| link.0.is_ready());
        link.touch(Vec::new());
        assert_eq!(lines.next().unwrap().unwrap(), "touch");
    }

    #[test]
    fn closing_the_link_frees_the_port() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap());
        let (_guest, mut lines) = accept(&listener);
        drop(link);
        assert!(lines.next().is_none(), "the connection ends");
    }
}
