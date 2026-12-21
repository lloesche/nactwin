//! The `unifi0` station's association, live-dropout and controlled-port state machine.
//!
//! Pure logic with no I/O: WEXT commands, live [`Network`] updates, guest Ethernet TX frames,
//! host slirp RX frames and timer ticks go in; [`Action`]s (carrier/WEXT events, guest RX frames,
//! host slirp TX frames, log notices) come out.

use std::fmt;
use std::time::Instant;

use crate::link::{Carrier, WifiEvent};

use super::call::WIRELESS_REQUEST;
use super::network::{Network, Security};
use super::wireless::{self, Answer, Association, Mode, command};
use super::wpa::{self, ETHERTYPE_EAPOL, Handshake};

/// Minimum and maximum Ethernet frame lengths relayed over `unifi0`.
const MIN_ETHER_FRAME: usize = 14;
const MAX_ETHER_FRAME: usize = 1536;

/// `wpa_supplicant` WEXT disassociate sentinel BSSID (`44:44:44:44:44:44`).
const DISASSOC_SENTINEL: [u8; 6] = [0x44; 6];
const ZERO_BSSID: [u8; 6] = [0; 6];
const ANY_BSSID: [u8; 6] = [0xFF; 6];

/// Side effects emitted by [`Station`] for `unifi0` (`index == 0`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    pub events: Vec<(Carrier, Option<WifiEvent>)>,
    pub to_guest: Vec<Vec<u8>>,
    pub to_net: Vec<Vec<u8>>,
    pub notices: Vec<String>,
}

/// Cached PBKDF2-derived PMK for `(ssid, passphrase)` so RTNL WEXT handlers never hash.
#[derive(Clone)]
struct CachedPmk {
    ssid: String,
    passphrase: String,
    pmk: [u8; 32],
}

impl fmt::Debug for CachedPmk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedPmk")
            .field("ssid", &self.ssid)
            .field("passphrase", &"<redacted>")
            .field("pmk", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug)]
enum LinkState {
    Idle,
    Authenticating { bssid: [u8; 6], ssid: String, handshake: Handshake },
    Connected { bssid: [u8; 6], ssid: String, secured: bool },
}

/// Pure state machine for the `unifi0` station interface.
#[derive(Debug)]
pub struct Station {
    network: Network,
    pmk_cache: Option<CachedPmk>,
    sta_mac: Option<[u8; 6]>,
    requested_ssid: Option<String>,
    requested_bssid: Option<[u8; 6]>,
    sta_has_rsn_ie: bool,
    state: LinkState,
}

impl Station {
    pub fn new(network: Network) -> Self {
        let mut station = Self {
            network: Network::default(),
            pmk_cache: None,
            sta_mac: None,
            requested_ssid: None,
            requested_bssid: None,
            sta_has_rsn_ie: false,
            state: LinkState::Idle,
        };
        station.update_pmk_cache(&network);
        station.network = network;
        station
    }

    /// Records `unifi0`'s MAC address when registered, or clears association when removed or
    /// replaced with a new address (since `unifi_sdio` re-registers the netdev with carrier off).
    pub fn set_interface(&mut self, address: Option<[u8; 6]>) {
        if self.sta_mac == address {
            return;
        }
        self.sta_mac = address;
        self.state = LinkState::Idle;
        self.requested_ssid = None;
        self.requested_bssid = None;
        self.sta_has_rsn_ie = false;
    }

    /// Live-updates the virtual AP configuration (sidebar toggle or SSID/security/passphrase edit).
    ///
    /// Turning the network off or changing the SSID/security/passphrase while associated drops
    /// carrier and emits a zero-BSSID `SIOCGIWAP` immediately.
    pub fn set_network(&mut self, network: Network) -> Effects {
        let mut effects = Effects::default();
        if self.network == network {
            return effects;
        }
        let was_active = self.network.active_ap().is_some();
        let identity_changed = self.network.ssid != network.ssid
            || self.network.security != network.security
            || !network.enabled
            || network.active_ap().is_none();
        self.update_pmk_cache(&network);
        self.network = network;

        if self.network.active_ap().is_some() {
            effects.notices.push(format!(
                "virtual AP '{}' ({}) in range",
                self.network.ssid,
                if matches!(self.network.security, Security::Wpa2 { .. }) {
                    "WPA2"
                } else {
                    "Open"
                }
            ));
        } else if was_active {
            effects.notices.push("virtual AP went out of range".into());
        }

        if identity_changed && !matches!(self.state, LinkState::Idle) {
            self.disconnect("virtual AP changed or turned off", &mut effects);
        }
        effects
    }

    /// Next timer deadline (for WPA2 4-way handshake M1/M3 delivery and retries).
    pub fn deadline(&self) -> Option<Instant> {
        match &self.state {
            LinkState::Authenticating { handshake, .. } => handshake.deadline(),
            LinkState::Idle | LinkState::Connected { .. } => None,
        }
    }

    /// Drives the WPA2 4-way handshake timer when `now` reaches [`Self::deadline`].
    pub fn timer(&mut self, now: Instant) -> Effects {
        let mut effects = Effects::default();
        let step = match &mut self.state {
            LinkState::Authenticating { handshake, .. } => handshake.timer(now),
            LinkState::Idle | LinkState::Connected { .. } => return effects,
        };
        self.apply_handshake_step(step, &mut effects);
        effects
    }

    /// Handles a WEXT ioctl on `unifi0` (`index == 0`).
    pub fn wireless(
        &mut self,
        cmd: u16,
        request: [u8; WIRELESS_REQUEST],
        extra: &[u8],
        mode: Mode,
        now: Instant,
    ) -> (Answer, Effects) {
        let mut effects = Effects::default();
        match cmd {
            command::SIWSCAN => {
                effects.events.push((Carrier::Unchanged, Some(WifiEvent::ScanComplete)));
                return (Answer::ok(request, Vec::new()), effects);
            }
            command::SIWGENIE => {
                self.sta_has_rsn_ie = !extra.is_empty();
                return (Answer::ok(request, Vec::new()), effects);
            }
            command::SIWMLME => {
                self.requested_ssid = None;
                self.requested_bssid = None;
                if !matches!(self.state, LinkState::Idle) {
                    self.disconnect("station MLME deauthenticate/disassociate", &mut effects);
                }
                return (Answer::ok(request, Vec::new()), effects);
            }
            command::SIWESSID => {
                let flags = wireless::point_flags(&request);
                let raw = extra.strip_suffix(&[0]).unwrap_or(extra);
                if flags == 0 || raw.is_empty() {
                    if !matches!(self.state, LinkState::Idle) {
                        self.disconnect("station cleared ESSID", &mut effects);
                    } else {
                        self.requested_ssid = None;
                    }
                } else if let Ok(ssid) = std::str::from_utf8(raw) {
                    if self.association().is_some_and(|a| a.ssid != ssid) {
                        self.disconnect("station selected a different ESSID", &mut effects);
                    }
                    self.requested_ssid = Some(ssid.to_string());
                    self.try_associate(now, &mut effects);
                } else if !matches!(self.state, LinkState::Idle) {
                    self.disconnect("station supplied non-UTF-8 ESSID", &mut effects);
                } else {
                    self.requested_ssid = None;
                }
                return (Answer::ok(request, Vec::new()), effects);
            }
            command::SIWAP => {
                let bssid: [u8; 6] = request[2..8].try_into().expect("6 bytes");
                if bssid == ZERO_BSSID || bssid == DISASSOC_SENTINEL {
                    if !matches!(self.state, LinkState::Idle) {
                        self.disconnect("station cleared BSSID", &mut effects);
                    } else {
                        self.requested_bssid = None;
                    }
                } else {
                    if bssid != ANY_BSSID && self.association().is_some_and(|a| a.bssid != bssid) {
                        self.disconnect("station selected a different BSSID", &mut effects);
                    }
                    self.requested_bssid = Some(bssid);
                    self.try_associate(now, &mut effects);
                }
                return (Answer::ok(request, Vec::new()), effects);
            }
            _ => {}
        }
        let ap = self.network.active_ap();
        let assoc = self.association();
        let answer = wireless::answer_with(cmd, request, mode, ap.as_ref(), assoc);
        (answer, effects)
    }

    /// Handles an Ethernet frame transmitted by the guest on `unifi0`.
    pub fn transmit(&mut self, frame: Vec<u8>, now: Instant) -> Effects {
        let mut effects = Effects::default();
        if frame.len() < MIN_ETHER_FRAME || frame.len() > MAX_ETHER_FRAME {
            return effects;
        }
        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        if ethertype == ETHERTYPE_EAPOL {
            if let LinkState::Authenticating { handshake, .. } = &mut self.state {
                let step = handshake.receive(&frame, now);
                self.apply_handshake_step(step, &mut effects);
            }
            return effects;
        }
        if matches!(self.state, LinkState::Connected { .. }) {
            effects.to_net.push(frame);
        }
        effects
    }

    /// Handles an Ethernet frame arriving from the host slirp network.
    pub fn net_receive(&self, frame: Vec<u8>) -> Effects {
        let mut effects = Effects::default();
        if !matches!(self.state, LinkState::Connected { .. }) {
            return effects;
        }
        if frame.len() < MIN_ETHER_FRAME || frame.len() > MAX_ETHER_FRAME {
            return effects;
        }
        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        if ethertype == ETHERTYPE_EAPOL {
            return effects;
        }
        effects.to_guest.push(frame);
        effects
    }

    fn association(&self) -> Option<Association<'_>> {
        match &self.state {
            LinkState::Idle => None,
            LinkState::Authenticating { bssid, ssid, .. } => {
                Some(Association { bssid: *bssid, ssid, secured: true })
            }
            LinkState::Connected { bssid, ssid, secured } => {
                Some(Association { bssid: *bssid, ssid, secured: *secured })
            }
        }
    }

    fn try_associate(&mut self, now: Instant, effects: &mut Effects) {
        let Some(ap) = self.network.active_ap() else {
            return;
        };
        let ssid_matches = self.requested_ssid.as_deref() == Some(ap.ssid);
        if !ssid_matches {
            return;
        }
        let bssid_matches = match self.requested_bssid {
            None => true,
            Some(b) => b == ap.bssid || b == ANY_BSSID,
        };
        if !bssid_matches {
            return;
        }
        // Require security mode agreement: WPA2 AP needs an RSN IE from the station, Open none.
        if ap.is_wpa2() != self.sta_has_rsn_ie {
            return;
        }
        // Idempotent if already authenticating or connected to this AP.
        if !matches!(self.state, LinkState::Idle) {
            return;
        }
        let bssid = ap.bssid;
        let ssid = ap.ssid.to_string();
        if ap.is_wpa2() {
            let (Some(pmk), Some(spa)) = (self.current_pmk(), self.sta_mac) else {
                return;
            };
            let handshake = Handshake::start(bssid, spa, pmk, now);
            self.state = LinkState::Authenticating { bssid, ssid: ssid.clone(), handshake };
            effects.notices.push(format!("unifi0 associated with '{ssid}' (WPA2 4-way starting)"));
        } else {
            self.state = LinkState::Connected { bssid, ssid: ssid.clone(), secured: false };
            effects.notices.push(format!("unifi0 associated with '{ssid}' (Open, port open)"));
        }
        effects.events.push((Carrier::On, Some(WifiEvent::Ap(bssid))));
    }

    fn apply_handshake_step(&mut self, step: wpa::Step, effects: &mut Effects) {
        if let Some(notice) = step.notice {
            effects.notices.push(notice);
        }
        if let Some(frame) = step.send {
            effects.to_guest.push(frame);
        }
        if step.authorized {
            if let LinkState::Authenticating { bssid, ssid, .. } = &self.state {
                self.state =
                    LinkState::Connected { bssid: *bssid, ssid: ssid.clone(), secured: true };
            }
        } else if step.failed {
            self.disconnect("WPA2 4-way handshake failed", effects);
        }
    }

    fn disconnect(&mut self, reason: &str, effects: &mut Effects) {
        self.state = LinkState::Idle;
        self.requested_ssid = None;
        self.requested_bssid = None;
        self.sta_has_rsn_ie = false;
        effects.notices.push(format!("unifi0 disconnected: {reason}"));
        effects.events.push((Carrier::Off, Some(WifiEvent::Ap(ZERO_BSSID))));
    }

    fn update_pmk_cache(&mut self, network: &Network) {
        let Security::Wpa2 { passphrase } = &network.security else {
            return;
        };
        if network.validate().is_err() {
            return;
        }
        if let Some(cached) = &self.pmk_cache
            && cached.ssid == network.ssid
            && cached.passphrase == *passphrase
        {
            return;
        }
        let pmk = wpa::pmk(passphrase, network.ssid.as_bytes());
        self.pmk_cache =
            Some(CachedPmk { ssid: network.ssid.clone(), passphrase: passphrase.clone(), pmk });
    }

    fn current_pmk(&self) -> Option<[u8; 32]> {
        let Security::Wpa2 { passphrase } = &self.network.security else {
            return None;
        };
        self.pmk_cache
            .as_ref()
            .filter(|c| c.ssid == self.network.ssid && c.passphrase == *passphrase)
            .map(|c| c.pmk)
    }

    /// Returns whether the controlled data port is currently open.
    #[cfg(test)]
    pub(crate) fn is_connected(&self) -> bool {
        matches!(self.state, LinkState::Connected { .. })
    }
}

/// Builds an ARM32 `iw_point` request with `length` and `flags`.
#[cfg(test)]
fn point_req(length: u16, flags: u16) -> [u8; WIRELESS_REQUEST] {
    let mut req = [0u8; WIRELESS_REQUEST];
    req[4..6].copy_from_slice(&length.to_le_bytes());
    req[6..8].copy_from_slice(&flags.to_le_bytes());
    req
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wifi::network::AP_BSSID;

    #[test]
    fn open_network_associates_bridges_frames_and_drops_live_on_toggle_off() {
        let t0 = Instant::now();
        let mut sta = Station::new(Network { enabled: true, ..Network::default() });
        sta.set_interface(Some([0x10, 0x53, 0x00, 0x5E, 0x00, 0x00]));

        // Scan triggers ScanComplete event and returns the BSS.
        let (ans, fx) = sta.wireless(command::SIWSCAN, [0; 16], &[], Mode::Managed, t0);
        assert_eq!(ans.status, 0);
        assert_eq!(fx.events, [(Carrier::Unchanged, Some(WifiEvent::ScanComplete))]);

        let (scan, _) = sta.wireless(command::GIWSCAN, point_req(4096, 0), &[], Mode::Managed, t0);
        assert_eq!(scan.status, 0);
        assert!(!scan.extra.is_empty());

        // Data frames are dropped before association.
        let sample_ipv4 = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1, 2, 3, 4, 5, 6, 0x08, 0x00, 1, 2];
        assert!(sta.transmit(sample_ipv4.to_vec(), t0).to_net.is_empty());
        assert!(sta.net_receive(sample_ipv4.to_vec()).to_guest.is_empty());

        // Associate via SIWESSID + SIWAP (matching wpa_supplicant order).
        let (_, fx_essid) =
            sta.wireless(command::SIWESSID, point_req(7, 1), b"nactwin", Mode::Managed, t0);
        assert_eq!(fx_essid.events, [(Carrier::On, Some(WifiEvent::Ap(AP_BSSID)))]);
        assert!(sta.is_connected());

        // Follow-up SIWAP(AP_BSSID) is idempotent.
        let (_, fx_ap) =
            sta.wireless(command::SIWAP, wireless::sockaddr(AP_BSSID), &[], Mode::Managed, t0);
        assert!(fx_ap.events.is_empty());

        // Controlled port is open in both directions.
        assert_eq!(sta.transmit(sample_ipv4.to_vec(), t0).to_net, [sample_ipv4.to_vec()]);
        assert_eq!(sta.net_receive(sample_ipv4.to_vec()).to_guest, [sample_ipv4.to_vec()]);

        // Live toggle OFF drops carrier and closes the port immediately.
        let drop_fx = sta.set_network(Network { enabled: false, ..Network::default() });
        assert_eq!(drop_fx.events, [(Carrier::Off, Some(WifiEvent::Ap(ZERO_BSSID)))]);
        assert!(!sta.is_connected());
        assert!(sta.transmit(sample_ipv4.to_vec(), t0).to_net.is_empty());
        let (empty_scan, _) =
            sta.wireless(command::GIWSCAN, point_req(4096, 0), &[], Mode::Managed, t0);
        assert!(empty_scan.extra.is_empty());
    }

    #[test]
    fn wpa2_gates_data_port_until_four_way_handshake_completes() {
        let t0 = Instant::now();
        let net = Network {
            enabled: true,
            ssid: "nactwin".into(),
            security: Security::Wpa2 { passphrase: "correcthorse".into() },
        };
        let mut sta = Station::new(net);
        sta.set_interface(Some([0x10, 0x53, 0x00, 0x5E, 0x00, 0x00]));

        // Without RSN IE (Open client), WPA2 AP refuses association.
        let (_, fx_open) =
            sta.wireless(command::SIWESSID, point_req(7, 1), b"nactwin", Mode::Managed, t0);
        assert!(fx_open.events.is_empty());

        // With RSN IE, station enters Authenticating: carrier rises for EAPOL, data stays blocked.
        sta.wireless(command::SIWGENIE, point_req(22, 0), &wpa::RSN_IE, Mode::Managed, t0);
        let (_, fx) =
            sta.wireless(command::SIWAP, wireless::sockaddr(AP_BSSID), &[], Mode::Managed, t0);
        assert_eq!(fx.events, [(Carrier::On, Some(WifiEvent::Ap(AP_BSSID)))]);
        assert!(!sta.is_connected());

        let sample_arp = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1, 2, 3, 4, 5, 6, 0x08, 0x06, 0, 1];
        assert!(sta.transmit(sample_arp.to_vec(), t0).to_net.is_empty());
        assert!(sta.net_receive(sample_arp.to_vec()).to_guest.is_empty());

        // Handshake timer emits M1/4 to guest.
        let due = sta.deadline().expect("M1 timer");
        let m1_fx = sta.timer(due);
        assert_eq!(m1_fx.to_guest.len(), 1);
        assert_eq!(u16::from_be_bytes([m1_fx.to_guest[0][12], m1_fx.to_guest[0][13]]), 0x888E);
    }

    fn associate_wpa2(sta: &mut Station, ssid: &str, now: Instant) -> Vec<u8> {
        sta.wireless(command::SIWGENIE, point_req(22, 0), &wpa::RSN_IE, Mode::Managed, now);
        let (_, fx) = sta.wireless(
            command::SIWESSID,
            point_req(ssid.len() as u16, 1),
            ssid.as_bytes(),
            Mode::Managed,
            now,
        );
        assert_eq!(fx.events, [(Carrier::On, Some(WifiEvent::Ap(AP_BSSID)))]);
        let (_, fx_ap) =
            sta.wireless(command::SIWAP, wireless::sockaddr(AP_BSSID), &[], Mode::Managed, now);
        assert!(fx_ap.events.is_empty());
        assert!(!sta.is_connected());
        let due = sta.deadline().expect("M1 timer");
        let m1_fx = sta.timer(due);
        assert_eq!(m1_fx.to_guest.len(), 1);
        m1_fx.to_guest.into_iter().next().unwrap()
    }

    fn complete_wpa2(sta: &mut Station, spa: [u8; 6], ssid: &str, passphrase: &str, now: Instant) {
        let m1 = associate_wpa2(sta, ssid, now);
        let (m2, ptk) =
            wpa::supplicant_m2(&m1, AP_BSSID, spa, passphrase, ssid.as_bytes(), [0x44; 32]);
        let m3_fx = sta.transmit(m2, now);
        assert!(!sta.is_connected());
        let m3 = m3_fx.to_guest.into_iter().next().expect("M3/4 emitted");
        let m4 = wpa::supplicant_m4(&m3, AP_BSSID, spa, &ptk);
        let m4_fx = sta.transmit(m4, now);
        assert!(m4_fx.events.is_empty());
        assert!(sta.is_connected());
        assert!(sta.deadline().is_none());
    }

    #[test]
    fn full_wpa2_handshake_through_station_opens_data_port_and_rejects_wrong_passphrase() {
        let t0 = Instant::now();
        let spa = [0x10, 0x53, 0x00, 0x5E, 0x00, 0x00];
        let net = Network {
            enabled: true,
            ssid: "nactwin".into(),
            security: Security::Wpa2 { passphrase: "correcthorse".into() },
        };
        let mut sta = Station::new(net);
        sta.set_interface(Some(spa));

        // Wrong passphrase fails M2/4 MIC (no M3/4 emitted) and tears down after M1/4 retries exhaust.
        let m1_bad = associate_wpa2(&mut sta, "nactwin", t0);
        let (bad_m2, _) =
            wpa::supplicant_m2(&m1_bad, AP_BSSID, spa, "wrong-pass123", b"nactwin", [0x55; 32]);
        let bad_fx = sta.transmit(bad_m2, t0);
        assert!(bad_fx.to_guest.is_empty(), "MIC mismatch must never emit M3/4");
        assert!(!sta.is_connected());
        let mut fail_fx = Effects::default();
        while let Some(due) = sta.deadline() {
            let step = sta.timer(due);
            if !step.events.is_empty() {
                fail_fx = step;
                break;
            }
        }
        assert_eq!(fail_fx.events, [(Carrier::Off, Some(WifiEvent::Ap(ZERO_BSSID)))]);
        assert!(!sta.is_connected());
        assert!(sta.deadline().is_none());

        // Matching passphrase completes M1–M4 through Station and opens the controlled port.
        complete_wpa2(&mut sta, spa, "nactwin", "correcthorse", t0);
        let sample_ipv4 = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1, 2, 3, 4, 5, 6, 0x08, 0x00, 1, 2];
        assert_eq!(sta.transmit(sample_ipv4.to_vec(), t0).to_net, [sample_ipv4.to_vec()]);
        assert_eq!(sta.net_receive(sample_ipv4.to_vec()).to_guest, [sample_ipv4.to_vec()]);
    }

    #[test]
    fn toggle_off_mid_handshake_drops_carrier_and_ignores_late_eapol() {
        let t0 = Instant::now();
        let spa = [0x10, 0x53, 0x00, 0x5E, 0x00, 0x00];
        let net = Network {
            enabled: true,
            ssid: "nactwin".into(),
            security: Security::Wpa2 { passphrase: "correcthorse".into() },
        };
        let mut sta = Station::new(net.clone());
        sta.set_interface(Some(spa));

        let m1 = associate_wpa2(&mut sta, "nactwin", t0);
        assert!(sta.deadline().is_some());

        // Turning "In range" off mid-handshake drops carrier and clears the handshake timer.
        let drop_fx = sta.set_network(Network { enabled: false, ..net });
        assert_eq!(drop_fx.events, [(Carrier::Off, Some(WifiEvent::Ap(ZERO_BSSID)))]);
        assert!(!sta.is_connected());
        assert!(sta.deadline().is_none());

        // A late M2/4 arriving after toggle-off is ignored cleanly.
        let (late_m2, _) =
            wpa::supplicant_m2(&m1, AP_BSSID, spa, "correcthorse", b"nactwin", [0x44; 32]);
        let late_fx = sta.transmit(late_m2, t0);
        assert!(late_fx.to_guest.is_empty());
        assert!(late_fx.events.is_empty());
        assert!(!sta.is_connected());
    }

    #[test]
    fn changing_ssid_or_passphrase_while_authenticating_or_connected_disconnects() {
        let t0 = Instant::now();
        let spa = [0x10, 0x53, 0x00, 0x5E, 0x00, 0x00];
        let base = Network {
            enabled: true,
            ssid: "nactwin".into(),
            security: Security::Wpa2 { passphrase: "correcthorse".into() },
        };

        // 1. SSID change while Authenticating disconnects immediately.
        let mut sta = Station::new(base.clone());
        sta.set_interface(Some(spa));
        let _ = associate_wpa2(&mut sta, "nactwin", t0);
        let fx = sta.set_network(Network { ssid: "other-ap".into(), ..base.clone() });
        assert_eq!(fx.events, [(Carrier::Off, Some(WifiEvent::Ap(ZERO_BSSID)))]);
        assert!(sta.deadline().is_none());

        // 2. Passphrase change while Authenticating disconnects immediately.
        let mut sta = Station::new(base.clone());
        sta.set_interface(Some(spa));
        let _ = associate_wpa2(&mut sta, "nactwin", t0);
        let fx = sta.set_network(Network {
            security: Security::Wpa2 { passphrase: "new-passphrase".into() },
            ..base.clone()
        });
        assert_eq!(fx.events, [(Carrier::Off, Some(WifiEvent::Ap(ZERO_BSSID)))]);
        assert!(sta.deadline().is_none());

        // 3. SSID change while Connected (WPA2) drops carrier and closes data port.
        let mut sta = Station::new(base.clone());
        sta.set_interface(Some(spa));
        complete_wpa2(&mut sta, spa, "nactwin", "correcthorse", t0);
        let fx = sta.set_network(Network { ssid: "renamed-ap".into(), ..base.clone() });
        assert_eq!(fx.events, [(Carrier::Off, Some(WifiEvent::Ap(ZERO_BSSID)))]);
        assert!(!sta.is_connected());

        // 4. Passphrase change while Connected (WPA2) drops carrier and closes data port.
        let mut sta = Station::new(base.clone());
        sta.set_interface(Some(spa));
        complete_wpa2(&mut sta, spa, "nactwin", "correcthorse", t0);
        let fx = sta.set_network(Network {
            security: Security::Wpa2 { passphrase: "rotated-secret".into() },
            ..base
        });
        assert_eq!(fx.events, [(Carrier::Off, Some(WifiEvent::Ap(ZERO_BSSID)))]);
        assert!(!sta.is_connected());
    }

    #[test]
    fn debug_redacts_cached_passphrase_and_pmk() {
        let secret = "top-secret-wpa2-key";
        let net = Network {
            enabled: true,
            ssid: "nactwin".into(),
            security: Security::Wpa2 { passphrase: secret.into() },
        };
        let mut sta = Station::new(net);
        sta.set_interface(Some([0x10, 0x53, 0x00, 0x5E, 0x00, 0x00]));
        let _ = associate_wpa2(&mut sta, "nactwin", Instant::now());

        let expected_pmk = wpa::pmk(secret, b"nactwin");
        let pmk_slice = format!("{:?}", &expected_pmk[..6]);
        let rendered = format!("{sta:?}");
        assert!(!rendered.contains(secret), "passphrase leaked in Station Debug: {rendered}");
        assert!(!rendered.contains(&pmk_slice), "PMK bytes leaked in Station Debug: {rendered}");
        assert!(rendered.contains("<redacted>"), "expected redaction marker in: {rendered}");
    }
}
