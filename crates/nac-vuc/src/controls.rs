//! The cockpit's controls on the VUC link: keys and rotary encoders, passed to the VUC as the
//! driver works them, and the VUC's events reported back to the host (connection greetings,
//! watchdog stops and outgoing CAN frames).
//!
//! The VUC link takes one host at a time, and the switch-off ([`crate::host::switch_off`]) needs
//! it too: the host drops its [`ControlLink`], which closes the connection, before it switches
//! the ignition off; the controls are dead without the ignition anyway. Both can count into one
//! [`Traffic`], the machine's VUC link's.

use std::net::SocketAddr;
use std::sync::Arc;

use nac_link::{LinkClient, Traffic};

use crate::can::{ClusterDisplayMode, Language};
use crate::keys::{Key, Rotary};
use crate::protocol::{GuestMessage, HostMessage, VERSION};

/// An event received from the emulated VUC over a [`ControlLink`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The VUC greeted on a fresh or reconnected link.
    Connected,
    /// The head unit's lifesign stopped; `reset` is true if the VUC reset its SoC.
    Watchdog { reset: bool },
    /// A CAN frame transmitted by the head unit on `/dev/vuc_can` (standard or reassembled USDT).
    Can { id: u16, data: Vec<u8> },
}

/// The controls of a machine, fed from the host on a thread of their own (a [`LinkClient`]):
/// what the driver does before the VUC has greeted is dropped, as a unit that is still starting
/// misses it.
pub struct ControlLink {
    link: LinkClient,
}

impl ControlLink {
    /// Connects to the VUC at `addr`, counting into `traffic`, and delivers every relevant guest
    /// event to `on_event` on the link's reader thread. Malformed lines are logged and dropped.
    pub fn spawn(
        addr: SocketAddr,
        traffic: Arc<Traffic>,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Self {
        let hello = HostMessage::Hello { version: VERSION }.line();
        let greeted = |line: &str| {
            matches!(GuestMessage::parse(line), Ok(Some(GuestMessage::Hello { version: VERSION })))
        };
        let receive = move |line: &str| match GuestMessage::parse(line) {
            Ok(Some(GuestMessage::Hello { version: VERSION })) => on_event(Event::Connected),
            Ok(Some(GuestMessage::Watchdog { reset })) => on_event(Event::Watchdog { reset }),
            Ok(Some(GuestMessage::Can { id, data })) => on_event(Event::Can { id, data }),
            Err(err) => log::warn!("VUC link: {err}"),
            Ok(_) => {}
        };
        let link = LinkClient::spawn_receiving(addr, hello, greeted, traffic, receive);
        Self { link }
    }

    /// Returns the socket address this link connects to.
    pub fn addr(&self) -> SocketAddr {
        self.link.addr()
    }

    /// Returns the shared traffic counter for this VUC link.
    pub fn traffic(&self) -> &Arc<Traffic> {
        self.link.traffic()
    }

    /// Sends the car's display language to the VUC.
    pub fn language(&self, language: Language) {
        self.link.send(HostMessage::Language(language).line());
    }

    /// Sends the instrument cluster's LVDS2 display mode request (`0x2d7`) to the VUC.
    pub fn cluster_display(&self, mode: ClusterDisplayMode) {
        self.link.send(HostMessage::ClusterDisplay(mode).line());
    }

    /// Sends a key press (`down == true`) or release.
    pub fn key(&self, key: Key, down: bool) {
        self.link.send(HostMessage::Key { key, down }.line());
    }

    /// Sends a rotary encoder turn by `steps`, positive clockwise.
    pub fn turn(&self, rotary: Rotary, steps: i32) {
        self.link.send(HostMessage::Turn { rotary, steps }.line());
    }
}

#[cfg(test)]
mod tests {
    use nac_link::testing::wait_for;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn controls_pass_once_the_vuc_has_greeted_and_the_link_is_freed_when_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = ControlLink::spawn(listener.local_addr().unwrap(), Arc::default(), |_| {});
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

    #[test]
    fn guest_events_and_can_frames_reach_the_callback_and_malformed_lines_are_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&events);
        let link = ControlLink::spawn(listener.local_addr().unwrap(), Arc::default(), move |ev| {
            seen.lock().unwrap().push(ev);
        });
        let (mut vuc, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(vuc.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");

        vuc.write_all(
            b"hello 1\ncan zzz aa\ncan 328 0001240a687233\ncan 1e9 32ff0800\nwatchdog logged\n",
        )
        .unwrap();
        wait_for(|| events.lock().unwrap().len() >= 4);
        assert_eq!(
            *events.lock().unwrap(),
            [
                Event::Connected,
                Event::Can { id: 0x328, data: vec![0x00, 0x01, 0x24, 0x0a, b'h', b'r', b'3'] },
                Event::Can { id: 0x1e9, data: vec![0x32, 0xff, 0x08, 0x00] },
                Event::Watchdog { reset: false },
            ]
        );
        drop(link);
    }
}
