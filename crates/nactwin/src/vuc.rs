//! Live host-side session on the emulated VUC link.
//!
//! Owns the [`ControlLink`] together with the [`Cluster`] state and watchdog reports it feeds.
//! Replacing or dropping a [`VucSession`] discards its state atomically, so a previous link's
//! reader thread can never race with a freshly connected session.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, Weak};

use nac_cluster::Cluster;
use nac_link::Traffic;
use nac_vuc::can::{ClusterDisplayMode, Language};
use nac_vuc::controls::{ControlLink, Event};

/// Maximum queued watchdog reports kept between UI frames.
const MAX_WATCHDOG_REPORTS: usize = 64;

#[derive(Default)]
struct Shared {
    cluster: Cluster,
    watchdog: VecDeque<bool>,
    language: Language,
    cluster_display: ClusterDisplayMode,
    // The link owns its reader callback. A strong reference here would keep it alive.
    link: Weak<ControlLink>,
}

/// One live VUC link together with its cluster state and watchdog queue.
pub struct VucSession {
    link: Arc<ControlLink>,
    state: Arc<Mutex<Shared>>,
}

impl VucSession {
    /// Connects to the VUC at `addr`, counting into `traffic`, and calls `wake` whenever visible
    /// cluster state changes or a watchdog report arrives.
    pub fn spawn(
        addr: SocketAddr,
        traffic: Arc<Traffic>,
        language: Language,
        cluster_display: ClusterDisplayMode,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(Shared { language, cluster_display, ..Shared::default() }));
        // Publish the link before the reader can process its first greeting.
        let mut initial = state.lock().unwrap_or_else(|e| e.into_inner());
        let shared = Arc::clone(&state);
        let link = Arc::new(ControlLink::spawn(addr, traffic, move |event| {
            if apply_event(&shared, event) {
                wake();
            }
        }));
        initial.link = Arc::downgrade(&link);
        drop(initial);
        Self { link, state }
    }

    /// Returns the underlying [`ControlLink`] for sending controls and reading address/traffic.
    pub fn link(&self) -> &ControlLink {
        &self.link
    }

    /// Returns a snapshot of the decoded instrument-cluster state.
    pub fn cluster(&self) -> Cluster {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).cluster.clone()
    }

    /// Updates the car's language immediately and remembers it across reconnects.
    pub fn set_language(&self, language: Language) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.language = language;
        self.link.language(language);
    }

    /// Updates the cluster LVDS2 display mode request (`0x2d7`) when it changes and remembers it
    /// across reconnects.
    pub fn set_cluster_display(&self, mode: ClusterDisplayMode) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.cluster_display != mode {
            state.cluster_display = mode;
            self.link.cluster_display(mode);
        }
    }

    /// Drains all watchdog reports received since the last call.
    pub fn drain_watchdog_reports(&self) -> Vec<bool> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).watchdog.drain(..).collect()
    }
}

/// Applies one VUC link event to `shared`, returning `true` when the UI should repaint.
fn apply_event(shared: &Mutex<Shared>, event: Event) -> bool {
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    match event {
        Event::Connected => {
            if let Some(link) = guard.link.upgrade() {
                link.language(guard.language);
                link.cluster_display(guard.cluster_display);
            }
            if guard.cluster == Cluster::default() {
                false
            } else {
                guard.cluster.clear();
                true
            }
        }
        Event::Watchdog { reset } => {
            if reset {
                guard.cluster.clear();
            }
            if guard.watchdog.len() >= MAX_WATCHDOG_REPORTS {
                guard.watchdog.pop_front();
            }
            guard.watchdog.push_back(reset);
            true
        }
        Event::Can { id, data } => guard.cluster.apply(id, &data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakes_only_on_visible_cluster_change_and_clears_on_reconnect_or_reset() {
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

        // Reconnect clears non-empty cluster and wakes once; a second connect is a no-op.
        assert!(apply_event(&shared, Event::Connected));
        assert_eq!(shared.lock().unwrap().cluster, Cluster::default());
        assert!(!apply_event(&shared, Event::Connected));

        // Watchdog reset clears cluster and caps the watchdog queue.
        assert!(apply_event(
            &shared,
            Event::Can { id: nac_cluster::can_id::CLOCK, data: vec![26, 4, 15, 10, 5] }
        ));
        for _ in 0..(MAX_WATCHDOG_REPORTS + 5) {
            assert!(apply_event(&shared, Event::Watchdog { reset: true }));
        }
        let guard = shared.lock().unwrap();
        assert_eq!(guard.cluster, Cluster::default());
        assert_eq!(guard.watchdog.len(), MAX_WATCHDOG_REPORTS);
    }

    #[test]
    fn the_car_ignores_startup_language_frames() {
        let shared = Mutex::new(Shared::default());
        for byte in [0x00, 0x04, 0x08, 0x80] {
            let data = vec![byte, 0x18, 0, 0, 0, 0x40, 0, 0];
            assert!(!apply_event(&shared, Event::Can { id: 0x15b, data }));
        }
        assert_eq!(shared.lock().unwrap().language, Language::German);
    }

    #[test]
    fn spawned_session_decodes_can_and_watchdog_over_loopback() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let session = VucSession::spawn(
            listener.local_addr().unwrap(),
            Arc::default(),
            Language::German,
            ClusterDisplayMode::FullScreen,
            move || {
                wakes_cb.fetch_add(1, Ordering::Relaxed);
            },
        );
        let (mut vuc, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(vuc.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), "hello 1");

        vuc.write_all(b"hello 1\ncan 1e9 50ff0800\nwatchdog logged\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while wakes.load(Ordering::Relaxed) < 2 {
            assert!(Instant::now() < deadline, "timed out waiting for VucSession events");
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(session.cluster().nav.displayed_speed_limit(), Some(80));
        assert_eq!(session.drain_watchdog_reports(), vec![false]);
        assert!(session.drain_watchdog_reports().is_empty());
        vuc.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        session.set_language(Language::English);
        session.set_cluster_display(ClusterDisplayMode::NoVideo);
        session.set_cluster_display(ClusterDisplayMode::NoVideo);
        assert_eq!(lines.next().unwrap().unwrap(), "language german");
        assert_eq!(lines.next().unwrap().unwrap(), "cluster-display full");
        assert_eq!(lines.next().unwrap().unwrap(), "language english");
        assert_eq!(lines.next().unwrap().unwrap(), "cluster-display off");
        vuc.write_all(b"hello 1\n").unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), "language english");
        assert_eq!(lines.next().unwrap().unwrap(), "cluster-display off");
        drop(session);
    }
}
