//! Host physical USB device passthrough for the desktop app.
//!
//! Runs a single owned background thread that talks strictly to the platform-neutral
//! [`UsbBackend`] interface in `nac-usb`: listing host devices, running one-shot share/unshare,
//! setup, or opt-in notice actions, hot-plugging attached `usb-redir` endpoints onto the running
//! machine's `qemu-xhci` bus through QMP (`chardev-add` + `device_add`), watching attached
//! endpoints for status changes or physical unplugs, and detaching everything cleanly when the
//! machine stops or the app closes. The UI thread never blocks on subprocesses, TCP connections,
//! or QMP calls.

mod view;

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui::Ui;
use nac_emu::qmp::{Qmp, QmpError};
use nac_link::Deadline;
use nac_usb::{
    ActionOutcome, AttachedEndpoint, BackendStatus, BridgeStatus, HostDevice, UsbBackend,
};

use crate::net::lock;

/// Maximum queued UI commands; prevents unbounded memory growth if a caller spams clicks.
const COMMAND_QUEUE_CAP: usize = 32;
/// How often the host USB device list is refreshed automatically while the USB sidebar section is
/// visible.
const REFRESH_INTERVAL: Duration = Duration::from_secs(3);
/// How often attached endpoints are checked for status transitions and physical unplugs.
const WATCH_TICK: Duration = Duration::from_millis(250);
/// How long we retry connecting to QEMU's single-client QMP port when it is momentarily busy with
/// the activity monitor.
const QMP_RETRY_WINDOW: Duration = Duration::from_secs(3);
/// Per-attempt QMP connect timeout (kept short so app shutdown never stalls `Drop`).
const QMP_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
/// Command timeout once a QMP session is open (longer than connect so `device_add` does not time
/// out under host load).
const QMP_COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
/// Pause between QMP connection retries.
const QMP_RETRY_PAUSE: Duration = Duration::from_millis(100);
/// Short retry window for best-effort `device_del` after the endpoint has already closed its
/// socket and released the physical device.
const QMP_DETACH_RETRY_WINDOW: Duration = Duration::from_millis(300);

/// Summary of one device currently attached by this app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedSummary {
    pub device: HostDevice,
    pub status: BridgeStatus,
}

/// Feedback line shown in the USB sidebar section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feedback {
    /// Quiet non-error note (for example, when a permission prompt was declined).
    Note(String),
    /// Error message shown in error styling.
    Error(String),
}

/// UI-readable snapshot of host USB passthrough state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub status: BackendStatus,
    pub attached: Vec<AttachedSummary>,
    pub busy: bool,
    pub feedback: Option<Feedback>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            status: BackendStatus::Ready { devices: Vec::new(), notice: None },
            attached: Vec::new(),
            busy: true,
            feedback: None,
        }
    }
}

enum BackendAction {
    Share(String),
    Unshare(String),
    Install,
    ResolveNotice,
}

enum Command {
    Wake,
    Refresh,
    Action(BackendAction),
    Attach(HostDevice),
    Detach(String),
}

struct AttachedSlot {
    qmp_id: String,
    device: HostDevice,
    endpoint: Box<dyn AttachedEndpoint>,
}

/// Manages physical USB passthrough on a dedicated worker thread. Dropping it sets `shutdown`,
/// immediately stops every attached endpoint so physical devices return to the host even if the
/// worker is waiting on an external prompt or command, and joins its thread.
pub struct UsbPassthrough {
    desired_target: Arc<Mutex<Option<SocketAddr>>>,
    sidebar_visible: Arc<AtomicBool>,
    slots: Arc<Mutex<Vec<AttachedSlot>>>,
    tx: Option<SyncSender<Command>>,
    shutdown: Arc<AtomicBool>,
    snapshot: Arc<Mutex<Snapshot>>,
    worker: Option<JoinHandle<()>>,
}

impl UsbPassthrough {
    /// Starts the background worker with the platform's default USB backend; `wake` is called
    /// whenever the snapshot changes (e.g. `ctx.request_repaint()`).
    pub fn spawn(wake: impl Fn() + Send + 'static) -> Self {
        Self::spawn_with(nac_usb::default_backend(), wake)
    }

    /// Starts the worker with an explicit [`UsbBackend`] (for tests or custom backends).
    pub fn spawn_with(backend: Arc<dyn UsbBackend>, wake: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::sync_channel(COMMAND_QUEUE_CAP);
        let desired_target = Arc::new(Mutex::new(None));
        let sidebar_visible = Arc::new(AtomicBool::new(true));
        let slots = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let worker_ctx = WorkerContext {
            desired_target: Arc::clone(&desired_target),
            sidebar_visible: Arc::clone(&sidebar_visible),
            slots: Arc::clone(&slots),
            shutdown: Arc::clone(&shutdown),
            snapshot: Arc::clone(&snapshot),
            backend,
        };
        let worker = match thread::Builder::new()
            .name("usb-passthrough".into())
            .spawn(move || run_worker(rx, worker_ctx, wake))
        {
            Ok(handle) => Some(handle),
            Err(err) => {
                log::warn!("usb: failed to spawn passthrough worker: {err}");
                let mut snap = lock(&snapshot);
                snap.busy = false;
                snap.status = BackendStatus::Error(format!("worker thread unavailable: {err}"));
                None
            }
        };
        Self { desired_target, sidebar_visible, slots, tx: Some(tx), shutdown, snapshot, worker }
    }

    /// Updates the running machine's QMP address. Stored unconditionally in shared state so
    /// clearing the target on machine stop can never be lost even if the command queue is full.
    pub fn set_target(&self, target: Option<SocketAddr>) {
        let mut current = lock(&self.desired_target);
        if *current == target {
            return;
        }
        *current = target;
        drop(current);
        self.send(Command::Wake);
    }

    /// Tracks whether the sidebar's USB section is currently visible so periodic polling pauses
    /// while the sidebar is hidden.
    pub fn set_sidebar_visible(&self, visible: bool) {
        let previous = self.sidebar_visible.swap(visible, Ordering::SeqCst);
        if visible && !previous {
            self.send(Command::Wake);
        }
    }

    /// Requests an immediate refresh of the host USB device list.
    pub fn refresh(&self) {
        self.send(Command::Refresh);
    }

    /// Requests sharing the device identified by `id` for passthrough.
    pub fn share(&self, id: &str) {
        self.send(Command::Action(BackendAction::Share(id.to_owned())));
    }

    /// Requests stopping passthrough sharing for the device identified by `id`.
    pub fn unshare(&self, id: &str) {
        self.send(Command::Action(BackendAction::Unshare(id.to_owned())));
    }

    /// Requests attaching `device` to the running machine.
    pub fn attach(&self, device: &HostDevice) {
        self.send(Command::Attach(device.clone()));
    }

    /// Requests detaching the device identified by `id`.
    pub fn detach(&self, id: &str) {
        self.send(Command::Detach(id.to_owned()));
    }

    /// Requests running the backend's one-time host setup step.
    pub fn install(&self) {
        self.send(Command::Action(BackendAction::Install));
    }

    /// Requests applying the backend's opt-in security or configuration notice action.
    pub fn resolve_notice(&self) {
        self.send(Command::Action(BackendAction::ResolveNotice));
    }

    /// Latest non-blocking snapshot for rendering the sidebar.
    pub fn snapshot(&self) -> Snapshot {
        lock(&self.snapshot).clone()
    }

    /// Renders the sidebar's physical USB device section.
    pub fn show_sidebar(&self, ui: &mut Ui, machine_running: bool) {
        view::show_sidebar(self, ui, machine_running);
    }

    fn send(&self, cmd: Command) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(cmd);
        }
    }
}

impl Drop for UsbPassthrough {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Stop every attached endpoint immediately so physical devices return to the host even if
        // the worker thread is busy inside an elevated prompt or subprocess wait.
        let active = std::mem::take(&mut *lock(&self.slots));
        for mut slot in active {
            slot.endpoint.stop();
        }
        // Dropping the sender wakes `rx.recv_timeout` even if the bounded queue is full.
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct WorkerState {
    backend: Arc<dyn UsbBackend>,
    slots: Arc<Mutex<Vec<AttachedSlot>>>,
    target: Option<SocketAddr>,
    next_slot_id: u64,
    status: BackendStatus,
    published_attached: Vec<AttachedSummary>,
    feedback: Option<Feedback>,
    last_refresh: Instant,
}

impl WorkerState {
    fn new(
        backend: Arc<dyn UsbBackend>,
        slots: Arc<Mutex<Vec<AttachedSlot>>>,
        shutdown: &AtomicBool,
    ) -> Self {
        let status = backend.list(shutdown);
        Self {
            backend,
            slots,
            target: None,
            next_slot_id: 1,
            status,
            published_attached: Vec::new(),
            feedback: None,
            last_refresh: Instant::now(),
        }
    }

    fn has_slots(&self) -> bool {
        !lock(&self.slots).is_empty()
    }

    fn attached_summaries(&self) -> Vec<AttachedSummary> {
        lock(&self.slots)
            .iter()
            .map(|slot| AttachedSummary {
                device: slot.device.clone(),
                status: slot.endpoint.status(),
            })
            .collect()
    }

    fn publish(&mut self, snapshot: &Mutex<Snapshot>, busy: bool, wake: &dyn Fn()) {
        let attached = self.attached_summaries();
        self.published_attached = attached.clone();
        *lock(snapshot) = Snapshot {
            status: self.status.clone(),
            attached,
            busy,
            feedback: self.feedback.clone(),
        };
        wake();
    }

    fn refresh(&mut self, shutdown: &AtomicBool) {
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        let next = self.backend.list(shutdown);
        if !shutdown.load(Ordering::SeqCst) {
            self.status = next;
            self.last_refresh = Instant::now();
        }
    }

    fn polling_paused(&self) -> bool {
        matches!(self.status, BackendStatus::SetupRequired(_) | BackendStatus::Unsupported)
    }

    fn next_timeout(&self, sidebar_visible: bool) -> Option<Duration> {
        if self.has_slots() {
            Some(WATCH_TICK)
        } else if !sidebar_visible || self.polling_paused() {
            None
        } else {
            Some(REFRESH_INTERVAL.saturating_sub(self.last_refresh.elapsed()))
        }
    }

    fn refresh_if_due(&mut self, sidebar_visible: bool, shutdown: &AtomicBool) -> bool {
        if !sidebar_visible
            || self.polling_paused()
            || self.last_refresh.elapsed() < REFRESH_INTERVAL
        {
            return false;
        }
        let before = self.status.clone();
        self.refresh(shutdown);
        self.status != before
    }

    fn sync_target(&mut self, desired: Option<SocketAddr>, shutdown: &AtomicBool) -> bool {
        if self.target == desired {
            return false;
        }
        let had_slots = self.has_slots();
        self.detach_all(true, shutdown);
        self.target = desired;
        self.feedback = None;
        if had_slots {
            self.refresh(shutdown);
        }
        true
    }

    /// Detaches every attached device. When `notify_qmp` is false (app shutdown), skips QMP so
    /// closing the app never waits on an already-exiting QEMU.
    fn detach_all(&mut self, notify_qmp: bool, shutdown: &AtomicBool) {
        let qmp_addr = notify_qmp.then_some(self.target).flatten();
        let slots = std::mem::take(&mut *lock(&self.slots));
        for slot in slots {
            detach_slot(slot, qmp_addr, shutdown);
        }
    }

    /// Returns whether `action` is still applicable against the latest refreshed backend status,
    /// preventing duplicate UAC or installer prompts if the user double-clicks before `busy` draws.
    fn action_is_redundant(&self, action: &BackendAction) -> bool {
        match (&self.status, action) {
            (BackendStatus::Ready { devices, .. }, BackendAction::Share(id)) => devices
                .iter()
                .find(|d| d.id == *id)
                .is_some_and(|d| d.share != nac_usb::ShareState::NotShared),
            (BackendStatus::Ready { devices, .. }, BackendAction::Unshare(id)) => devices
                .iter()
                .find(|d| d.id == *id)
                .is_some_and(|d| !matches!(d.share, nac_usb::ShareState::Shared { .. })),
            (BackendStatus::Ready { .. }, BackendAction::Install) => true,
            (BackendStatus::Ready { notice: None, .. }, BackendAction::ResolveNotice) => true,
            _ => false,
        }
    }

    fn run_backend_action(&mut self, action: BackendAction, shutdown: &AtomicBool) {
        if self.action_is_redundant(&action) {
            return;
        }
        let outcome = match action {
            BackendAction::Share(id) => self.backend.share(&id, shutdown),
            BackendAction::Unshare(id) => self.backend.unshare(&id, shutdown),
            BackendAction::Install => self.backend.install(shutdown),
            BackendAction::ResolveNotice => self.backend.resolve_notice(shutdown),
        };
        match outcome {
            ActionOutcome::Done => {
                self.feedback = None;
                self.refresh(shutdown);
            }
            ActionOutcome::Cancelled(message) => {
                self.feedback = Some(Feedback::Note(message));
            }
            ActionOutcome::Failed(message) => {
                self.feedback = Some(Feedback::Error(message));
            }
        }
    }

    fn attach(&mut self, device: HostDevice, shutdown: &AtomicBool) {
        let Some(qmp_addr) = self.target else {
            self.feedback =
                Some(Feedback::Error("Start the head unit before attaching a USB device.".into()));
            return;
        };
        if lock(&self.slots).iter().any(|s| s.device.id == device.id) {
            return;
        }
        self.feedback = None;
        let endpoint = match self.backend.attach(&device.id, shutdown) {
            Ok(endpoint) => endpoint,
            Err(err) => {
                log::warn!("usb: attach {} failed: {err}", device.id);
                self.feedback = Some(Feedback::Error(format!(
                    "Could not attach {} [{}]: {err}",
                    device.description, device.id
                )));
                return;
            }
        };
        let qmp_id = format!("nac-usb-{}", self.next_slot_id);
        self.next_slot_id = self.next_slot_id.wrapping_add(1);
        let listen_addr = endpoint.listen_addr();
        let attached = with_qmp_retry(qmp_addr, QMP_RETRY_WINDOW, shutdown, |qmp, deadline| {
            qmp.attach_usb_redir(&qmp_id, listen_addr, deadline)
        });
        if let Err(err) = attached {
            drop(endpoint);
            log::warn!("usb: QMP attach {qmp_id} failed: {err}");
            self.feedback = Some(Feedback::Error(format!(
                "QEMU refused USB device {}: {err}",
                device.description
            )));
            return;
        }
        log::info!(
            "usb: attached {} ({}) [{}] as {qmp_id}",
            device.description,
            device.vid_pid(),
            device.id
        );
        lock(&self.slots).push(AttachedSlot { qmp_id, device, endpoint });
        self.refresh(shutdown);
    }

    fn detach(&mut self, id: &str, shutdown: &AtomicBool) {
        let slot = {
            let mut slots = lock(&self.slots);
            let Some(pos) = slots.iter().position(|s| s.device.id == id) else { return };
            slots.remove(pos)
        };
        detach_slot(slot, self.target, shutdown);
        self.feedback = None;
        self.refresh(shutdown);
    }

    /// Removes any slot whose endpoint ended on its own (e.g. physical unplug), cleans up its QEMU
    /// device, and reports whether any attached status changed (`Connecting -> Attached`).
    fn watch_slots(&mut self, shutdown: &AtomicBool) -> bool {
        let mut ended = Vec::new();
        {
            let mut slots = lock(&self.slots);
            let mut i = 0;
            while i < slots.len() {
                if let BridgeStatus::Detached(reason) = slots[i].endpoint.status() {
                    ended.push((slots.remove(i), reason));
                } else {
                    i += 1;
                }
            }
        }
        if !ended.is_empty() {
            for (slot, reason) in ended {
                log::info!("usb: {} [{}] ended: {reason}", slot.device.description, slot.device.id);
                self.feedback = Some(Feedback::Error(format!(
                    "{} detached ({reason}).",
                    slot.device.description
                )));
                detach_slot(slot, self.target, shutdown);
            }
            self.refresh(shutdown);
            return true;
        }
        self.attached_summaries() != self.published_attached
    }
}

fn detach_slot(mut slot: AttachedSlot, qmp_addr: Option<SocketAddr>, shutdown: &AtomicBool) {
    slot.endpoint.stop();
    if let Some(qmp_addr) = qmp_addr
        && !shutdown.load(Ordering::SeqCst)
        && let Err(err) =
            with_qmp_retry(qmp_addr, QMP_DETACH_RETRY_WINDOW, shutdown, |qmp, deadline| {
                qmp.detach_usb_redir(&slot.qmp_id, deadline)
            })
    {
        log::debug!("usb: QMP detach {} ({}): {err}", slot.qmp_id, slot.device.id);
    }
    log::info!("usb: detached {} [{}]", slot.device.description, slot.device.id);
}

fn with_qmp_retry<T>(
    addr: SocketAddr,
    retry_window: Duration,
    shutdown: &AtomicBool,
    mut action: impl FnMut(&mut Qmp, Deadline<'_>) -> Result<T, QmpError>,
) -> Result<T, QmpError> {
    let deadline = Instant::now() + retry_window;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return Err(QmpError::Io(io::Error::from(io::ErrorKind::Interrupted)));
        }
        match Qmp::connect(addr, Deadline::after(QMP_CONNECT_TIMEOUT)) {
            Ok(mut qmp) => return action(&mut qmp, Deadline::after(QMP_COMMAND_TIMEOUT)),
            // ConnectionRefused means QEMU is gone; retrying would only stall.
            Err(QmpError::Io(err)) if err.kind() == io::ErrorKind::ConnectionRefused => {
                return Err(QmpError::Io(err));
            }
            Err(err) if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline => {
                return Err(err);
            }
            Err(_) => thread::sleep(QMP_RETRY_PAUSE),
        }
    }
}

struct WorkerContext {
    desired_target: Arc<Mutex<Option<SocketAddr>>>,
    sidebar_visible: Arc<AtomicBool>,
    slots: Arc<Mutex<Vec<AttachedSlot>>>,
    shutdown: Arc<AtomicBool>,
    snapshot: Arc<Mutex<Snapshot>>,
    backend: Arc<dyn UsbBackend>,
}

fn run_worker(rx: mpsc::Receiver<Command>, ctx: WorkerContext, wake: impl Fn() + Send + 'static) {
    let mut state =
        WorkerState::new(Arc::clone(&ctx.backend), Arc::clone(&ctx.slots), &ctx.shutdown);
    state.publish(&ctx.snapshot, false, &wake);

    while !ctx.shutdown.load(Ordering::SeqCst) {
        let sidebar_visible = ctx.sidebar_visible.load(Ordering::SeqCst);
        let event = match state.next_timeout(sidebar_visible) {
            Some(timeout) => rx.recv_timeout(timeout),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        if matches!(event, Err(RecvTimeoutError::Disconnected))
            || ctx.shutdown.load(Ordering::SeqCst)
        {
            break;
        }

        let desired = *lock(&ctx.desired_target);
        let target_changed = state.sync_target(desired, &ctx.shutdown);

        match event {
            Ok(Command::Refresh) => {
                state.feedback = None;
                state.publish(&ctx.snapshot, true, &wake);
                state.refresh(&ctx.shutdown);
                state.publish(&ctx.snapshot, false, &wake);
            }
            Ok(Command::Action(action)) => {
                if !state.action_is_redundant(&action) {
                    state.feedback = None;
                    state.publish(&ctx.snapshot, true, &wake);
                    state.run_backend_action(action, &ctx.shutdown);
                    state.publish(&ctx.snapshot, false, &wake);
                }
            }
            Ok(Command::Attach(device)) => {
                state.publish(&ctx.snapshot, true, &wake);
                state.attach(device, &ctx.shutdown);
                state.publish(&ctx.snapshot, false, &wake);
            }
            Ok(Command::Detach(id)) => {
                state.publish(&ctx.snapshot, true, &wake);
                state.detach(&id, &ctx.shutdown);
                state.publish(&ctx.snapshot, false, &wake);
            }
            Ok(Command::Wake) | Err(RecvTimeoutError::Timeout) => {
                let mut changed = target_changed;
                if state.has_slots() && state.watch_slots(&ctx.shutdown) {
                    changed = true;
                }
                let visible = ctx.sidebar_visible.load(Ordering::SeqCst);
                if state.refresh_if_due(visible, &ctx.shutdown) {
                    changed = true;
                }
                if changed {
                    state.publish(&ctx.snapshot, false, &wake);
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    // Shutdown: drop all endpoints immediately so physical devices return to the host without
    // waiting on QMP.
    state.detach_all(false, &ctx.shutdown);
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpListener};

    use nac_link::testing::accept_within;
    use nac_usb::{SecurityNotice, SetupAction, ShareState, UnsupportedBackend};

    use super::*;

    struct FakeEndpoint {
        listen_addr: SocketAddr,
        status: Arc<Mutex<BridgeStatus>>,
        stopped: Arc<AtomicBool>,
    }

    impl AttachedEndpoint for FakeEndpoint {
        fn listen_addr(&self) -> SocketAddr {
            self.listen_addr
        }

        fn status(&self) -> BridgeStatus {
            lock(&self.status).clone()
        }

        fn stop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
            *lock(&self.status) = BridgeStatus::Detached("stopped".into());
        }
    }

    struct FakeBackendState {
        status: BackendStatus,
        share_outcome: ActionOutcome,
        unshare_outcome: ActionOutcome,
        install_outcome: ActionOutcome,
        resolve_outcome: ActionOutcome,
        last_stopped: Option<Arc<AtomicBool>>,
        actions: Vec<String>,
    }

    struct FakeBackend {
        inner: Mutex<FakeBackendState>,
    }

    impl FakeBackend {
        fn new(status: BackendStatus) -> Arc<Self> {
            Arc::new(Self {
                inner: Mutex::new(FakeBackendState {
                    status,
                    share_outcome: ActionOutcome::Done,
                    unshare_outcome: ActionOutcome::Done,
                    install_outcome: ActionOutcome::Done,
                    resolve_outcome: ActionOutcome::Done,
                    last_stopped: None,
                    actions: Vec::new(),
                }),
            })
        }
    }

    impl UsbBackend for FakeBackend {
        fn list(&self, _shutdown: &AtomicBool) -> BackendStatus {
            lock(&self.inner).status.clone()
        }

        fn share(&self, id: &str, _shutdown: &AtomicBool) -> ActionOutcome {
            let mut inner = lock(&self.inner);
            inner.actions.push(format!("share:{id}"));
            let outcome = inner.share_outcome.clone();
            if outcome == ActionOutcome::Done
                && let BackendStatus::Ready { devices, .. } = &mut inner.status
                && let Some(dev) = devices.iter_mut().find(|d| d.id == id)
            {
                dev.share = ShareState::Shared { driver_replaced: false };
            }
            outcome
        }

        fn unshare(&self, id: &str, _shutdown: &AtomicBool) -> ActionOutcome {
            let mut inner = lock(&self.inner);
            inner.actions.push(format!("unshare:{id}"));
            let outcome = inner.unshare_outcome.clone();
            if outcome == ActionOutcome::Done
                && let BackendStatus::Ready { devices, .. } = &mut inner.status
                && let Some(dev) = devices.iter_mut().find(|d| d.id == id)
            {
                dev.share = ShareState::NotShared;
            }
            outcome
        }

        fn attach(
            &self,
            id: &str,
            _shutdown: &AtomicBool,
        ) -> Result<Box<dyn AttachedEndpoint>, String> {
            let mut inner = lock(&self.inner);
            inner.actions.push(format!("attach:{id}"));
            let stopped = Arc::new(AtomicBool::new(false));
            inner.last_stopped = Some(Arc::clone(&stopped));
            Ok(Box::new(FakeEndpoint {
                listen_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 42424)),
                status: Arc::new(Mutex::new(BridgeStatus::Attached)),
                stopped,
            }))
        }

        fn install(&self, _shutdown: &AtomicBool) -> ActionOutcome {
            let mut inner = lock(&self.inner);
            inner.actions.push("install".into());
            let outcome = inner.install_outcome.clone();
            if outcome == ActionOutcome::Done {
                inner.status = BackendStatus::Ready { devices: Vec::new(), notice: None };
            }
            outcome
        }

        fn resolve_notice(&self, _shutdown: &AtomicBool) -> ActionOutcome {
            let mut inner = lock(&self.inner);
            inner.actions.push("resolve_notice".into());
            let outcome = inner.resolve_outcome.clone();
            if outcome == ActionOutcome::Done
                && let BackendStatus::Ready { notice, .. } = &mut inner.status
            {
                *notice = None;
            }
            outcome
        }
    }

    fn spawn_fake_qmp(commands: Arc<Mutex<Vec<String>>>) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for _ in 0..2 {
                let Some(mut stream) = accept_within(&listener, Duration::from_secs(5)) else {
                    break;
                };
                stream.write_all(b"{\"QMP\":{\"version\":{},\"capabilities\":[]}}\r\n").unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let trimmed = line.trim().to_owned();
                    if !trimmed.is_empty() {
                        lock(&commands).push(trimmed);
                        let _ = stream.write_all(b"{\"return\":{}}\r\n");
                    }
                    line.clear();
                }
            }
        });
        (addr, handle)
    }

    fn wait_for(usb: &UsbPassthrough, predicate: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snap = usb.snapshot();
            if predicate(&snap) {
                return snap;
            }
            assert!(Instant::now() < deadline, "timed out waiting for snapshot: {snap:?}");
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn sample_device(share: ShareState) -> HostDevice {
        HostDevice {
            id: "1-2".into(),
            vendor_id: 0x1209,
            product_id: 0x0001,
            description: "Example Flash Drive".into(),
            share,
        }
    }

    #[test]
    fn one_usb_device_does_not_fill_the_scroll_area() {
        let backend = FakeBackend::new(BackendStatus::Ready {
            devices: vec![sample_device(ShareState::NotShared)],
            notice: None,
        });
        let usb = UsbPassthrough::spawn_with(backend, || {});
        wait_for(&usb, |s| !s.busy && matches!(s.status, BackendStatus::Ready { .. }));
        let ctx = eframe::egui::Context::default();
        let _ = crate::ui::test_frame(&ctx, Default::default(), |ui| {
            ui.set_width(280.0);
            let height = ui.scope(|ui| usb.show_sidebar(ui, false)).response.rect.height();
            assert!(height < 140.0, "heading and one device took {height} points");
        });
    }

    #[test]
    fn a_click_stays_on_its_device_when_the_one_above_is_unplugged() {
        use eframe::egui::{self, Event, PointerButton, RawInput};

        let kept = HostDevice { id: "1-3".into(), ..sample_device(ShareState::NotShared) };
        let ready = |devices| BackendStatus::Ready { devices, notice: None };
        let backend =
            FakeBackend::new(ready(vec![sample_device(ShareState::NotShared), kept.clone()]));
        let usb = UsbPassthrough::spawn_with(backend.clone(), || {});
        let shows = |count| {
            move |s: &Snapshot| {
                let devices = match &s.status {
                    BackendStatus::Ready { devices, .. } => devices.len(),
                    _ => 0,
                };
                !s.busy && devices == count
            }
        };
        wait_for(&usb, shows(2));

        let ctx = egui::Context::default();
        let frame = |events| {
            let input = RawInput { events, ..Default::default() };
            crate::ui::test_frame(&ctx, input, |ui| {
                ui.set_width(280.0);
                usb.show_sidebar(ui, false);
            })
        };
        // The list's scroll area takes a frame to find its size.
        let _ = frame(vec![]);
        let share = |shapes: &[egui::epaint::ClippedShape]| {
            let mut buttons = shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Share" => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            });
            (buttons.next(), buttons.next())
        };
        let (_, Some(pos)) = share(&frame(vec![]).shapes) else { panic!("two devices to share") };
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = frame(vec![Event::PointerMoved(pos), button(true)]);
        lock(&backend.inner).status = ready(vec![kept]);
        usb.refresh();
        wait_for(&usb, shows(1));
        let _ = frame(vec![]);
        let _ = frame(vec![button(false)]);
        let deadline = Instant::now() + Duration::from_secs(3);
        while lock(&backend.inner).actions.is_empty() {
            assert!(Instant::now() < deadline, "the click was lost");
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(lock(&backend.inner).actions, ["share:1-3"]);
    }

    #[test]
    fn unsupported_backend_publishes_unsupported_status() {
        let usb = UsbPassthrough::spawn_with(Arc::new(UnsupportedBackend), || {});
        let snap = wait_for(&usb, |s| !s.busy && s.status == BackendStatus::Unsupported);
        assert!(snap.attached.is_empty());
        assert!(snap.feedback.is_none());
    }

    #[test]
    fn share_cancel_shows_quiet_note_and_share_then_unshare_updates_state() {
        let backend = FakeBackend::new(BackendStatus::Ready {
            devices: vec![sample_device(ShareState::NotShared)],
            notice: Some(SecurityNotice {
                message: "LAN open".into(),
                action_label: "Restrict to this PC".into(),
            }),
        });
        lock(&backend.inner).share_outcome =
            ActionOutcome::Cancelled("Not shared (permission prompt cancelled).".into());

        let usb = UsbPassthrough::spawn_with(backend.clone(), || {});
        wait_for(&usb, |s| {
            !s.busy
                && matches!(&s.status, BackendStatus::Ready { devices, .. } if devices.len() == 1)
        });

        // Declined permission prompt surfaces a quiet note, never a red error.
        usb.share("1-2");
        let snap = wait_for(&usb, |s| !s.busy && s.feedback.is_some());
        assert_eq!(
            snap.feedback,
            Some(Feedback::Note("Not shared (permission prompt cancelled).".into()))
        );

        // Approving Share flips the device to Shared and clears the note.
        lock(&backend.inner).share_outcome = ActionOutcome::Done;
        usb.share("1-2");
        let snap = wait_for(&usb, |s| {
            !s.busy
                && matches!(
                    &s.status,
                    BackendStatus::Ready { devices, .. }
                        if devices[0].share == ShareState::Shared { driver_replaced: false }
                )
        });
        assert!(snap.feedback.is_none());

        // Opt-in security notice action clears the notice only when clicked.
        usb.resolve_notice();
        wait_for(&usb, |s| {
            !s.busy && matches!(&s.status, BackendStatus::Ready { notice: None, .. })
        });

        // Stop sharing flips the device back to NotShared.
        usb.unshare("1-2");
        wait_for(&usb, |s| {
            !s.busy
                && matches!(
                    &s.status,
                    BackendStatus::Ready { devices, .. } if devices[0].share == ShareState::NotShared
                )
        });
    }

    #[test]
    fn install_transitions_setup_required_to_ready() {
        let backend = FakeBackend::new(BackendStatus::SetupRequired(SetupAction {
            message: "Host USB helper is missing.".into(),
            button_label: "Install helper".into(),
        }));
        let usb = UsbPassthrough::spawn_with(backend, || {});
        wait_for(&usb, |s| !s.busy && matches!(s.status, BackendStatus::SetupRequired(_)));

        usb.install();
        wait_for(&usb, |s| !s.busy && matches!(s.status, BackendStatus::Ready { .. }));
    }

    #[test]
    fn attach_hotplugs_via_qmp_and_machine_stop_detaches_cleanly() {
        let qmp_cmds = Arc::new(Mutex::new(Vec::new()));
        let (qmp_addr, qmp_thread) = spawn_fake_qmp(Arc::clone(&qmp_cmds));

        let dev = sample_device(ShareState::Shared { driver_replaced: false });
        let backend =
            FakeBackend::new(BackendStatus::Ready { devices: vec![dev.clone()], notice: None });

        let usb = UsbPassthrough::spawn_with(backend.clone(), || {});
        usb.set_target(Some(qmp_addr));
        usb.attach(&dev);

        wait_for(&usb, |s| !s.busy && s.attached.len() == 1);
        let stopped_flag = lock(&backend.inner).last_stopped.clone().unwrap();
        assert!(!stopped_flag.load(Ordering::SeqCst));

        // Clearing the target (machine stopped) must detach the endpoint and issue device_del.
        usb.set_target(None);
        wait_for(&usb, |s| s.attached.is_empty());
        assert!(stopped_flag.load(Ordering::SeqCst));

        drop(usb);
        qmp_thread.join().unwrap();

        let cmds = lock(&qmp_cmds);
        assert!(cmds.iter().any(|c| c.contains("chardev-add")));
        assert!(cmds.iter().any(|c| c.contains("device_add")));
        assert!(cmds.iter().any(|c| c.contains("device_del")));
    }
}
