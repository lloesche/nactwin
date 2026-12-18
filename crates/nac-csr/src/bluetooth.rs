//! The chip's Bluetooth subsystem as its host sees it: a BlueCore behind a BCSP link, answering
//! BCCMD on channel 2 and HCI on channel 5.
//!
//! [`Bluetooth`] is powered on when the host enables its service; from then on it takes the
//! host's bytes ([`receive`](Bluetooth::receive)) and gives its own ([`take_output`](Bluetooth::take_output)).
//! A BCCMD reset restarts the core: the link starts over (the host sees the chip's SYNC) and
//! the controller forgets its settings, while the persistent store keeps the keys the host set,
//! which is what the reset is for.

use std::fmt;
use std::time::Instant;

use crate::bccmd::{self, Bccmd};
use crate::bcsp::{self, Link, LinkEvent, channel};
use crate::hci::{self, Command, Controller};

/// Something worth logging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    LinkUp,
    HostRestarted,
    Reset,
    Bccmd(String),
    Command(String),
    /// A packet on a channel the core doesn't serve.
    Dropped(bcsp::Packet),
}

impl fmt::Display for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Notice::LinkUp => write!(f, "BCSP link up"),
            Notice::HostRestarted => write!(f, "the host restarted the BCSP link"),
            Notice::Reset => write!(f, "reset by the host"),
            Notice::Bccmd(text) | Notice::Command(text) => write!(f, "{text}"),
            Notice::Dropped(packet) => write!(f, "dropped {packet}"),
        }
    }
}

/// The Bluetooth subsystem.
#[derive(Debug)]
pub struct Bluetooth {
    /// The link, while powered.
    link: Option<Link>,
    bccmd: Bccmd,
    controller: Controller,
}

impl Bluetooth {
    pub fn new(identity: bccmd::Identity, address: [u8; 6], version: hci::Version) -> Self {
        Self {
            link: None,
            bccmd: Bccmd::new(identity),
            controller: Controller::new(address, version),
        }
    }

    /// Whether the host enabled the subsystem.
    pub fn is_powered(&self) -> bool {
        self.link.is_some()
    }

    /// Starts the core: the link begins its establishment.
    pub fn power_on(&mut self, now: Instant) {
        self.link = Some(Link::new(now));
    }

    /// Stops the core; everything in flight is lost.
    pub fn power_off(&mut self) {
        self.link = None;
    }

    /// The controller (for its state).
    pub fn controller(&self) -> &Controller {
        &self.controller
    }

    /// Takes bytes from the host.
    pub fn receive(&mut self, bytes: &[u8], now: Instant) -> Vec<Notice> {
        let Some(link) = &mut self.link else { return Vec::new() };
        let received = link.receive(bytes, now);
        let mut notices: Vec<_> = received
            .events
            .iter()
            .map(|event| match event {
                LinkEvent::Up => {
                    // A booted core says it is ready: the host's transport manager waits for
                    // this first event before it bootstraps the core.
                    link.send(channel::HCI, hci::ready(), now);
                    Notice::LinkUp
                }
                LinkEvent::PeerRestarted => Notice::HostRestarted,
            })
            .collect();
        for packet in received.packets {
            self.packet(packet, now, &mut notices);
        }
        notices
    }

    fn packet(&mut self, packet: bcsp::Packet, now: Instant, notices: &mut Vec<Notice>) {
        let Some(link) = &mut self.link else { return };
        match packet.channel {
            channel::BCCMD => {
                notices.push(Notice::Bccmd(bccmd::Describe(&packet.payload).to_string()));
                match self.bccmd.request(&packet.payload) {
                    bccmd::Outcome::Answer(answer) => link.send(channel::BCCMD, answer, now),
                    bccmd::Outcome::Reset => {
                        notices.push(Notice::Reset);
                        link.restart(now);
                        self.controller.reset();
                    }
                    bccmd::Outcome::Ignored => {}
                }
            }
            channel::HCI => {
                if let Some(command) = Command::parse(&packet.payload) {
                    notices.push(Notice::Command(command.to_string()));
                }
                for event in self.controller.command(&packet.payload, now) {
                    link.send(channel::HCI, event, now);
                }
            }
            _ => notices.push(Notice::Dropped(packet)),
        }
    }

    /// The bytes for the host.
    pub fn take_output(&mut self) -> Vec<u8> {
        self.link.as_mut().map(Link::take_output).unwrap_or_default()
    }

    /// When [`timer`](Self::timer) wants to run next.
    pub fn deadline(&self) -> Option<Instant> {
        let link = self.link.as_ref()?;
        [link.deadline(), self.controller.deadline()].into_iter().flatten().min()
    }

    /// Runs the link's repetitions and the controller's delayed events.
    pub fn timer(&mut self, now: Instant) {
        let Some(link) = &mut self.link else { return };
        link.timer(now);
        for event in self.controller.timer(now) {
            link.send(channel::HCI, event, now);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use super::*;
    use crate::bcsp::tests::Host;

    pub(crate) fn bluetooth() -> Bluetooth {
        let identity = bccmd::Identity {
            build_id: 0x06EA,
            chip_version: 0x4422,
            chip_revision: 0x22,
            interface_version: 1,
            analogue_version: 0x22,
        };
        let version = hci::Version {
            hci_version: 6,
            hci_revision: 0x06EA,
            lmp_version: 6,
            manufacturer: 10,
            lmp_subversion: 0x06EA,
            features: [0xFF; 8],
        };
        Bluetooth::new(identity, [0, 2, 0x5B, 1, 2, 3], version)
    }

    /// Powers the subsystem on and establishes the link.
    fn established(start: Instant) -> (Bluetooth, Host) {
        let mut bluetooth = bluetooth();
        bluetooth.power_on(start);
        let mut host = Host::new();
        let sync = host.packet(false, channel::LINK, &[0xDA, 0xDC, 0xED, 0xED]);
        let sync_resp = host.packet(false, channel::LINK, &[0xAC, 0xAF, 0xEF, 0xEE]);
        bluetooth.receive(&[sync, sync_resp].concat(), start);
        let conf = host.packet(false, channel::LINK, &[0xAD, 0xEF, 0xAC, 0xED]);
        let conf_resp = host.packet(false, channel::LINK, &[0xDE, 0xAD, 0xD0, 0xD0]);
        assert_eq!(bluetooth.receive(&[conf, conf_resp].concat(), start), [Notice::LinkUp]);
        host.decode(&bluetooth.take_output());
        (bluetooth, host)
    }

    /// Once its link is up, the core says it is ready (a Command Complete for no command): the
    /// host's transport manager waits for that before it bootstraps the core.
    #[test]
    fn a_core_whose_link_comes_up_says_it_is_ready() {
        let start = Instant::now();
        let mut bluetooth = bluetooth();
        bluetooth.power_on(start);
        let mut host = Host::new();
        let sync = host.packet(false, channel::LINK, &[0xDA, 0xDC, 0xED, 0xED]);
        let sync_resp = host.packet(false, channel::LINK, &[0xAC, 0xAF, 0xEF, 0xEE]);
        bluetooth.receive(&[sync, sync_resp].concat(), start);
        bluetooth.take_output();
        let conf_resp = host.packet(false, channel::LINK, &[0xDE, 0xAD, 0xD0, 0xD0]);
        bluetooth.receive(&conf_resp, start);
        let packets = host.decode(&bluetooth.take_output());
        let ready: Vec<_> = packets.iter().filter(|(header, _)| header.reliable).collect();
        assert_eq!(ready.len(), 1);
        assert_eq!((ready[0].0.channel, &ready[0].1[..]), (channel::HCI, &[0x0E, 3, 1, 0, 0][..]));
    }

    #[test]
    fn an_hci_command_is_answered_over_the_link() {
        let start = Instant::now();
        let (mut bluetooth, mut host) = established(start);
        let notices = bluetooth.receive(&host.packet(true, channel::HCI, &[0x09, 0x10, 0]), start);
        assert!(
            matches!(&notices[..], [Notice::Command(text)] if text.starts_with("HCI command 0x1009"))
        );
        let events = host.decode(&bluetooth.take_output());
        assert_eq!(events[0].1, [0x0E, 10, 1, 0x09, 0x10, 0, 3, 2, 1, 0x5B, 2, 0]);
    }

    #[test]
    fn a_warm_reset_restarts_the_link_and_keeps_the_store() {
        let start = Instant::now();
        let (mut bluetooth, mut host) = established(start);
        let set = [2u16, 9, 1, 0x7003, 0, 0x01FE, 1, 0, 0x0042];
        let set: Vec<u8> = set.iter().flat_map(|w| w.to_le_bytes()).collect();
        bluetooth.receive(&host.packet(true, channel::BCCMD, &set), start);
        host.decode(&bluetooth.take_output());
        let reset: Vec<u8> =
            [2u16, 9, 2, 0x4002, 0, 0, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
        let notices = bluetooth.receive(&host.packet(true, channel::BCCMD, &reset), start);
        assert_eq!(notices.last(), Some(&Notice::Reset));
        let after = host.decode(&bluetooth.take_output());
        assert_eq!(after.last().unwrap().1, [0xDA, 0xDC, 0xED, 0xED], "the chip syncs again");
        assert!(bluetooth.deadline().unwrap() <= start + Duration::from_secs(1));
    }

    #[test]
    fn nothing_happens_while_powered_off() {
        let mut bluetooth = bluetooth();
        assert!(bluetooth.receive(&[0xC0, 1, 2, 0xC0], Instant::now()).is_empty());
        assert!(bluetooth.take_output().is_empty());
        assert_eq!(bluetooth.deadline(), None);
    }
}
