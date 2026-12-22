//! The cockpit's controls and BSI signals on the VUC link: keys, rotary encoders, and vehicle
//! power signals passed to the VUC, and the VUC's events reported back to the host (connection
//! greetings, lifecycle modes, pop-ups, power-off, watchdog stops, and outgoing CAN frames).
//!
//! The VUC link takes one host at a time. While the machine runs, the host keeps one
//! [`ControlLink`] open across ignition on/off, visual-off, and BSI sleep; only an emergency
//! supply failure or app-close shutdown drops the link first so a one-shot shutdown helper
//! ([`crate::host::normal_shutdown`], [`crate::host::fast_shutdown`], [`crate::host::supply_fails`])
//! can take over. Both count into one [`Traffic`], the machine's VUC link's.

use std::net::SocketAddr;
use std::sync::Arc;

use nac_link::{LinkClient, Traffic};

use crate::can::{ClusterDisplayMode, ClusterTheme, Language};
use crate::keys::{Key, Rotary};
use crate::protocol::{GuestMessage, HostMessage, VERSION};
use crate::sys::{AppMode, Popup};

/// An event received from the emulated VUC over a [`ControlLink`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The VUC greeted on a fresh or reconnected link.
    Connected,
    /// A confirmed change to the cluster theme.
    ClusterTheme(ClusterTheme),
    /// The application mode the VUC asks of the head unit.
    Mode(AppMode),
    /// The head unit reached an application mode.
    Reached(AppMode),
    /// A system pop-up (`01 0b`) opened or closed by the VUC.
    Popup { popup: Popup, open: bool },
    /// Startup reached the full operational target (normal shutdown runs without boot-sync delay).
    Operational,
    /// Whether the guest is currently capturing from the host PC's microphone.
    Microphone { capturing: bool },
    /// The head unit has finished shutting down and the host may cut its power.
    PowerOff,
    /// A VUC watchdog fired (lifesign stopped or power-FSM timeout expired); `reset` is true if
    /// the VUC reset the SoC.
    Watchdog { reset: bool },
    /// The CAN plug-in shut down without necessarily dropping the link.
    CanShutdown,
    /// A CAN frame transmitted by the head unit on `/dev/vuc_can` (standard or reassembled USDT).
    Can { id: u16, data: Vec<u8> },
}

/// The controls and vehicle link of a machine, fed from the host on a thread of its own (a
/// [`LinkClient`]): what is sent before the VUC has greeted is dropped, as a unit that is still
/// starting misses it.
pub struct ControlLink {
    link: LinkClient,
}

impl ControlLink {
    /// Connects to the VUC at `addr`, counting into `traffic`. On every greeting from the VUC,
    /// `initial_sync` produces the initial state messages to write atomically ahead of any
    /// concurrent sends; every guest event is delivered to `on_event` on the link's reader thread.
    pub fn spawn(
        addr: SocketAddr,
        traffic: Arc<Traffic>,
        initial_sync: impl Fn() -> Vec<HostMessage> + Send + Sync + 'static,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Self {
        let hello = HostMessage::Hello { version: VERSION }.line();
        let greeted = |line: &str| {
            matches!(GuestMessage::parse(line), Ok(Some(GuestMessage::Hello { version: VERSION })))
        };
        let on_greet =
            move || initial_sync().into_iter().map(|message| message.line()).collect::<Vec<_>>();
        let receive = move |line: &str| match GuestMessage::parse(line) {
            Ok(Some(GuestMessage::Hello { version: VERSION })) => on_event(Event::Connected),
            Ok(Some(GuestMessage::Mode(mode))) => on_event(Event::Mode(mode)),
            Ok(Some(GuestMessage::Reached(mode))) => on_event(Event::Reached(mode)),
            Ok(Some(GuestMessage::Popup { popup, open })) => {
                on_event(Event::Popup { popup, open });
            }
            Ok(Some(GuestMessage::Operational)) => on_event(Event::Operational),
            Ok(Some(GuestMessage::Microphone { capturing })) => {
                on_event(Event::Microphone { capturing });
            }
            Ok(Some(GuestMessage::ClusterTheme(theme))) => on_event(Event::ClusterTheme(theme)),
            Ok(Some(GuestMessage::PowerOff)) => on_event(Event::PowerOff),
            Ok(Some(GuestMessage::Watchdog { reset })) => on_event(Event::Watchdog { reset }),
            Ok(Some(GuestMessage::CanShutdown)) => on_event(Event::CanShutdown),
            Ok(Some(GuestMessage::Can { id, data })) => on_event(Event::Can { id, data }),
            Err(err) => log::warn!("VUC link: {err}"),
            Ok(_) => {}
        };
        let link =
            LinkClient::spawn_with_greeting(addr, hello, greeted, traffic, on_greet, receive);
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

    /// Sends an arbitrary [`HostMessage`] over the VUC link.
    pub fn send(&self, message: &HostMessage) {
        self.link.send(message.line());
    }

    /// Sends the car's display language to the VUC.
    pub fn language(&self, language: Language) {
        self.send(&HostMessage::Language(language));
    }

    /// Sends the instrument cluster's LVDS2 display mode request (`0x2d7`) to the VUC.
    pub fn cluster_display(&self, mode: ClusterDisplayMode) {
        self.send(&HostMessage::ClusterDisplay(mode));
    }

    /// Sends a key press (`down == true`) or release.
    pub fn key(&self, key: Key, down: bool) {
        self.send(&HostMessage::Key { key, down });
    }

    /// Sends a rotary encoder turn by `steps`, positive clockwise.
    pub fn turn(&self, rotary: Rotary, steps: i32) {
        self.send(&HostMessage::Turn { rotary, steps });
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    use nac_link::testing::accept;

    use super::*;

    #[test]
    fn controls_pass_once_the_vuc_has_greeted_and_the_link_is_freed_when_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (connected_tx, connected_rx) = mpsc::channel();
        let link = ControlLink::spawn(
            listener.local_addr().unwrap(),
            Arc::default(),
            || vec![HostMessage::Language(Language::English)],
            move |ev| {
                if ev == Event::Connected {
                    let _ = connected_tx.send(());
                }
            },
        );
        let mut vuc = accept(&listener);
        let mut lines = BufReader::new(vuc.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");

        link.key(Key::Menu, true);
        vuc.write_all(b"hello 1\nmode user-on\n").unwrap();
        connected_rx.recv().unwrap();
        link.key(Key::WheelVolumeUp, true);
        link.turn(Rotary::Volume, -2);
        assert_eq!(lines.next().unwrap().unwrap(), "language english", "initial sync leads");
        assert_eq!(lines.next().unwrap().unwrap(), "key wheel-volume-up down", "early key dropped");
        assert_eq!(lines.next().unwrap().unwrap(), "turn volume -2");

        drop(link);
        assert!(lines.next().is_none(), "the link is closed");
    }

    #[test]
    fn guest_events_and_can_frames_reach_the_callback_and_malformed_lines_are_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (tx, rx) = mpsc::channel();
        let link = ControlLink::spawn(
            listener.local_addr().unwrap(),
            Arc::default(),
            Vec::new,
            move |ev| {
                let _ = tx.send(ev);
            },
        );
        let mut vuc = accept(&listener);
        let mut lines = BufReader::new(vuc.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");

        vuc.write_all(
            b"hello 1\ncan zzz aa\ncan 328 0001240a687233\ncan 1e9 32ff0800\npopup mode-eco open\nreached visual-off\npower off\nwatchdog logged\n",
        )
        .unwrap();
        let events: Vec<_> = (0..7).map(|_| rx.recv().unwrap()).collect();
        assert_eq!(
            events,
            [
                Event::Connected,
                Event::Can { id: 0x328, data: vec![0x00, 0x01, 0x24, 0x0a, b'h', b'r', b'3'] },
                Event::Can { id: 0x1e9, data: vec![0x32, 0xff, 0x08, 0x00] },
                Event::Popup { popup: Popup::ModeEco, open: true },
                Event::Reached(AppMode::VisualOff),
                Event::PowerOff,
                Event::Watchdog { reset: false },
            ]
        );
        drop(link);
    }
}
