//! Host physical USB device passthrough for the desktop app.
//!
//! Runs a single owned background thread that talks strictly to the platform-neutral
//! [`UsbBackend`] interface in `nac-usb`: listing host devices, running one-shot share/unshare,
//! setup, or opt-in notice actions, hot-plugging attached `usb-redir` endpoints onto the running
//! machine's `qemu-xhci` bus through QMP (`chardev-add` + `device_add`), watching attached
//! endpoints for status changes or physical unplugs, attaching an unplugged device again when it is
//! back, and detaching everything cleanly when the machine stops or the app closes. The UI thread
//! never blocks on subprocesses, TCP connections, or QMP calls.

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
    ActionOutcome, AttachedEndpoint, BackendStatus, BridgeStatus, CarPlay, DeviceSetup, HostDevice,
    ShareState, UsbBackend,
};

use crate::net::lock;

/// Maximum queued UI commands; prevents unbounded memory growth if a caller spams clicks.
const COMMAND_QUEUE_CAP: usize = 32;
/// How often the host USB device list is refreshed automatically while the USB sidebar section is
/// visible.
const REFRESH_INTERVAL: Duration = Duration::from_secs(3);
/// How often attached endpoints are checked for status transitions and physical unplugs.
const WATCH_TICK: Duration = Duration::from_millis(250);
/// How often the host's devices are looked through while an attached one is unplugged.
const RETURN_INTERVAL: Duration = Duration::from_secs(1);
/// How often in a row an unplugged device is attached again: the host may still be busy with it, or
/// it may leave each time.
const RETURN_ATTEMPTS: u32 = 5;
/// How long a device has to be in use for its next unplugging to be one by the user, after which the
/// attempts count anew.
const SETTLED: Duration = Duration::from_secs(10);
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

/// Where a running machine takes physical USB devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// QEMU's control protocol, which plugs the devices in.
    pub qmp: SocketAddr,
    /// What an iPhone needs besides for wired CarPlay, if the unit has an OTG port.
    pub carplay: Option<CarPlay>,
}

/// The user's attaching of a device: it lasts until the device is detached, also while the device is
/// unplugged and when it comes back at another port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AttachmentId(u64);

/// Summary of one device currently attached by this app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedSummary {
    pub id: AttachmentId,
    pub device: HostDevice,
    pub status: BridgeStatus,
}

impl AttachedSummary {
    /// Whether `listed`, from the host's list, is this device.
    fn is(&self, listed: &HostDevice) -> bool {
        match self.status {
            // Another device may be at its port now.
            BridgeStatus::Unplugged(_) => self.device.identity == listed.identity,
            _ => self.device.id == listed.id,
        }
    }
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
    SetUp(String),
    UndoSetup(String),
}

enum Command {
    Wake,
    Refresh,
    Action(BackendAction),
    Attach(HostDevice),
}

struct AttachedSlot {
    id: AttachmentId,
    qmp_id: String,
    device: HostDevice,
    endpoint: Box<dyn AttachedEndpoint>,
    /// Since when it has been in use without a break. It isn't while it is being connected, which can
    /// take long and fail each time.
    in_use_since: Option<Instant>,
    /// How often in a row it had to be attached again.
    attempts: u32,
}

/// A device the user attached that has been unplugged since: it goes back to the head unit when it
/// is plugged in again, unless the user detaches it before.
struct Unplugged {
    id: AttachmentId,
    device: HostDevice,
    reason: String,
    attempts: u32,
}

impl AttachedSlot {
    /// Follows the endpoint's status, as long as it hasn't ended.
    fn watch(&mut self) {
        match self.endpoint.status() {
            BridgeStatus::Attached => {
                self.in_use_since = self.in_use_since.or(Some(Instant::now()))
            }
            BridgeStatus::Connecting => self.in_use_since = None,
            BridgeStatus::Unplugged(_) | BridgeStatus::Detached(_) => {}
        }
    }

    /// How many attempts to count when it has ended: none if it was in use for long enough.
    fn attempts_left_behind(&self) -> u32 {
        let settled = self.in_use_since.is_some_and(|since| since.elapsed() >= SETTLED);
        if settled { 0 } else { self.attempts }
    }
}

impl Unplugged {
    /// The device, if the host has it again, ready to be attached.
    fn returned(&self, status: &BackendStatus) -> Option<HostDevice> {
        let mut devices = status.devices().iter();
        let found =
            devices.find(|found| found.identity == self.device.identity && found.can_attach);
        found.cloned()
    }
}

/// Manages physical USB passthrough on a dedicated worker thread. Dropping it sets `shutdown`,
/// immediately stops every attached endpoint so physical devices return to the host even if the
/// worker is waiting on an external prompt or command, and joins its thread.
pub struct UsbPassthrough {
    desired_target: Arc<Mutex<Option<Target>>>,
    sidebar_visible: Arc<AtomicBool>,
    slots: Arc<Mutex<Vec<AttachedSlot>>>,
    detachments: Arc<Mutex<Vec<AttachmentId>>>,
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
        let detachments = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let worker_ctx = WorkerContext {
            desired_target: Arc::clone(&desired_target),
            sidebar_visible: Arc::clone(&sidebar_visible),
            slots: Arc::clone(&slots),
            detachments: Arc::clone(&detachments),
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
                snap.status = BackendStatus::Error {
                    message: format!("worker thread unavailable: {err}"),
                    devices: Vec::new(),
                };
                None
            }
        };
        Self {
            desired_target,
            sidebar_visible,
            slots,
            detachments,
            tx: Some(tx),
            shutdown,
            snapshot,
            worker,
        }
    }

    /// Updates where the running machine takes devices. Stored unconditionally in shared state so
    /// clearing the target on machine stop can never be lost even if the command queue is full.
    pub fn set_target(&self, target: Option<Target>) {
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

    /// Requests carrying out the setup the device identified by `id` offers.
    pub fn set_up(&self, id: &str) {
        self.send(Command::Action(BackendAction::SetUp(id.to_owned())));
    }

    /// Requests undoing the setup of the device identified by `id`.
    pub fn undo_setup(&self, id: &str) {
        self.send(Command::Action(BackendAction::UndoSetup(id.to_owned())));
    }

    /// Requests attaching `device` to the running machine.
    pub fn attach(&self, device: &HostDevice) {
        self.send(Command::Attach(device.clone()));
    }

    /// Requests ending an attachment, wherever its device is by then. Kept in shared state so it
    /// can't be lost even if the command queue is full.
    pub fn detach(&self, id: AttachmentId) {
        lock(&self.detachments).push(id);
        self.send(Command::Wake);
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
    unplugged: Vec<Unplugged>,
    target: Option<Target>,
    /// The number of the next attachment, and of the next device in QEMU.
    next_id: u64,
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
        backend.recover();
        let status = backend.list(shutdown);
        Self {
            backend,
            slots,
            unplugged: Vec::new(),
            target: None,
            next_id: 1,
            status,
            published_attached: Vec::new(),
            feedback: None,
            last_refresh: Instant::now(),
        }
    }

    fn qmp(&self) -> Option<SocketAddr> {
        self.target.as_ref().map(|target| target.qmp)
    }

    fn has_slots(&self) -> bool {
        !lock(&self.slots).is_empty()
    }

    fn attached_summaries(&self) -> Vec<AttachedSummary> {
        let slots = lock(&self.slots);
        let attached = slots.iter().map(|slot| AttachedSummary {
            id: slot.id,
            device: slot.device.clone(),
            status: slot.endpoint.status(),
        });
        let unplugged = self.unplugged.iter().map(|unplugged| AttachedSummary {
            id: unplugged.id,
            device: unplugged.device.clone(),
            status: BridgeStatus::Unplugged(unplugged.reason.clone()),
        });
        attached.chain(unplugged).collect()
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
        self.status == BackendStatus::Unsupported
    }

    fn next_timeout(&self, sidebar_visible: bool) -> Option<Duration> {
        if self.has_slots() {
            Some(WATCH_TICK)
        } else if !self.unplugged.is_empty() {
            Some(RETURN_INTERVAL.saturating_sub(self.last_refresh.elapsed()))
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

    fn sync_target(&mut self, desired: Option<Target>, shutdown: &AtomicBool) -> bool {
        if self.target == desired {
            return false;
        }
        let had_slots = self.has_slots();
        self.detach_all(true, shutdown);
        self.unplugged.clear();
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
        let qmp_addr = if notify_qmp { self.qmp() } else { None };
        let slots = std::mem::take(&mut *lock(&self.slots));
        for slot in slots {
            detach_slot(slot, qmp_addr, shutdown);
        }
    }

    /// Returns whether `action` is still applicable against the latest refreshed backend status,
    /// preventing duplicate UAC or installer prompts if the user double-clicks before `busy` draws.
    fn action_is_redundant(&self, action: &BackendAction) -> bool {
        match (&self.status, action) {
            (status, BackendAction::Share(id)) => status
                .devices()
                .iter()
                .find(|d| d.id == *id)
                .is_some_and(|d| d.share != ShareState::NotShared),
            (status, BackendAction::Unshare(id)) => status
                .devices()
                .iter()
                .find(|d| d.id == *id)
                .is_some_and(|d| !matches!(d.share, ShareState::Shared { .. })),
            (status, BackendAction::SetUp(id)) => !status
                .devices()
                .iter()
                .any(|d| d.id == *id && matches!(d.setup, Some(DeviceSetup::Offered(_)))),
            (status, BackendAction::UndoSetup(id)) => !status
                .devices()
                .iter()
                .any(|d| d.id == *id && matches!(d.setup, Some(DeviceSetup::Done(_)))),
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
            BackendAction::SetUp(id) => self.backend.set_up(&id, shutdown),
            BackendAction::UndoSetup(id) => self.backend.undo_setup(&id, shutdown),
        };
        match outcome {
            ActionOutcome::Done => {
                self.feedback = None;
                self.refresh(shutdown);
            }
            ActionOutcome::DoneWithNote(message) => {
                self.feedback = Some(Feedback::Note(message));
                self.refresh(shutdown);
            }
            ActionOutcome::Cancelled(message) => {
                self.feedback = Some(Feedback::Note(message));
            }
            ActionOutcome::Failed(message) => {
                self.feedback = Some(Feedback::Error(message));
                self.refresh(shutdown);
            }
        }
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Attaches `device` for the user, in place of waiting for it.
    fn attach_new(&mut self, device: HostDevice, shutdown: &AtomicBool) {
        self.unplugged.retain(|unplugged| unplugged.device.identity != device.identity);
        let id = AttachmentId(self.next_id());
        self.attach(id, device, 0, shutdown);
    }

    /// Attaches `device`, for the `attempts`th time in a row again; if that fails, the feedback says
    /// why. Returns whether it is attached.
    fn attach(
        &mut self,
        id: AttachmentId,
        device: HostDevice,
        attempts: u32,
        shutdown: &AtomicBool,
    ) -> bool {
        let Some(Target { qmp: qmp_addr, carplay }) = self.target.clone() else {
            self.feedback =
                Some(Feedback::Error("Start the head unit before attaching a USB device.".into()));
            return false;
        };
        if lock(&self.slots).iter().any(|s| s.device.id == device.id) {
            return true;
        }
        self.feedback = None;
        let endpoint = match self.backend.attach(&device.id, carplay.as_ref(), shutdown) {
            Ok(endpoint) => endpoint,
            Err(err) => {
                log::warn!("usb: attach {} failed: {err}", device.id);
                self.feedback = Some(Feedback::Error(format!(
                    "Could not attach {} [{}]: {err}",
                    device.description, device.id
                )));
                return false;
            }
        };
        let qmp_id = format!("nac-usb-{}", self.next_id());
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
            return false;
        }
        log::info!(
            "usb: attached {} ({}) [{}] as {qmp_id}",
            device.description,
            device.vid_pid(),
            device.id
        );
        let in_use_since = None;
        let slot = AttachedSlot { id, qmp_id, device, endpoint, in_use_since, attempts };
        lock(&self.slots).push(slot);
        self.refresh(shutdown);
        true
    }

    /// Ends an attachment: detaches the device, or stops waiting for one that is unplugged.
    fn detach(&mut self, id: AttachmentId, shutdown: &AtomicBool) {
        let waiting = self.unplugged.len();
        self.unplugged.retain(|unplugged| unplugged.id != id);
        if self.unplugged.len() < waiting {
            self.feedback = None;
            return;
        }
        let slot = {
            let mut slots = lock(&self.slots);
            let Some(pos) = slots.iter().position(|slot| slot.id == id) else { return };
            slots.remove(pos)
        };
        detach_slot(slot, self.qmp(), shutdown);
        self.feedback = None;
        self.refresh(shutdown);
    }

    /// Removes any slot whose endpoint ended on its own, cleans up its QEMU device, and reports
    /// whether any attached status changed (`Connecting -> Attached`). A device that was unplugged
    /// is waited for.
    fn watch_slots(&mut self, shutdown: &AtomicBool) -> bool {
        lock(&self.slots).iter_mut().for_each(AttachedSlot::watch);
        let ended: Vec<_> = lock(&self.slots)
            .extract_if(.., |slot| has_ended(&slot.endpoint.status()))
            .map(|slot| {
                let status = slot.endpoint.status();
                (slot, status)
            })
            .collect();
        if ended.is_empty() {
            return self.attached_summaries() != self.published_attached;
        }
        for (slot, status) in ended {
            let (id, device) = (slot.id, slot.device.clone());
            let attempts = slot.attempts_left_behind();
            log::info!("usb: {} [{}] ended: {status:?}", device.description, device.id);
            detach_slot(slot, self.qmp(), shutdown);
            self.feedback = Some(match status {
                BridgeStatus::Unplugged(reason) => {
                    let note = format!(
                        "{} is unplugged. It goes back to the head unit when it is plugged in \
                         again.",
                        device.description
                    );
                    self.unplugged.push(Unplugged { id, device, reason, attempts });
                    Feedback::Note(note)
                }
                BridgeStatus::Detached(reason) => {
                    Feedback::Error(format!("{} detached ({reason}).", device.description))
                }
                BridgeStatus::Connecting | BridgeStatus::Attached => unreachable!("it ended"),
            });
        }
        self.refresh(shutdown);
        true
    }

    /// Attaches the unplugged devices that are back; one that can't be, or leaves each time, is given
    /// up in the end. Returns whether anything changed.
    fn reattach_returned(&mut self, shutdown: &AtomicBool) -> bool {
        if self.unplugged.is_empty() || self.last_refresh.elapsed() < RETURN_INTERVAL {
            return false;
        }
        self.refresh(shutdown);
        let mut changed = false;
        for mut unplugged in std::mem::take(&mut self.unplugged) {
            let Some(device) = unplugged.returned(&self.status) else {
                self.unplugged.push(unplugged);
                continue;
            };
            changed = true;
            if unplugged.attempts >= RETURN_ATTEMPTS {
                log::warn!("usb: {} [{}] doesn't stay attached", device.description, device.id);
                self.feedback = Some(Feedback::Error(format!(
                    "{} leaves the head unit each time it is attached.",
                    device.description
                )));
                continue;
            }
            unplugged.attempts += 1;
            if !self.attach(unplugged.id, device, unplugged.attempts, shutdown)
                && unplugged.attempts < RETURN_ATTEMPTS
            {
                self.feedback = None;
                self.unplugged.push(unplugged);
            }
        }
        changed
    }
}

fn has_ended(status: &BridgeStatus) -> bool {
    matches!(status, BridgeStatus::Unplugged(_) | BridgeStatus::Detached(_))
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
    desired_target: Arc<Mutex<Option<Target>>>,
    sidebar_visible: Arc<AtomicBool>,
    slots: Arc<Mutex<Vec<AttachedSlot>>>,
    detachments: Arc<Mutex<Vec<AttachmentId>>>,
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

        let desired = lock(&ctx.desired_target).clone();
        let target_changed = state.sync_target(desired, &ctx.shutdown);
        let detachments = std::mem::take(&mut *lock(&ctx.detachments));
        if !detachments.is_empty() {
            state.publish(&ctx.snapshot, true, &wake);
            for id in detachments {
                state.detach(id, &ctx.shutdown);
            }
            state.publish(&ctx.snapshot, false, &wake);
        }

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
                state.attach_new(device, &ctx.shutdown);
                state.publish(&ctx.snapshot, false, &wake);
            }
            Ok(Command::Wake) | Err(RecvTimeoutError::Timeout) => {
                let mut changed = target_changed;
                if state.has_slots() && state.watch_slots(&ctx.shutdown) {
                    changed = true;
                }
                if state.reattach_returned(&ctx.shutdown) {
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
    use nac_usb::{DeviceIdentity, SecurityNotice, SetupAction, UnsupportedBackend};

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
        last_status: Option<Arc<Mutex<BridgeStatus>>>,
        /// The devices leave as soon as they are attached.
        leave_at_once: bool,
        recovered: bool,
        /// Whether each attach came with what CarPlay needs.
        carplay: Vec<bool>,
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
                    last_status: None,
                    leave_at_once: false,
                    recovered: false,
                    carplay: Vec::new(),
                    actions: Vec::new(),
                }),
            })
        }
    }

    fn action(message: &str, button_label: &str) -> SetupAction {
        SetupAction { message: message.into(), button_label: button_label.into() }
    }

    impl FakeBackend {
        fn change_setup(
            &self,
            name: &str,
            id: &str,
            setup: fn(SetupAction) -> DeviceSetup,
        ) -> ActionOutcome {
            let mut inner = lock(&self.inner);
            inner.actions.push(format!("{name}:{id}"));
            let (BackendStatus::Ready { devices, .. }
            | BackendStatus::SetupRequired { devices, .. }
            | BackendStatus::Error { devices, .. }) = &mut inner.status
            else {
                return ActionOutcome::Failed("no devices".into());
            };
            let device = devices.iter_mut().find(|d| d.id == id).unwrap();
            device.setup = Some(setup(action("What changes.", "Change it")));
            ActionOutcome::DoneWithNote("Plug it in again.".into())
        }
    }

    impl UsbBackend for FakeBackend {
        fn list(&self, _shutdown: &AtomicBool) -> BackendStatus {
            let inner = lock(&self.inner);
            assert!(inner.recovered, "what a crash has left comes first");
            inner.status.clone()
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
                dev.can_attach = true;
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
                dev.can_attach = false;
            }
            outcome
        }

        fn attach(
            &self,
            id: &str,
            carplay: Option<&CarPlay>,
            _shutdown: &AtomicBool,
        ) -> Result<Box<dyn AttachedEndpoint>, String> {
            let mut inner = lock(&self.inner);
            inner.actions.push(format!("attach:{id}"));
            inner.carplay.push(carplay.is_some());
            let stopped = Arc::new(AtomicBool::new(false));
            inner.last_stopped = Some(Arc::clone(&stopped));
            let status = if inner.leave_at_once {
                BridgeStatus::Unplugged("device unplugged".into())
            } else {
                BridgeStatus::Attached
            };
            let status = Arc::new(Mutex::new(status));
            inner.last_status = Some(Arc::clone(&status));
            Ok(Box::new(FakeEndpoint {
                listen_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 42424)),
                status,
                stopped,
            }))
        }

        fn set_up(&self, id: &str, _shutdown: &AtomicBool) -> ActionOutcome {
            self.change_setup("set_up", id, DeviceSetup::Done)
        }

        fn undo_setup(&self, id: &str, _shutdown: &AtomicBool) -> ActionOutcome {
            self.change_setup("undo_setup", id, DeviceSetup::Offered)
        }

        fn recover(&self) {
            lock(&self.inner).recovered = true;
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

    /// Serves QMP for `sessions` connections.
    fn spawn_fake_qmp(
        sessions: usize,
        commands: Arc<Mutex<Vec<String>>>,
    ) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for _ in 0..sessions {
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
        wait_long_for(usb, Duration::from_secs(3), predicate)
    }

    fn wait_long_for(
        usb: &UsbPassthrough,
        limit: Duration,
        predicate: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        let deadline = Instant::now() + limit;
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
            identity: DeviceIdentity::new("the example"),
            vendor_id: 0x1209,
            product_id: 0x0001,
            description: "Example Flash Drive".into(),
            can_attach: matches!(share, ShareState::Shared { .. }),
            share,
            setup: None,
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

        let kept = HostDevice {
            id: "1-3".into(),
            identity: DeviceIdentity::new("another"),
            ..sample_device(ShareState::NotShared)
        };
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
        let backend = FakeBackend::new(BackendStatus::SetupRequired {
            action: action("Host USB helper is missing.", "Install helper"),
            devices: Vec::new(),
        });
        let usb = UsbPassthrough::spawn_with(backend, || {});
        wait_for(&usb, |s| !s.busy && matches!(s.status, BackendStatus::SetupRequired { .. }));

        usb.install();
        wait_for(&usb, |s| !s.busy && matches!(s.status, BackendStatus::Ready { .. }));
    }

    #[test]
    fn attach_hotplugs_via_qmp_and_machine_stop_detaches_cleanly() {
        let qmp_cmds = Arc::new(Mutex::new(Vec::new()));
        let (qmp_addr, qmp_thread) = spawn_fake_qmp(2, Arc::clone(&qmp_cmds));

        let dev = sample_device(ShareState::Shared { driver_replaced: false });
        let backend =
            FakeBackend::new(BackendStatus::Ready { devices: vec![dev.clone()], notice: None });

        let usb = UsbPassthrough::spawn_with(backend.clone(), || {});
        usb.set_target(Some(Target { qmp: qmp_addr, carplay: None }));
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

    /// Attaches the sample device to a machine, and pulls it out.
    fn attach_and_unplug(backend: &Arc<FakeBackend>, qmp: SocketAddr) -> UsbPassthrough {
        let usb = UsbPassthrough::spawn_with(backend.clone(), || {});
        usb.set_target(Some(Target { qmp, carplay: None }));
        usb.attach(&sample_device(ShareState::Shared { driver_replaced: false }));
        wait_for(&usb, |s| !s.busy && s.attached.len() == 1);
        let status = {
            let mut inner = lock(&backend.inner);
            inner.status = BackendStatus::Ready { devices: Vec::new(), notice: None };
            inner.last_status.clone().unwrap()
        };
        *lock(&status) = BridgeStatus::Unplugged("device unplugged".into());
        let is_unplugged = |s: &AttachedSummary| matches!(s.status, BridgeStatus::Unplugged(_));
        let snap = wait_for(&usb, |s| s.attached.iter().any(is_unplugged));
        assert!(matches!(snap.feedback, Some(Feedback::Note(_))));
        usb
    }

    #[test]
    fn an_unplugged_device_goes_back_to_the_unit_when_it_is_plugged_in_again() {
        let dev = sample_device(ShareState::Shared { driver_replaced: false });
        let ready = BackendStatus::Ready { devices: vec![dev], notice: None };
        let backend = FakeBackend::new(ready.clone());
        // Attached, detached and attached again.
        let (qmp, qmp_thread) = spawn_fake_qmp(3, Arc::default());
        let usb = attach_and_unplug(&backend, qmp);
        // Also while nobody looks at the sidebar.
        usb.set_sidebar_visible(false);

        lock(&backend.inner).status = ready;
        let snap = wait_for(&usb, |s| {
            !s.busy && s.attached.iter().any(|a| a.status == BridgeStatus::Attached)
        });
        assert_eq!(snap.attached.len(), 1);
        assert_eq!(snap.feedback, None);
        assert_eq!(lock(&backend.inner).actions, ["attach:1-2", "attach:1-2"]);
        drop(usb);
        qmp_thread.join().unwrap();
    }

    #[test]
    fn detach_ends_the_wait_for_an_unplugged_device() {
        let dev = sample_device(ShareState::Shared { driver_replaced: false });
        let ready = BackendStatus::Ready { devices: vec![dev], notice: None };
        let backend = FakeBackend::new(ready.clone());
        let (qmp, qmp_thread) = spawn_fake_qmp(2, Arc::default());
        let usb = attach_and_unplug(&backend, qmp);

        usb.detach(usb.snapshot().attached[0].id);
        wait_for(&usb, |s| s.attached.is_empty());
        lock(&backend.inner).status = ready;
        // Longer than a device that is waited for takes to be attached.
        thread::sleep(RETURN_INTERVAL + Duration::from_millis(500));
        assert!(usb.snapshot().attached.is_empty());
        assert_eq!(lock(&backend.inner).actions, ["attach:1-2"]);
        drop(usb);
        qmp_thread.join().unwrap();
    }

    /// The shared sample device, or one like it, at the port `id`.
    fn shared_at(id: &str, identity: &str) -> HostDevice {
        HostDevice {
            id: id.into(),
            identity: DeviceIdentity::new(identity),
            ..sample_device(ShareState::Shared { driver_replaced: false })
        }
    }

    #[test]
    fn detach_reaches_a_device_that_came_back_at_another_port() {
        let ready = |devices| BackendStatus::Ready { devices, notice: None };
        let backend = FakeBackend::new(ready(vec![shared_at("1-2", "the example")]));
        // Attached, detached, attached again and detached.
        let (qmp, qmp_thread) = spawn_fake_qmp(4, Arc::default());
        let usb = attach_and_unplug(&backend, qmp);
        let attachment = usb.snapshot().attached[0].id;

        // Its twin is at the old port now.
        lock(&backend.inner).status =
            ready(vec![shared_at("1-2", "its twin"), shared_at("1-3", "the example")]);
        let snap = wait_for(&usb, |s| {
            !s.busy && s.attached.iter().any(|a| a.status == BridgeStatus::Attached)
        });
        assert_eq!((snap.attached[0].id, &*snap.attached[0].device.id), (attachment, "1-3"));

        usb.detach(attachment);
        wait_for(&usb, |s| s.attached.is_empty());
        assert_eq!(lock(&backend.inner).actions, ["attach:1-2", "attach:1-3"]);
        drop(usb);
        qmp_thread.join().unwrap();
    }

    #[test]
    fn detach_isnt_lost_when_the_command_queue_is_full() {
        let backend = FakeBackend::new(BackendStatus::Ready { devices: vec![], notice: None });
        let mut usb = UsbPassthrough::spawn_with(backend, || {});
        wait_for(&usb, |s| !s.busy);
        // A queue nobody empties.
        let (tx, _rx) = mpsc::sync_channel(0);
        let worker_tx = usb.tx.replace(tx);
        usb.detach(AttachmentId(7));
        assert_eq!(*lock(&usb.detachments), [AttachmentId(7)]);
        usb.tx = worker_tx;
    }

    #[test]
    fn a_device_that_leaves_after_each_attach_is_given_up() {
        let device = shared_at("1-2", "the example");
        let ready = BackendStatus::Ready { devices: vec![device.clone()], notice: None };
        let backend = FakeBackend::new(ready);
        lock(&backend.inner).leave_at_once = true;
        let attaches = 1 + RETURN_ATTEMPTS as usize;
        let (qmp, qmp_thread) = spawn_fake_qmp(2 * attaches, Arc::default());
        let usb = UsbPassthrough::spawn_with(backend.clone(), || {});
        usb.set_target(Some(Target { qmp, carplay: None }));
        usb.attach(&device);

        let snap = wait_long_for(&usb, Duration::from_secs(30), |s| {
            !s.busy && matches!(s.feedback, Some(Feedback::Error(_)))
        });
        assert!(snap.attached.is_empty());
        thread::sleep(RETURN_INTERVAL + Duration::from_millis(500));
        assert_eq!(lock(&backend.inner).actions.len(), attaches);
        drop(usb);
        qmp_thread.join().unwrap();
    }

    #[test]
    fn the_backend_gets_what_carplay_needs_from_a_unit_that_asks_for_it() {
        for asks in [false, true] {
            let device = shared_at("1-2", "the example");
            let ready = BackendStatus::Ready { devices: vec![device.clone()], notice: None };
            let backend = FakeBackend::new(ready);
            let (qmp, qmp_thread) = spawn_fake_qmp(1, Arc::default());
            let usb = UsbPassthrough::spawn_with(backend.clone(), || {});
            let carplay = CarPlay { gadget: qmp, pairings: "pairings".into() };
            usb.set_target(Some(Target { qmp, carplay: asks.then_some(carplay) }));
            usb.attach(&device);
            wait_for(&usb, |s| !s.busy && s.attached.len() == 1);
            assert_eq!(lock(&backend.inner).carplay, [asks]);
            drop(usb);
            qmp_thread.join().unwrap();
        }
    }

    #[test]
    fn a_devices_setup_and_its_undoing_run_once_a_click_and_leave_their_note() {
        let device = HostDevice {
            setup: Some(DeviceSetup::Offered(action("What changes.", "Change it"))),
            ..sample_device(ShareState::NotShared)
        };
        // Also while the backend itself isn't installed.
        let backend = FakeBackend::new(BackendStatus::SetupRequired {
            action: action("Host USB helper is missing.", "Install helper"),
            devices: vec![device],
        });
        let usb = UsbPassthrough::spawn_with(backend.clone(), || {});
        let is_done = |s: &Snapshot| {
            matches!(s.status.devices(), [HostDevice { setup: Some(DeviceSetup::Done(_)), .. }])
        };
        wait_for(&usb, |s| !s.busy);
        usb.undo_setup("1-2");
        usb.set_up("1-2");
        usb.set_up("1-2");
        let snap = wait_for(&usb, |s| !s.busy && is_done(s));
        assert_eq!(snap.feedback, Some(Feedback::Note("Plug it in again.".into())));
        usb.undo_setup("1-2");
        wait_for(&usb, |s| !s.busy && !is_done(s));
        assert_eq!(lock(&backend.inner).actions, ["set_up:1-2", "undo_setup:1-2"]);
    }

    #[test]
    fn a_devices_row_says_what_its_setup_changes_and_has_the_buttons_that_apply() {
        use eframe::egui;

        let action = |label| action("What changes.", label);
        let missing = || action("Install helper");
        let offered = || DeviceSetup::Offered(action("Change it"));
        let done = || DeviceSetup::Done(action("Change it"));
        let ready = |devices| BackendStatus::Ready { devices, notice: None };
        let failed = |devices| BackendStatus::Error { message: "It failed.".into(), devices };
        let shown =
            |share, can_attach, setup, status: &dyn Fn(Vec<HostDevice>) -> BackendStatus| {
                let device = HostDevice { can_attach, setup: Some(setup), ..sample_device(share) };
                let backend = FakeBackend::new(status(vec![device]));
                let usb = UsbPassthrough::spawn_with(backend, || {});
                wait_for(&usb, |s| !s.busy);
                let ctx = egui::Context::default();
                let frame = || {
                    crate::ui::test_frame(&ctx, Default::default(), |ui| {
                        ui.set_width(280.0);
                        usb.show_sidebar(ui, true);
                    })
                };
                // The list's scroll area takes a frame to find its size.
                let _ = frame();
                let texts = frame().shapes.into_iter().filter_map(|s| match s.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                });
                let texts: Vec<_> = texts.collect();
                assert!(texts.iter().any(|text| text == "What changes."), "{texts:?}");
                let buttons = ["Change it", "Attach", "Share", "Stop sharing"];
                buttons.map(|button| texts.iter().any(|text| text == button))
            };
        let required = |devices| BackendStatus::SetupRequired { action: missing(), devices };
        let shared = || ShareState::Shared { driver_replaced: false };
        let (not_shared, no_sharing) = (ShareState::NotShared, ShareState::NotApplicable);
        assert_eq!(shown(not_shared, false, offered(), &ready), [true, false, true, false]);
        assert_eq!(shown(shared(), true, offered(), &ready), [true, true, false, true]);
        assert_eq!(shown(shared(), true, done(), &ready), [true, true, false, true]);
        // What does without the backend's service is there without it, and when it fails.
        let statuses: [&dyn Fn(Vec<HostDevice>) -> BackendStatus; 3] = [&ready, &required, &failed];
        for status in statuses {
            let buttons = shown(no_sharing.clone(), true, done(), status);
            assert_eq!(buttons, [true, true, false, false]);
            let buttons = shown(no_sharing.clone(), false, offered(), status);
            assert_eq!(buttons, [true, false, false, false]);
        }
    }

    #[test]
    fn only_time_in_use_makes_an_unplugging_the_users() {
        let status = Arc::new(Mutex::new(BridgeStatus::Attached));
        let mut slot = AttachedSlot {
            id: AttachmentId(1),
            qmp_id: String::new(),
            device: shared_at("1-2", "the example"),
            endpoint: Box::new(FakeEndpoint {
                listen_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 42424)),
                status: Arc::clone(&status),
                stopped: Arc::default(),
            }),
            in_use_since: Instant::now().checked_sub(SETTLED),
            attempts: 3,
        };
        slot.watch();
        assert_eq!(slot.attempts_left_behind(), 0);
        // An iPhone on its way to CarPlay, however long that takes.
        *lock(&status) = BridgeStatus::Connecting;
        slot.watch();
        assert_eq!(slot.attempts_left_behind(), 3);
        *lock(&status) = BridgeStatus::Attached;
        slot.watch();
        *lock(&status) = BridgeStatus::Unplugged("gone".into());
        slot.watch();
        assert_eq!(slot.attempts_left_behind(), 3);
    }

    #[test]
    fn a_device_is_known_at_another_port_but_not_taken_for_its_twin() {
        let ready = |devices| BackendStatus::Ready { devices, notice: None };
        let unplugged = Unplugged {
            id: AttachmentId(1),
            device: shared_at("1-2", "the example"),
            reason: String::new(),
            attempts: 0,
        };
        let returned = |devices| unplugged.returned(&ready(devices)).map(|device| device.id);
        let twin = |id| shared_at(id, "its twin");
        assert_eq!(returned(vec![twin("1-2"), twin("1-7")]), None);
        let moved = shared_at("1-3", "the example");
        assert_eq!(returned(vec![twin("1-2"), moved.clone()]).as_deref(), Some("1-3"));
        let busy = HostDevice { can_attach: false, ..moved };
        assert_eq!(returned(vec![busy]), None);
    }
}
