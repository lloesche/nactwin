//! The way from dropped files to a running head unit: recognise the files, prepare the boot
//! image, start the machine. Slow work runs on worker threads; the UI calls [`Session::poll`]
//! every frame and renders [`Session::phase`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::error_chain;
use crate::firmware::{BootImage, Firmware, FirmwareError, MediaFile, MediaSet, Progress};
use crate::machine::{Endpoints, Launcher, Machine, MachineError, MachineState};

/// Where the session stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// Waiting for files (or for the user to boot what is there).
    Collecting,
    Preparing(Progress),
    /// Starting the emulator.
    Launching,
    Running {
        endpoints: Endpoints,
        version: Option<String>,
    },
    /// The power was switched off: the head unit shuts down, as in the car, then the machine
    /// stops.
    SwitchingOff {
        endpoints: Endpoints,
        version: Option<String>,
    },
    /// The machine ended; files stay loaded for another boot.
    Stopped {
        reason: String,
    },
    Failed {
        error: String,
    },
}

impl Phase {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Phase::Preparing(_)
                | Phase::Launching
                | Phase::Running { .. }
                | Phase::SwitchingOff { .. }
        )
    }

    /// Where to reach the machine, while there is one.
    pub fn endpoints(&self) -> Option<&Endpoints> {
        match self {
            Phase::Running { endpoints, .. } | Phase::SwitchingOff { endpoints, .. } => {
                Some(endpoints)
            }
            _ => None,
        }
    }
}

/// Something worth telling the user about a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub is_error: bool,
}

enum WorkerMessage {
    Inspected(Result<MediaFile, FirmwareError>),
    /// News from the boot run (there is at most one: see [`Session::run_in_flight`]).
    Run(RunEvent),
}

enum RunEvent {
    Progress(Progress),
    Prepared(Result<BootImage, FirmwareError>),
    Launched(Result<(Box<dyn Machine>, Option<String>), MachineError>),
    /// The run's worker has ended, however it ended: always its last message.
    Finished,
}

/// How long a dropped session waits for a boot run's worker to end, so that a machine it is
/// still starting is stopped rather than left running.
const WIND_DOWN_TIMEOUT: Duration = Duration::from_secs(30);

type Notify = Arc<dyn Fn() + Send + Sync>;

pub struct Session {
    firmware: Arc<dyn Firmware>,
    launcher: Arc<dyn Launcher>,
    cache_root: PathBuf,
    notify: Notify,
    media: MediaSet,
    phase: Phase,
    notices: Vec<Notice>,
    tx: mpsc::Sender<WorkerMessage>,
    rx: mpsc::Receiver<WorkerMessage>,
    /// Files being inspected.
    inspecting: usize,
    /// Set to cancel the boot run; its news is then ignored.
    cancel: Arc<AtomicBool>,
    /// A boot run's worker is still going, possibly cancelled and winding down: cleared when
    /// its [`RunEvent::Finished`] is taken in, after everything it sent before. No new run
    /// starts before then: both would work in the same cache directory, and a machine the old
    /// run still launches would be missed.
    run_in_flight: bool,
    machine: Option<Box<dyn Machine>>,
    /// Machines told to stop that haven't yet; dropping one waits for it.
    stopping: Vec<Box<dyn Machine>>,
    /// The ignition: whether the head unit has power.
    powered: bool,
    /// Power came on and no boot has started since: the next chance to boot takes it (a
    /// machine switched off just before may still be stopping, the firmware still be read).
    boot_due: bool,
}

impl Session {
    /// `cache_root` holds one directory per firmware; `notify` is called from worker threads
    /// when there is news (e.g. to request a repaint).
    pub fn new(
        firmware: Arc<dyn Firmware>,
        launcher: Arc<dyn Launcher>,
        cache_root: PathBuf,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        Session {
            firmware,
            launcher,
            cache_root,
            notify: Arc::new(notify),
            media: MediaSet::default(),
            phase: Phase::Collecting,
            notices: Vec::new(),
            tx,
            rx,
            inspecting: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            run_in_flight: false,
            machine: None,
            stopping: Vec::new(),
            powered: false,
            boot_due: false,
        }
    }

    /// Switches the head unit's power, as the car's ignition does: on, it boots the firmware
    /// (as soon as there is one and nothing else is in the way, once per switching on); off,
    /// it shuts the unit down: a running firmware first shuts itself down (see
    /// [`Machine::switch_off`]), anything earlier is cancelled.
    pub fn set_power(&mut self, on: bool) {
        if on == self.powered {
            return;
        }
        self.powered = on;
        self.boot_due = on;
        if !on {
            self.switch_off();
        }
    }

    pub fn is_powered(&self) -> bool {
        self.powered
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn media(&self) -> &MediaSet {
        &self.media
    }

    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// Tells the user about a problem outside the session's own work, e.g. at start-up.
    pub fn report_error(&mut self, text: impl Into<String>) {
        self.notice(text.into(), true);
    }

    /// Files are still being recognised.
    pub fn is_inspecting(&self) -> bool {
        self.inspecting > 0
    }

    pub fn can_boot(&self) -> bool {
        self.media.is_bootable()
            && !self.phase.is_busy()
            && !self.is_inspecting()
            && !self.run_in_flight
            // A stopping machine still holds its ports and NAND image.
            && self.stopping.is_empty()
    }

    /// Recognises dropped files in the background. Nothing boots until [`boot`](Self::boot).
    pub fn add_files(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            self.inspecting += 1;
            let firmware = Arc::clone(&self.firmware);
            let tx = self.tx.clone();
            let notify = Arc::clone(&self.notify);
            spawn_worker("inspect", move || {
                let _ = tx.send(WorkerMessage::Inspected(firmware.inspect(&path)));
                notify();
            });
        }
    }

    /// Prepares the boot image and starts the machine.
    fn boot(&mut self) {
        if !self.can_boot() {
            return;
        }
        let Some(cache_name) = self.media.cache_name() else { return };
        let cache_dir = self.cache_root.join("firmware").join(cache_name);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.phase = Phase::Preparing(Progress { stage: "Starting".into(), fraction: 0.0 });

        let (firmware, launcher) = (Arc::clone(&self.firmware), Arc::clone(&self.launcher));
        let (media, cancel) = (self.media.clone(), Arc::clone(&self.cancel));
        let (tx, notify) = (self.tx.clone(), Arc::clone(&self.notify));
        self.run_in_flight = true;
        let finished = Finished { tx: tx.clone(), notify: Arc::clone(&notify) };
        spawn_worker("prepare", move || {
            let _finished = finished;
            let report = |event| {
                let _ = tx.send(WorkerMessage::Run(event));
                notify();
            };
            let mut progress = |p| report(RunEvent::Progress(p));
            let prepared = firmware.prepare(&media, &cache_dir, &mut progress, &cancel);
            let image = match prepared {
                Ok(image) => image,
                Err(error) => return report(RunEvent::Prepared(Err(error))),
            };
            report(RunEvent::Prepared(Ok(image.clone())));
            if !cancel.load(Ordering::SeqCst) {
                let launched = launcher.launch(&image).map(|machine| (machine, image.version));
                report(RunEvent::Launched(launched));
            }
        });
    }

    /// The running machine's telematics box, where the car has one.
    pub fn telematics_box(&self) -> Option<nac_atb::Control> {
        self.machine.as_ref()?.telematics_box()
    }

    /// The running machine's console connection made before its guest started (see
    /// [`Machine::take_console`]), once.
    pub fn take_console(&mut self) -> Option<std::net::TcpStream> {
        self.machine.as_mut()?.take_console()
    }

    /// Has a running machine's firmware shut down before it stops; stops anything else.
    fn switch_off(&mut self) {
        match (&mut self.machine, &self.phase) {
            (Some(machine), Phase::Running { endpoints, version }) => {
                machine.switch_off();
                let (endpoints, version) = (endpoints.clone(), version.clone());
                self.phase = Phase::SwitchingOff { endpoints, version };
            }
            _ => self.stop("switched off"),
        }
    }

    /// Cancels preparation or starts stopping the machine; returns at once.
    fn stop(&mut self, reason: &str) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(machine) = self.machine.take() {
            self.retire(machine);
        }
        if self.phase.is_busy() {
            self.phase = Phase::Stopped { reason: reason.into() };
        }
    }

    /// Takes in what the workers did and watches the machine. Call every frame.
    pub fn poll(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            self.handle(message);
        }
        if let Some(machine) = &mut self.machine
            && let MachineState::Exited { reason } = machine.state()
        {
            self.machine = None;
            self.phase = Phase::Stopped { reason };
        }
        self.stopping.retain_mut(|machine| machine.state() == MachineState::Running);
        if self.boot_due && self.can_boot() {
            self.boot_due = false;
            self.boot();
        }
    }

    /// Starts stopping `machine` and keeps it until it has stopped.
    fn retire(&mut self, mut machine: Box<dyn Machine>) {
        machine.stop();
        self.stopping.push(machine);
    }

    fn handle(&mut self, message: WorkerMessage) {
        match message {
            WorkerMessage::Inspected(result) => self.inspected(result),
            WorkerMessage::Run(RunEvent::Finished) => self.run_in_flight = false,
            WorkerMessage::Run(event) => {
                let cancelled = self.cancel.load(Ordering::SeqCst);
                match event {
                    _ if !cancelled => self.advance(event),
                    // A machine from a cancelled run is stopped right away.
                    RunEvent::Launched(Ok((machine, _))) => self.retire(machine),
                    _ => {}
                }
            }
        }
    }

    fn inspected(&mut self, result: Result<MediaFile, FirmwareError>) {
        self.inspecting -= 1;
        match result {
            Ok(file) => {
                let text = format!("{}: {}", file.kind, file.file_name());
                if self.phase.is_busy() {
                    self.notice(format!("{text} (used at the next boot)"), false);
                } else {
                    self.notice(text, false);
                }
                self.media.add(file);
            }
            Err(error) => self.notice(error_chain(&error), true),
        }
    }

    fn advance(&mut self, event: RunEvent) {
        self.phase = match event {
            RunEvent::Progress(progress) => Phase::Preparing(progress),
            RunEvent::Prepared(Ok(_)) => Phase::Launching,
            RunEvent::Launched(Ok((mut machine, version))) => {
                for text in machine.take_notices() {
                    self.notice(text, false);
                }
                let endpoints = machine.endpoints().clone();
                self.machine = Some(machine);
                Phase::Running { endpoints, version }
            }
            RunEvent::Prepared(Err(error)) => Phase::Failed { error: error_chain(&error) },
            RunEvent::Launched(Err(error)) => Phase::Failed { error: error_chain(&error) },
            RunEvent::Finished => unreachable!("taken in by `handle`"),
        };
    }

    fn notice(&mut self, text: String, is_error: bool) {
        log::info!("{text}");
        self.notices.push(Notice { text, is_error });
    }
}

impl Drop for Session {
    /// Stops the machine, waits (up to 30 s) for a boot run's worker to end,
    /// stopping a machine it launched meanwhile, and waits until every machine has stopped.
    ///
    /// Should the worker take longer, a machine it launches after all can't reach the session:
    /// it is dropped on the worker thread, which stops it, as long as the program still runs.
    fn drop(&mut self) {
        self.stop("closed");
        let deadline = Instant::now() + WIND_DOWN_TIMEOUT;
        while self.run_in_flight {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(message) => self.handle(message),
                Err(_) => {
                    log::warn!("a boot run is still winding down; leaving it");
                    break;
                }
            }
        }
        self.stopping.clear();
    }
}

/// Sends a run's [`RunEvent::Finished`] when its worker ends, however it ends, and tells the UI.
struct Finished {
    tx: mpsc::Sender<WorkerMessage>,
    notify: Notify,
}

impl Drop for Finished {
    fn drop(&mut self) {
        let _ = self.tx.send(WorkerMessage::Run(RunEvent::Finished));
        (self.notify)();
    }
}

fn spawn_worker(name: &str, work: impl FnOnce() + Send + 'static) {
    thread::Builder::new().name(name.into()).spawn(work).expect("spawning a worker thread");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firmware::FileKind;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Recognises files by their names: `fw*`, `map*`, anything else is unknown. Preparing
    /// `fw-slow*` takes until it is cancelled, and a while longer to wind down.
    struct FakeFirmware;

    impl Firmware for FakeFirmware {
        fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError> {
            let name = path.to_string_lossy();
            let kind = if name.starts_with("fw") {
                FileKind::Firmware
            } else if name.starts_with("map") {
                FileKind::Maps
            } else {
                return Err(FirmwareError::Unrecognised { path: path.into() });
            };
            Ok(MediaFile { path: path.into(), kind, media_id: None, version: Some("1.0".into()) })
        }

        fn prepare(
            &self,
            media: &MediaSet,
            cache_dir: &Path,
            progress: &mut dyn FnMut(Progress),
            cancel: &AtomicBool,
        ) -> Result<BootImage, FirmwareError> {
            progress(Progress { stage: "half".into(), fraction: 0.5 });
            let firmware = media.firmware.as_ref().ok_or(FirmwareError::NoFirmware)?;
            if firmware.path.to_string_lossy().starts_with("fw-slow") {
                while !cancel.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(1));
                }
                thread::sleep(Duration::from_millis(200));
                return Err(FirmwareError::Cancelled);
            }
            Ok(BootImage {
                rootfs: cache_dir.join("rootfs.img"),
                datastore: cache_dir.join("datastore.tar"),
                maps: media.maps.as_ref().map(|m| m.path.clone()),
                version: media.firmware.as_ref().and_then(|f| f.version.clone()),
            })
        }
    }

    /// Runs until stopped, and takes a few polls to stop.
    struct FakeMachine {
        endpoints: Endpoints,
        stopping_polls: Option<u32>,
        /// Why it stopped, once told to.
        reason: &'static str,
        /// Set when told to stop.
        stopped: Arc<AtomicBool>,
        notices: Vec<String>,
    }

    impl FakeMachine {
        fn new(stopped: Arc<AtomicBool>) -> Self {
            let (endpoints, notices) = (endpoints(), Vec::new());
            Self { endpoints, stopping_polls: None, reason: "stopped", stopped, notices }
        }
    }

    impl Machine for FakeMachine {
        fn endpoints(&self) -> &Endpoints {
            &self.endpoints
        }
        fn take_notices(&mut self) -> Vec<String> {
            std::mem::take(&mut self.notices)
        }
        fn state(&mut self) -> MachineState {
            match &mut self.stopping_polls {
                Some(0) => MachineState::Exited { reason: self.reason.into() },
                Some(left) => {
                    *left -= 1;
                    MachineState::Running
                }
                None => MachineState::Running,
            }
        }
        fn stop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
            self.stopping_polls.get_or_insert(3);
        }
        fn switch_off(&mut self) {
            self.reason = "switched off";
            self.stop();
        }
    }

    struct FakeLauncher;

    impl Launcher for FakeLauncher {
        fn launch(&self, _image: &BootImage) -> Result<Box<dyn Machine>, MachineError> {
            Ok(Box::new(FakeMachine::new(Arc::default())))
        }
    }

    /// Launches a machine with something to tell.
    struct NoticingLauncher;

    impl Launcher for NoticingLauncher {
        fn launch(&self, _image: &BootImage) -> Result<Box<dyn Machine>, MachineError> {
            let mut machine = FakeMachine::new(Arc::default());
            machine.notices.push("The unit's eMMC was reset".into());
            Ok(Box::new(machine))
        }
    }

    /// Launches once its gate is opened; tells whether the machine was stopped.
    struct GatedLauncher {
        gate: std::sync::Mutex<mpsc::Receiver<()>>,
        stopped: Arc<AtomicBool>,
    }

    impl Launcher for GatedLauncher {
        fn launch(&self, _image: &BootImage) -> Result<Box<dyn Machine>, MachineError> {
            self.gate.lock().unwrap().recv().unwrap();
            Ok(Box::new(FakeMachine::new(Arc::clone(&self.stopped))))
        }
    }

    /// A session whose launches wait for the returned gate; and the launched machine's stop flag.
    fn gated_session() -> (Session, mpsc::Sender<()>, Arc<AtomicBool>) {
        let (open, gate) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let launcher =
            GatedLauncher { gate: std::sync::Mutex::new(gate), stopped: Arc::clone(&stopped) };
        let session =
            Session::new(Arc::new(FakeFirmware), Arc::new(launcher), "cache".into(), || {});
        (session, open, stopped)
    }

    /// Boots firmware alone and waits until the launch has begun.
    fn boot_until_launching(s: &mut Session) {
        s.add_files(["fw.tar".into()]);
        poll_until(s, Session::can_boot);
        s.boot();
        poll_until(s, |s| s.phase() == &Phase::Launching);
    }

    fn endpoints() -> Endpoints {
        Endpoints {
            vnc: "127.0.0.1:5900".parse().unwrap(),
            qmp: None,
            shell: None,
            serial: None,
            serial_log: None,
            vuc: None,
            touch: None,
        }
    }

    fn session() -> Session {
        Session::new(Arc::new(FakeFirmware), Arc::new(FakeLauncher), "cache".into(), || {})
    }

    fn poll_until(session: &mut Session, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(session) {
            assert!(Instant::now() < deadline, "stuck in {:?}", session.phase());
            thread::sleep(Duration::from_millis(5));
            session.poll();
        }
    }

    #[test]
    fn power_boots_the_loaded_firmware_and_switches_it_off() {
        let mut s = session();
        s.add_files(["fw.tar".into(), "map.tar".into(), "notes.txt".into()]);
        poll_until(&mut s, Session::can_boot);
        assert_eq!(s.phase(), &Phase::Collecting, "files alone don't boot");

        s.set_power(true);
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        assert_eq!(
            s.phase(),
            &Phase::Running { endpoints: endpoints(), version: Some("1.0".into()) }
        );
        assert_eq!(s.notices().iter().filter(|n| n.is_error).count(), 1);
        assert!(!s.can_boot());

        s.set_power(false);
        assert!(matches!(s.phase(), Phase::SwitchingOff { .. }), "the firmware shuts down");
        assert!(s.phase().endpoints().is_some(), "its screens still show");
        assert!(!s.can_boot(), "the machine is still stopping");
        poll_until(&mut s, Session::can_boot);
        assert_eq!(s.phase(), &Phase::Stopped { reason: "switched off".into() }, "off stays off");
    }

    #[test]
    fn what_the_launch_reports_is_shown_once() {
        let mut s =
            Session::new(Arc::new(FakeFirmware), Arc::new(NoticingLauncher), "cache".into(), || {});
        s.add_files(["fw.tar".into()]);
        s.set_power(true);
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        let reset = Notice { text: "The unit's eMMC was reset".into(), is_error: false };
        assert_eq!(s.notices().iter().filter(|n| **n == reset).count(), 1);
    }

    #[test]
    fn firmware_arriving_with_the_power_on_boots() {
        let mut s = session();
        s.set_power(true);
        s.poll();
        assert_eq!(s.phase(), &Phase::Collecting, "nothing to boot yet");
        s.add_files(["fw.tar".into()]);
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
    }

    #[test]
    fn power_back_on_while_the_machine_stops_boots_once_it_has() {
        let mut s = session();
        s.add_files(["fw.tar".into()]);
        poll_until(&mut s, Session::can_boot);
        s.set_power(true);
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        s.set_power(false);
        s.set_power(true);
        assert!(matches!(s.phase(), Phase::SwitchingOff { .. }), "the old machine still stops");
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
    }

    #[test]
    fn no_new_boot_before_a_cancelled_one_has_wound_down() {
        let mut s = session();
        s.add_files(["fw-slow.tar".into()]);
        poll_until(&mut s, Session::can_boot);
        s.boot();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Preparing(p) if p.stage == "half"));

        s.stop("stopped");
        assert!(matches!(s.phase(), Phase::Stopped { .. }));
        assert!(!s.can_boot(), "the cancelled run is still preparing");
        s.boot();
        assert!(matches!(s.phase(), Phase::Stopped { .. }), "boot waits for the old run");
        poll_until(&mut s, Session::can_boot);
    }

    #[test]
    fn a_machine_launched_by_a_cancelled_run_holds_off_the_next_boot() {
        let (mut s, open, stopped) = gated_session();
        boot_until_launching(&mut s);
        s.stop("stopped");
        open.send(()).unwrap();
        // Once the worker's end is taken in, so is the machine it launched before it ended.
        poll_until(&mut s, |s| !s.run_in_flight);
        assert!(stopped.load(Ordering::SeqCst), "the late machine is stopped");
        assert!(!s.can_boot(), "the late machine is still stopping");
        poll_until(&mut s, Session::can_boot);
    }

    #[test]
    fn a_dropped_session_stops_the_machine_still_being_launched() {
        let (mut s, open, stopped) = gated_session();
        boot_until_launching(&mut s);
        let opener = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            open.send(()).unwrap();
        });
        drop(s);
        assert!(stopped.load(Ordering::SeqCst));
        opener.join().unwrap();
    }

    #[test]
    fn firmware_alone_waits_for_the_user() {
        let mut s = session();
        s.add_files(["fw.tar".into()]);
        poll_until(&mut s, |s| !s.is_inspecting());
        assert_eq!(s.phase(), &Phase::Collecting);
        assert!(s.can_boot());

        s.boot();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
    }
}
