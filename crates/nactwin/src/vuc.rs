//! Live host-side session on the emulated VUC link.
//!
//! Owns the [`ControlLink`] together with the [`Cluster`] state, VUC lifecycle mode/pop-up state,
//! and watchdog reports it feeds. Replacing or dropping a [`VucSession`] discards its state
//! atomically, so a previous link's reader thread can never race with a freshly connected session.

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use nac_cluster::Cluster;
use nac_link::Traffic;
use nac_vuc::can::ClusterTheme;
use nac_vuc::can::climate::Climate;
use nac_vuc::controls::{ControlLink, Event};
use nac_vuc::protocol::HostMessage;
use nac_vuc::sys::{AppMode, Popup};

/// Maximum queued watchdog reports kept between UI frames.
const MAX_WATCHDOG_REPORTS: usize = 64;

/// Snapshot of the VUC's reported lifecycle state (displayed in the sidebar and used by window
/// close to choose between cut power, fast shutdown, and normal shutdown).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VucStatus {
    /// Latest application mode requested or reached by the head unit.
    pub mode: Option<AppMode>,
    /// Active system pop-up (`01 0b`), if any.
    pub popup: Option<Popup>,
    /// Startup reached its full operational target (safe for immediate normal shutdown).
    pub operational: bool,
    /// Guest sound driver is currently capturing from the host PC's microphone.
    pub mic_capturing: bool,
}

#[derive(Default)]
struct Shared {
    cluster: Cluster,
    hvac: crate::hvac::Hvac,
    buttons: crate::bsi::ButtonInput,
    settings_request: Option<nac_vuc::can::VehicleSettings>,
    /// Only the latest valid setting matters between BSI ticks.
    clock_request: Option<i64>,
    cluster_theme: Option<ClusterTheme>,
    warned_bad_clock: bool,
    watchdog: VecDeque<bool>,
    status: VucStatus,
    powered_off: bool,
}

impl Shared {
    fn reset_bus(&mut self) {
        self.status = VucStatus::default();
        self.cluster.clear();
        self.clock_request = None;
        self.hvac.reset();
        self.buttons = Default::default();
        self.settings_request = None;
    }
}

struct ActiveLink {
    link: ControlLink,
    state: Arc<Mutex<Shared>>,
    /// Whether `PanelKey::Power` pressed `Key::Standby` on this link (so its release always goes
    /// out even if ignition changed while held, and replacing/disconnecting the link clears it).
    power_standby_held: bool,
}

impl ActiveLink {
    fn spawn(
        addr: SocketAddr,
        traffic: Arc<Traffic>,
        climate: Climate,
        initial_sync: impl Fn() -> Vec<HostMessage> + Send + Sync + 'static,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(Shared {
            hvac: crate::hvac::Hvac::new(climate),
            ..Default::default()
        }));
        let event_state = Arc::clone(&state);
        let link = ControlLink::spawn(addr, traffic, initial_sync, move |event| {
            if apply_event(&event_state, event) {
                wake();
            }
        });
        Self { link, state, power_standby_held: false }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Host-side VUC session: manages the active [`ControlLink`] together with its cluster state,
/// lifecycle status, and watchdog queue.
#[derive(Default)]
pub struct VucSession {
    active: Option<ActiveLink>,
}

impl VucSession {
    /// Returns the socket address of the currently connected VUC link, if any.
    pub fn target(&self) -> Option<SocketAddr> {
        self.active.as_ref().map(|a| a.link.addr())
    }

    /// Points the session at `target`, replacing any previous link atomically. `initial_sync`
    /// produces the messages sent eagerly on the link thread whenever the VUC greets.
    pub fn set_target(
        &mut self,
        target: Option<SocketAddr>,
        traffic: Arc<Traffic>,
        climate: Climate,
        initial_sync: impl Fn() -> Vec<HostMessage> + Send + Sync + 'static,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        if self.target() == target {
            return;
        }
        self.active =
            target.map(|addr| ActiveLink::spawn(addr, traffic, climate, initial_sync, wake));
    }

    /// Drops the active link, if any.
    pub fn disconnect(&mut self) {
        self.active = None;
    }

    /// Returns the underlying [`ControlLink`] while connected, for sending keys/rotaries or
    /// reading traffic/address.
    pub fn link(&self) -> Option<&ControlLink> {
        self.active.as_ref().map(|a| &a.link)
    }

    /// Sends `messages` over the active VUC link. The local cluster sees BSI clock frames even
    /// before the VUC greets.
    pub fn send(&self, messages: &[HostMessage]) {
        let Some(active) = &self.active else { return };
        for message in messages {
            if let HostMessage::Clock(bytes) = message {
                active.lock().cluster.apply(nac_vuc::can::CLOCK_FRAME, bytes);
            }
            active.link.send(message);
        }
    }

    /// Presses or releases `Key::Standby` on the active VUC link, tracking hold state on the link
    /// so releasing always clears a held key even if ignition changed, and disconnecting resets it.
    pub fn set_power_standby(&mut self, down: bool) {
        let Some(active) = &mut self.active else {
            return;
        };
        if down {
            active.link.key(nac_vuc::keys::Key::Standby, true);
            active.power_standby_held = true;
        } else if std::mem::take(&mut active.power_standby_held) {
            active.link.key(nac_vuc::keys::Key::Standby, false);
        }
    }

    /// The latest confirmed theme, consumed once by the dashboard.
    pub fn take_cluster_theme(&self) -> Option<ClusterTheme> {
        self.active.as_ref()?.lock().cluster_theme.take()
    }

    /// The latest `0x39b` setting in local minutes since 1970, consumed once by the BSI.
    pub fn take_clock_request(&self) -> Option<i64> {
        self.active.as_ref()?.lock().clock_request.take()
    }

    /// Returns `true` once when the active VUC reports `power off` after completing a shutdown.
    pub fn take_power_off(&self) -> bool {
        self.active.as_ref().is_some_and(|a| std::mem::take(&mut a.lock().powered_off))
    }

    /// Returns the VUC's latest reported lifecycle mode and active pop-up.
    pub fn status(&self) -> VucStatus {
        self.active.as_ref().map(|a| a.lock().status).unwrap_or_default()
    }

    pub(crate) fn confirm_climate(&self, awake: bool) -> Option<Climate> {
        self.active.as_ref()?.lock().hvac.confirm(awake)
    }

    pub(crate) fn take_switch_changes(
        &self,
    ) -> (
        HashSet<nac_vuc::can::DriveButton>,
        Vec<crate::bsi::Trip>,
        Option<nac_vuc::can::VehicleSettings>,
    ) {
        let Some(active) = &self.active else { return Default::default() };
        let mut guard = active.lock();
        let (buttons, trips) = guard.buttons.take();
        (buttons, trips, guard.settings_request.take())
    }

    /// Returns a snapshot of the decoded instrument-cluster state while connected.
    pub fn cluster(&self) -> Option<Cluster> {
        self.active.as_ref().map(|a| a.lock().cluster.clone())
    }

    /// Drains all watchdog reports received since the last call.
    pub fn drain_watchdog_reports(&self) -> Vec<bool> {
        self.active.as_ref().map(|a| a.lock().watchdog.drain(..).collect()).unwrap_or_default()
    }
}

/// Applies one VUC link event to `shared`, returning `true` when the UI should repaint.
fn apply_event(shared: &Mutex<Shared>, event: Event) -> bool {
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    match event {
        Event::Connected => {
            guard.warned_bad_clock = false;
            guard.reset_bus();
            true
        }
        Event::Mode(mode) | Event::Reached(mode) => {
            let changed = guard.status.mode != Some(mode);
            guard.status.mode = Some(mode);
            changed
        }
        Event::Popup { popup, open } => {
            let next = if open { Some(popup) } else { None };
            let changed = guard.status.popup != next;
            guard.status.popup = next;
            changed
        }
        Event::Operational => {
            let changed = !guard.status.operational;
            guard.status.operational = true;
            changed
        }
        Event::Microphone { capturing } => {
            let changed = guard.status.mic_capturing != capturing;
            guard.status.mic_capturing = capturing;
            changed
        }
        Event::ClusterTheme(theme) => {
            guard.cluster_theme = Some(theme);
            true
        }
        Event::PowerOff => {
            guard.powered_off = true;
            guard.status.mode = Some(AppMode::Shutdown);
            guard.status.popup = None;
            guard.status.mic_capturing = false;
            true
        }
        Event::Watchdog { reset } => {
            if reset {
                guard.reset_bus();
            }
            if guard.watchdog.len() >= MAX_WATCHDOG_REPORTS {
                guard.watchdog.pop_front();
            }
            guard.watchdog.push_back(reset);
            true
        }
        Event::CanShutdown => {
            guard.hvac.reset();
            guard.buttons = Default::default();
            guard.settings_request = None;
            false
        }
        Event::Can { id: nac_vuc::can::climate::COMMAND, data } => guard.hvac.update(&data),
        Event::Can { id: nac_vuc::can::SETTINGS_REQUEST, data } => {
            let Some(request) = nac_vuc::can::VehicleSettings::requested(&data) else {
                return false;
            };
            guard.settings_request = Some(request);
            true
        }
        Event::Can { id: nac_vuc::can::CLOCK_REQUEST, data } => {
            let Some(minute) = nac_vuc::can::DateTime::requested_minutes(&data) else {
                if !guard.warned_bad_clock {
                    guard.warned_bad_clock = true;
                    log::warn!("VUC link: ignoring invalid clock setting on CAN 0x39b");
                }
                return false;
            };
            guard.clock_request = Some(minute);
            true
        }
        Event::Can { id, data } => {
            let pressed = guard.buttons.update(id, &data);
            guard.cluster.apply(id, &data) || pressed
        }
    }
}

#[cfg(test)]
mod tests {
    use nac_link::testing::accept;
    use nac_vuc::can::{ClusterDisplayMode, ElectricalNetwork, Ignition, Language, LifePhase};

    use super::*;

    #[test]
    fn wakes_on_cluster_lifecycle_and_reconnect_and_caps_watchdog_queue() {
        let shared = Mutex::new(Shared::default());

        assert!(!apply_event(&shared, Event::Can { id: 0x224, data: vec![1, 2, 3] }));
        assert!(apply_event(
            &shared,
            Event::Can { id: nac_cluster::can_id::INFO_NAV2, data: vec![50, 0xff, 0x08, 0] }
        ));
        assert!(!apply_event(
            &shared,
            Event::Can { id: nac_cluster::can_id::INFO_NAV2, data: vec![50, 0xff, 0x08, 0] }
        ));

        assert!(apply_event(&shared, Event::Mode(AppMode::Shutdown)));
        assert!(apply_event(&shared, Event::Connected));
        {
            let guard = shared.lock().unwrap();
            assert_eq!(guard.cluster, Cluster::default());
            assert_eq!(guard.status, VucStatus::default());
        }

        assert!(apply_event(&shared, Event::Mode(AppMode::UserOn)));
        assert!(!apply_event(&shared, Event::Reached(AppMode::UserOn)));
        assert!(apply_event(&shared, Event::Popup { popup: Popup::ModeEco, open: true }));
        assert!(apply_event(&shared, Event::Operational));
        assert!(!apply_event(&shared, Event::Operational));
        assert_eq!(
            shared.lock().unwrap().status,
            VucStatus {
                mode: Some(AppMode::UserOn),
                popup: Some(Popup::ModeEco),
                operational: true,
                mic_capturing: false,
            }
        );
        assert!(apply_event(&shared, Event::PowerOff));
        assert!(shared.lock().unwrap().powered_off);

        assert!(apply_event(
            &shared,
            Event::Can { id: nac_vuc::can::CLOCK_REQUEST, data: vec![26, 4, 15, 10, 5, 0, 0, 0] }
        ));
        for _ in 0..(MAX_WATCHDOG_REPORTS + 5) {
            assert!(apply_event(&shared, Event::Watchdog { reset: true }));
        }
        let guard = shared.lock().unwrap();
        assert_eq!(guard.cluster, Cluster::default());
        assert_eq!(guard.clock_request, None);
        assert_eq!(guard.watchdog.len(), MAX_WATCHDOG_REPORTS);
    }

    #[test]
    fn can_restart_forgets_pending_climate_changes_and_held_switches() {
        let shared = Mutex::new(Shared::default());
        let rear = || Event::Can { id: 0x364, data: vec![0, 0, 0x3e, 0x78, 0, 0, 0, 0] };
        assert!(apply_event(&shared, rear()));
        apply_event(&shared, Event::CanShutdown);
        assert_eq!(shared.lock().unwrap().hvac.confirm(true), None);
        assert!(apply_event(&shared, rear()));
        let changed = shared.lock().unwrap().hvac.confirm(true).unwrap();
        assert!(!changed.rear);
    }

    #[test]
    fn can_restart_forgets_a_press_without_a_release() {
        let shared = Mutex::new(Shared::default());
        let press = || Event::Can { id: 0x1a9, data: vec![0, 0, 0, 8, 0, 0, 0, 0] };
        assert!(apply_event(&shared, press()));
        assert!(!apply_event(&shared, press()));
        apply_event(&shared, Event::CanShutdown);
        assert!(apply_event(&shared, press()));
    }

    #[test]
    fn reconnect_discards_queued_changes_and_previous_button_levels() {
        let shared = Mutex::new(Shared::default());
        let press = || Event::Can { id: 0x1a9, data: vec![0, 0x7f, 0xff, 8, 0xff, 0, 0x50, 0] };
        let request = Event::Can { id: 0x15b, data: vec![0, 4, 0, 0, 0, 0, 0, 0] };
        assert!(apply_event(&shared, press()));
        assert!(apply_event(&shared, request));
        apply_event(&shared, Event::Connected);
        {
            let mut guard = shared.lock().unwrap();
            let (buttons, trips) = guard.buttons.take();
            assert!(buttons.is_empty() && trips.is_empty());
            assert!(guard.settings_request.is_none());
        }
        assert!(apply_event(&shared, press()));
    }

    #[test]
    fn the_car_ignores_startup_language_frames() {
        let shared = Mutex::new(Shared::default());
        for byte in [0x00, 0x04, 0x08, 0x80] {
            let data = vec![byte, 0x18, 0, 0, 0, 0x40, 0, 0];
            assert!(!apply_event(&shared, Event::Can { id: 0x15b, data }));
        }
    }

    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::time::{Duration, Instant, UNIX_EPOCH};

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn connected_session(
        initial_sync: impl Fn() -> Vec<HostMessage> + Send + Sync + 'static,
    ) -> (VucSession, TcpStream, mpsc::Receiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (wake_tx, wake_rx) = mpsc::channel();
        let mut session = VucSession::default();
        let addr = listener.local_addr().unwrap();
        session.set_target(
            Some(addr),
            Arc::default(),
            Climate::default(),
            initial_sync,
            move || {
                let _ = wake_tx.send(());
            },
        );
        assert_eq!(session.target(), Some(addr));
        let vuc = accept(&listener);
        vuc.set_read_timeout(Some(TIMEOUT)).unwrap();
        vuc.set_write_timeout(Some(TIMEOUT)).unwrap();
        (session, vuc, wake_rx)
    }

    #[test]
    fn a_confirmed_theme_is_consumed_once() {
        let (session, mut vuc, wake) = connected_session(Vec::new);
        vuc.write_all(b"hello 1\ncluster-theme 4\n").unwrap();
        wake.recv_timeout(TIMEOUT).unwrap();
        wake.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(session.take_cluster_theme(), ClusterTheme::new(4));
        assert_eq!(session.take_cluster_theme(), None);
    }

    #[test]
    fn only_a_valid_time_setting_changes_the_bsi_clock() {
        let mut bsi = crate::bsi::Bsi::default();
        bsi.set_ignition(true);
        let sync = vec![
            HostMessage::ShutdownMediaEvo { enabled: false },
            HostMessage::Language(Language::English),
            HostMessage::ClusterDisplay(ClusterDisplayMode::NoVideo),
            bsi.sync_message(),
        ];
        let (session, mut vuc, wake_rx) = connected_session(move || sync.clone());
        let mut lines = BufReader::new(vuc.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
        vuc.write_all(b"hello 1\n").unwrap();
        // Eager sync arrives immediately on greeting without any UI-frame call.
        assert_eq!(lines.next().unwrap().unwrap(), "option shutdown-media-evo off");
        assert_eq!(lines.next().unwrap().unwrap(), "language english");
        assert_eq!(lines.next().unwrap().unwrap(), "cluster-display off");
        assert_eq!(lines.next().unwrap().unwrap(), bsi.sync_message().to_string());
        wake_rx.recv_timeout(TIMEOUT).unwrap();
        // A truncated request must not replace the valid one. The cluster reads the BSI.
        vuc.write_all(b"can 39b 9b0101013b000000\ncan 39b 7d01010000\nmode user-on\n").unwrap();
        wake_rx.recv_timeout(TIMEOUT).unwrap();
        wake_rx.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(session.cluster().unwrap().clock, None);
        let utc = UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        let request = session.take_clock_request().unwrap();
        assert_eq!(session.take_clock_request(), None);
        assert_eq!(bsi.requested_offset(request, utc, 3600), Some(60));
        bsi.set_clock_offset(60);
        let now = Instant::now();
        for (elapsed, expected) in [(0, "clock 9b0101013b000000"), (1, "clock 9b01010200000000")] {
            let delta = Duration::from_secs(elapsed);
            session.send(&[bsi.clock(now + delta, || (utc + delta, 3600)).unwrap()]);
            assert_eq!(lines.next().unwrap().unwrap(), expected);
            assert_eq!(session.cluster().unwrap().clock.unwrap().year, 2027);
        }
    }

    #[test]
    fn spawned_session_syncs_eagerly_on_greet_and_reconnect_with_latest_state() {
        let sync = Arc::new(Mutex::new(vec![
            HostMessage::ShutdownMediaEvo { enabled: false },
            HostMessage::Language(Language::German),
            HostMessage::ClusterDisplay(ClusterDisplayMode::FullScreen),
            HostMessage::Bsi {
                life_phase: LifePhase::Wakeup,
                ignition: Ignition::Off,
                shutdown_media: false,
                electrical_network: ElectricalNetwork::Normal,
                radio_toggle: false,
            },
        ]));
        let greet_sync = Arc::clone(&sync);
        let (mut session, mut vuc, wake_rx) =
            connected_session(move || greet_sync.lock().unwrap().clone());
        let mut lines = BufReader::new(vuc.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");

        // Pre-greeting snapshot update is reflected immediately when the guest greets.
        *sync.lock().unwrap() = vec![
            HostMessage::ShutdownMediaEvo { enabled: false },
            HostMessage::Language(Language::German),
            HostMessage::ClusterDisplay(ClusterDisplayMode::FullScreen),
            HostMessage::Bsi {
                life_phase: LifePhase::Wakeup,
                ignition: Ignition::Off,
                shutdown_media: false,
                electrical_network: ElectricalNetwork::Normal,
                radio_toggle: true,
            },
        ];
        session.send(&[HostMessage::RadioToggle { active: true }]);

        vuc.write_all(
            b"hello 1\nmode user-on\npopup mode-eco open\ncan 1e9 50ff0800\nwatchdog logged\n",
        )
        .unwrap();
        // Eager sync lands immediately on greeting with no UI-frame call.
        assert_eq!(lines.next().unwrap().unwrap(), "option shutdown-media-evo off");
        assert_eq!(lines.next().unwrap().unwrap(), "language german");
        assert_eq!(lines.next().unwrap().unwrap(), "cluster-display full");
        assert_eq!(lines.next().unwrap().unwrap(), "bsi wakeup off off off on");
        for _ in 0..5 {
            wake_rx.recv_timeout(TIMEOUT).unwrap();
        }

        session.send(&[
            HostMessage::Language(Language::English),
            HostMessage::ClusterDisplay(ClusterDisplayMode::NoVideo),
        ]);
        assert_eq!(lines.next().unwrap().unwrap(), "language english");
        assert_eq!(lines.next().unwrap().unwrap(), "cluster-display off");

        assert_eq!(
            session.status(),
            VucStatus {
                mode: Some(AppMode::UserOn),
                popup: Some(Popup::ModeEco),
                operational: false,
                mic_capturing: false,
            }
        );
        assert_eq!(session.cluster().unwrap().nav.displayed_speed_limit(), Some(80));
        assert_eq!(session.drain_watchdog_reports(), vec![false]);
        assert!(session.drain_watchdog_reports().is_empty());

        // Reconnect invokes the greet callback again with the latest snapshot.
        *sync.lock().unwrap() = vec![
            HostMessage::ShutdownMediaEvo { enabled: false },
            HostMessage::Language(Language::English),
            HostMessage::ClusterDisplay(ClusterDisplayMode::NoVideo),
            HostMessage::Bsi {
                life_phase: LifePhase::Normal,
                ignition: Ignition::On,
                shutdown_media: false,
                electrical_network: ElectricalNetwork::Normal,
                radio_toggle: false,
            },
        ];
        vuc.write_all(b"hello 1\n").unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), "option shutdown-media-evo off");
        assert_eq!(lines.next().unwrap().unwrap(), "language english");
        assert_eq!(lines.next().unwrap().unwrap(), "cluster-display off");
        assert_eq!(lines.next().unwrap().unwrap(), "bsi normal on off off off");
        wake_rx.recv_timeout(TIMEOUT).unwrap();

        session.disconnect();
        assert!(session.cluster().is_none());
    }

    #[test]
    fn can_1a9_bits_6_and_7_emit_rising_edge_trip_resets() {
        let shared = Mutex::new(Shared::default());
        assert!(apply_event(
            &shared,
            Event::Can { id: 0x1a9, data: vec![0x02, 0, 0, 0, 0, 0, 0, 0] }
        ));
        assert!(!apply_event(
            &shared,
            Event::Can { id: 0x1a9, data: vec![0x02, 0, 0, 0, 0, 0, 0, 0] }
        ));
        assert_eq!(shared.lock().unwrap().buttons.take().1, vec![crate::bsi::Trip::One]);

        // Release then pulse Trip 2 (bit 7 = 0x01).
        apply_event(&shared, Event::Can { id: 0x1a9, data: vec![0; 8] });
        assert!(apply_event(
            &shared,
            Event::Can { id: 0x1a9, data: vec![0x01, 0, 0, 0, 0, 0, 0, 0] }
        ));
        assert_eq!(shared.lock().unwrap().buttons.take().1, vec![crate::bsi::Trip::Two]);
    }
}
