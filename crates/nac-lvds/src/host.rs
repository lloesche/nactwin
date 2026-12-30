//! The host's end of the touch link: a TCP connection to the machine's touch port.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use nac_link::{LinkClient, Traffic};

use crate::panel::Finger;
use crate::protocol::{DisplayState, GuestMessage, HostMessage, VERSION};

/// The touchscreen of a machine, fed from the host on a thread of its own (a [`LinkClient`]):
/// touches before the guest has greeted are dropped, as a screen without its driver loses them,
/// and the guest's atomic display-state snapshots track whether LVDS1 has switched the panel on
/// or off (`None` while unset or disconnected).
pub struct TouchLink {
    link: LinkClient,
    visibility: Arc<Mutex<Option<bool>>>,
}

impl TouchLink {
    /// Connects to `addr` and calls `on_display_change` whenever the guest changes LVDS1's
    /// panel visibility (`None` / `Some(false)` / `Some(true)`).
    pub fn spawn(addr: SocketAddr, on_display_change: impl Fn() + Send + Sync + 'static) -> Self {
        let hello = HostMessage::Hello { version: VERSION }.line();
        let greeted = |line: &str| {
            matches!(GuestMessage::parse(line), Ok(Some(GuestMessage::Hello { version: VERSION })))
        };
        let visibility = Arc::new(Mutex::new(None));
        let shared = Arc::clone(&visibility);
        let link = LinkClient::spawn_receiving(addr, hello, greeted, Arc::default(), move |line| {
            let next = match GuestMessage::parse(line) {
                Ok(Some(GuestMessage::Hello { version })) if version != VERSION => {
                    log::warn!(
                        "LVDS link: guest spoke protocol version {version}, expected {VERSION}"
                    );
                    return;
                }
                Ok(Some(GuestMessage::Hello { .. })) => {
                    // Clear any prior connection's visibility ahead of the guest's fresh snapshot
                    // so a rebooted guest can never briefly expose stale `Off` before `display`.
                    None
                }
                Ok(Some(GuestMessage::Display { mode, power })) => {
                    DisplayState::new(mode, power).visibility()
                }
                Ok(None) => return,
                Err(err) => {
                    log::warn!("LVDS link: {err}");
                    return;
                }
            };
            let changed = {
                let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::replace(&mut *guard, next) != next
            };
            if changed {
                on_display_change();
            }
        });
        Self { link, visibility }
    }

    pub fn addr(&self) -> SocketAddr {
        self.link.addr()
    }

    /// What the link has carried each way.
    pub fn traffic(&self) -> &Arc<Traffic> {
        self.link.traffic()
    }

    /// Whether the touch link has completed its greeting with `nac-lvdsd`.
    pub fn is_ready(&self) -> bool {
        self.link.is_ready()
    }

    /// Whether LVDS1 has switched the touchscreen panel on (`Some(true)`), off (`Some(false)`),
    /// or has not yet set a mode / is disconnected (`None`; caller decides fallback).
    pub fn display_on(&self) -> Option<bool> {
        if !self.link.is_ready() {
            return None;
        }
        *self.visibility.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The fingers touching the screen now.
    pub fn touch(&self, fingers: Vec<Finger>) {
        self.link.send(HostMessage::Touch(fingers).line());
    }
}

#[cfg(test)]
mod tests {
    use nac_link::testing::wait_for;
    use std::io::{BufRead, BufReader, Lines, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// The guest's end of a connection: its stream and the lines from the host.
    fn accept(listener: &TcpListener) -> (TcpStream, Lines<BufReader<TcpStream>>) {
        let guest = nac_link::testing::accept(listener);
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), format!("hello {VERSION}"));
        (guest, lines)
    }

    fn spawn_counting() -> (TcpListener, TouchLink, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = Arc::clone(&wakes);
        let link = TouchLink::spawn(listener.local_addr().unwrap(), move || {
            w.fetch_add(1, Ordering::Relaxed);
        });
        (listener, link, wakes)
    }

    #[test]
    fn touches_pass_once_the_guest_has_greeted() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap(), || {});
        let (mut guest, mut lines) = accept(&listener);

        // Sent before the greeting can have been read: dropped.
        link.touch(vec![Finger { slot: 0, x: 1, y: 2 }]);
        guest.write_all(format!("hello {VERSION}\n").as_bytes()).unwrap();
        wait_for(|| link.link.is_ready());
        link.touch(vec![Finger { slot: 0, x: 3, y: 4 }]);
        link.touch(Vec::new());
        assert_eq!(lines.next().unwrap().unwrap(), "touch 0:3,4");
        assert_eq!(lines.next().unwrap().unwrap(), "touch");
    }

    #[test]
    fn old_protocol_version_does_not_complete_greeting() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap(), || {});
        let (mut guest, mut lines) = accept(&listener);

        // A protocol v1 guest fails the v2 greet: link stays unready and drops touches.
        guest.write_all(b"hello 1\n").unwrap();
        wait_for(|| link.traffic().received.total().messages == 1);
        assert!(!link.link.is_ready());
        assert_eq!(link.display_on(), None);
        link.touch(vec![Finger { slot: 0, x: 10, y: 20 }]);

        // Once a v2 guest greets, subsequent touches pass and the stale touch was dropped.
        guest.write_all(format!("hello {VERSION}\n").as_bytes()).unwrap();
        wait_for(|| link.link.is_ready());
        link.touch(Vec::new());
        assert_eq!(lines.next().unwrap().unwrap(), "touch");
    }

    #[test]
    fn a_lost_connection_is_made_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap(), || {});
        let (mut guest, lines) = accept(&listener);
        guest.write_all(format!("hello {VERSION}\n").as_bytes()).unwrap();
        wait_for(|| link.link.is_ready());

        drop((guest, lines));
        let (mut guest, mut lines) = accept(&listener);
        wait_for(|| !link.link.is_ready());
        guest.write_all(format!("hello {VERSION}\n").as_bytes()).unwrap();
        wait_for(|| link.link.is_ready());
        link.touch(Vec::new());
        assert_eq!(lines.next().unwrap().unwrap(), "touch");
    }

    #[test]
    fn closing_the_link_frees_the_port() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = TouchLink::spawn(listener.local_addr().unwrap(), || {});
        let (_guest, mut lines) = accept(&listener);
        drop(link);
        assert!(lines.next().is_none(), "the connection ends");
    }

    #[test]
    fn display_visibility_starts_unset_and_follows_mode_and_power() {
        let (listener, link, wakes) = spawn_counting();
        assert_eq!(link.display_on(), None);

        let (mut guest, _lines) = accept(&listener);
        // Boot double-hello with unset mode leaves visibility `None` without waking.
        guest
            .write_all(
                format!("hello {VERSION}\ndisplay unset on\nhello {VERSION}\ndisplay unset on\n")
                    .as_bytes(),
            )
            .unwrap();
        wait_for(|| link.link.is_ready() && link.traffic().received.total().messages == 4);
        assert_eq!(link.display_on(), None);
        assert_eq!(wakes.load(Ordering::Relaxed), 0);

        // Explicit VisualOff (`display off on`) moves `None -> Some(false)`.
        guest.write_all(b"display off on\n").unwrap();
        wait_for(|| link.display_on() == Some(false) && wakes.load(Ordering::Relaxed) == 1);

        // Mode on makes the panel visible and deduplicates repeated updates.
        guest.write_all(b"display on on\ndisplay on on\n").unwrap();
        wait_for(|| link.display_on() == Some(true) && wakes.load(Ordering::Relaxed) == 2);

        // Power off overrides `mode == on` and blanks the panel.
        guest.write_all(b"display on off\n").unwrap();
        wait_for(|| link.display_on() == Some(false) && wakes.load(Ordering::Relaxed) == 3);
        guest.write_all(b"display on on\n").unwrap();
        wait_for(|| link.display_on() == Some(true) && wakes.load(Ordering::Relaxed) == 4);
    }

    #[test]
    fn host_reconnect_replays_display_state_and_disconnect_defers_to_vuc() {
        let (listener, link, _wakes) = spawn_counting();
        let (mut guest, lines) = accept(&listener);
        guest.write_all(format!("hello {VERSION}\ndisplay on on\n").as_bytes()).unwrap();
        wait_for(|| link.display_on() == Some(true));

        // While disconnected (e.g. QEMU rebooting into Update without `nac-lvdsd`), `display_on`
        // returns `None` so the host follows the VUC's power state (no blink in UserOn, and Update
        // never gets stuck dark after a Production shutdown).
        drop((guest, lines));
        wait_for(|| !link.link.is_ready());
        assert_eq!(link.display_on(), None);

        // Once the guest reconnects and replays `display on on`, LVDS visibility is restored.
        let (mut guest, _lines) = accept(&listener);
        guest.write_all(format!("hello {VERSION}\ndisplay on on\n").as_bytes()).unwrap();
        wait_for(|| link.display_on() == Some(true));
        guest.write_all(b"display off on\n").unwrap();
        wait_for(|| link.display_on() == Some(false));
    }

    #[test]
    fn guest_reboot_resets_visibility_in_place_and_across_reconnect() {
        let (listener, link, _wakes) = spawn_counting();
        let (mut guest, lines) = accept(&listener);
        guest.write_all(format!("hello {VERSION}\ndisplay on on\n").as_bytes()).unwrap();
        wait_for(|| link.display_on() == Some(true));

        // In-place guest reboot: fresh `nac-lvdsd` sends `hello 2` + `display unset on`.
        guest.write_all(format!("hello {VERSION}\ndisplay unset on\n").as_bytes()).unwrap();
        wait_for(|| link.display_on().is_none());
        guest.write_all(b"display on on\n").unwrap();
        wait_for(|| link.display_on() == Some(true));

        // Reboot across TCP disconnect after power=off: disconnect immediately yields `None`, and
        // fresh guest restores `unset` / `power=on` without carrying stale `power=off`.
        guest.write_all(b"display on off\n").unwrap();
        wait_for(|| link.display_on() == Some(false));
        drop((guest, lines));
        wait_for(|| !link.link.is_ready());
        assert_eq!(link.display_on(), None);

        let (mut guest, _lines) = accept(&listener);
        guest.write_all(format!("hello {VERSION}\ndisplay unset on\n").as_bytes()).unwrap();
        wait_for(|| link.link.is_ready() && link.traffic().received.total().messages == 8);
        assert_eq!(link.display_on(), None);
        guest.write_all(b"display on on\n").unwrap();
        wait_for(|| link.display_on() == Some(true));
    }
}
