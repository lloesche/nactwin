//! The cockpit's controls on the VUC link: keys and rotary encoders, passed to the VUC as the
//! driver works them, and the VUC's reports the cockpit shows (its watchdog firing).
//!
//! The VUC link takes one host at a time, and the switch-off ([`crate::host::switch_off`]) needs
//! it too: the host drops its [`ControlLink`], which closes the connection, before it switches
//! the ignition off; the controls are dead without the ignition anyway. Both can count into one
//! [`Traffic`], the machine's VUC link's.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use nac_link::{LinkClient, Traffic};

use crate::keys::{Key, Rotary};
use crate::protocol::{GuestMessage, HostMessage, VERSION};

/// The controls of a machine, fed from the host on a thread of their own (a [`LinkClient`]):
/// what the driver does before the VUC has greeted is dropped, as a unit that is still starting
/// misses it.
pub struct ControlLink {
    link: LinkClient,
    /// The VUC's watchdog reports, as the link's reader passes them on.
    watchdog: Receiver<bool>,
}

impl ControlLink {
    /// Connects to the VUC at `addr`, counting into `traffic`.
    pub fn spawn(addr: SocketAddr, traffic: Arc<Traffic>) -> Self {
        let hello = HostMessage::Hello { version: VERSION }.line();
        let greeted = |line: &str| {
            matches!(GuestMessage::parse(line), Ok(Some(GuestMessage::Hello { version: VERSION })))
        };
        let (reports, watchdog) = mpsc::channel();
        let receive = move |line: &str| {
            if let Ok(Some(GuestMessage::Watchdog { reset })) = GuestMessage::parse(line) {
                let _ = reports.send(reset);
            }
        };
        let link = LinkClient::spawn_receiving(addr, hello, greeted, traffic, receive);
        Self { link, watchdog }
    }

    /// What the VUC reported of the unit's lifesign since the last call: for each stop, whether
    /// it reset the unit (or only logged it).
    pub fn watchdog_reports(&self) -> Vec<bool> {
        self.watchdog.try_iter().collect()
    }

    pub fn addr(&self) -> SocketAddr {
        self.link.addr()
    }

    /// `key` went down (`down`) or up.
    pub fn key(&self, key: Key, down: bool) {
        self.link.send(HostMessage::Key { key, down }.line());
    }

    /// `rotary` turned by `steps`, positive clockwise.
    pub fn turn(&self, rotary: Rotary, steps: i32) {
        self.link.send(HostMessage::Turn { rotary, steps }.line());
    }
}

#[cfg(test)]
mod tests {
    use nac_link::testing::wait_for;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn controls_pass_once_the_vuc_has_greeted_and_the_link_is_freed_when_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = ControlLink::spawn(listener.local_addr().unwrap(), Arc::default());
        let (mut vuc, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(vuc.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");

        link.key(Key::Menu, true);
        vuc.write_all(b"hello 1\nmode user-on\n").unwrap();
        wait_for(|| link.link.is_ready());
        link.key(Key::WheelVolumeUp, true);
        link.turn(Rotary::Volume, -2);
        assert_eq!(lines.next().unwrap().unwrap(), "key wheel-volume-up down", "early key dropped");
        assert_eq!(lines.next().unwrap().unwrap(), "turn volume -2");

        drop(link);
        assert!(lines.next().is_none(), "the link is closed");
    }
}
