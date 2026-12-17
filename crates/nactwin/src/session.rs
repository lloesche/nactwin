//! The way from dropped files to a running head unit: recognise the files, prepare the boot
//! image, start the machine. Slow work runs on worker threads; the UI calls [`Session::poll`]
//! every frame and renders [`Session::phase`].

use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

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
        matches!(self, Phase::Preparing(_) | Phase::Launching | Phase::Running { .. })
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
    /// News from boot run number `.0`.
    Run(u64, RunEvent),
}

enum RunEvent {
    Progress(Progress),
    Prepared(Result<BootImage, FirmwareError>),
    Launched(Result<(Box<dyn Machine>, Option<String>), MachineError>),
}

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
    /// Number of the current boot run; news from earlier runs is ignored.
    run: u64,
    cancel: Arc<AtomicBool>,
    /// A boot run's worker is still going, possibly cancelled and winding down. No new run
    /// starts before it ends: both would work in the same cache directory.
    run_in_flight: Arc<AtomicBool>,
    machine: Option<Box<dyn Machine>>,
    /// Machines told to stop that haven't yet; dropping one waits for it.
    stopping: Vec<Box<dyn Machine>>,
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
            run: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            run_in_flight: Arc::new(AtomicBool::new(false)),
            machine: None,
            stopping: Vec::new(),
        }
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
            && !self.run_in_flight.load(Ordering::SeqCst)
            // A stopping machine still holds its ports and NAND image.
            && self.stopping.is_empty()
    }

    /// Recognises dropped files in the background. Once the last one is known, the session
    /// boots by itself if it has both firmware and maps.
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
    pub fn boot(&mut self) {
        if !self.can_boot() {
            return;
        }
        let Some(cache_name) = self.media.cache_name() else { return };
        let cache_dir = self.cache_root.join("firmware").join(cache_name);
        self.run += 1;
        let run = self.run;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.phase = Phase::Preparing(Progress { stage: "Starting".into(), fraction: 0.0 });

        let (firmware, launcher) = (Arc::clone(&self.firmware), Arc::clone(&self.launcher));
        let (media, cancel) = (self.media.clone(), Arc::clone(&self.cancel));
        let (tx, notify) = (self.tx.clone(), Arc::clone(&self.notify));
        self.run_in_flight.store(true, Ordering::SeqCst);
        let in_flight = InFlight { flag: Arc::clone(&self.run_in_flight), notify: notify.clone() };
        spawn_worker("prepare", move || {
            let _in_flight = in_flight;
            let report = |event| {
                let _ = tx.send(WorkerMessage::Run(run, event));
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

    /// Cancels preparation or starts stopping the machine; returns at once.
    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(machine) = self.machine.take() {
            self.retire(machine);
        }
        if self.phase.is_busy() {
            self.phase = Phase::Stopped { reason: "stopped".into() };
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
    }

    /// Starts stopping `machine` and keeps it until it has stopped.
    fn retire(&mut self, mut machine: Box<dyn Machine>) {
        machine.stop();
        self.stopping.push(machine);
    }

    fn handle(&mut self, message: WorkerMessage) {
        match message {
            WorkerMessage::Inspected(result) => self.inspected(result),
            WorkerMessage::Run(run, event) => {
                let current = run == self.run && !self.cancel.load(Ordering::SeqCst);
                match event {
                    _ if current => self.advance(event),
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
            Err(error) => self.notice(describe(&error), true),
        }
        let complete = self.media.firmware.is_some() && self.media.maps.is_some();
        if !self.is_inspecting() && complete && matches!(self.phase, Phase::Collecting) {
            self.boot();
        }
    }

    fn advance(&mut self, event: RunEvent) {
        self.phase = match event {
            RunEvent::Progress(progress) => Phase::Preparing(progress),
            RunEvent::Prepared(Ok(_)) => Phase::Launching,
            RunEvent::Launched(Ok((machine, version))) => {
                let endpoints = machine.endpoints().clone();
                self.machine = Some(machine);
                Phase::Running { endpoints, version }
            }
            RunEvent::Prepared(Err(error)) => Phase::Failed { error: describe(&error) },
            RunEvent::Launched(Err(error)) => Phase::Failed { error: describe(&error) },
        };
    }

    fn notice(&mut self, text: String, is_error: bool) {
        log::info!("{text}");
        self.notices.push(Notice { text, is_error });
    }
}

impl Drop for Session {
    /// Stops the machine and waits until every machine has stopped.
    fn drop(&mut self) {
        self.stop();
        self.stopping.clear();
    }
}

/// Clears a worker's in-flight flag when the worker ends, however it ends, and tells the UI.
struct InFlight {
    flag: Arc<AtomicBool>,
    notify: Notify,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
        (self.notify)();
    }
}

/// An error and its causes on one line, `error: cause: cause`, for the user.
fn describe(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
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
                maps: media.maps.as_ref().map(|m| m.path.clone()),
                version: media.firmware.as_ref().and_then(|f| f.version.clone()),
            })
        }
    }

    /// Runs until stopped, and takes a few polls to stop.
    struct FakeMachine {
        endpoints: Endpoints,
        stopping_polls: Option<u32>,
    }

    impl Machine for FakeMachine {
        fn endpoints(&self) -> &Endpoints {
            &self.endpoints
        }
        fn state(&mut self) -> MachineState {
            match &mut self.stopping_polls {
                Some(0) => MachineState::Exited { reason: "stopped".into() },
                Some(left) => {
                    *left -= 1;
                    MachineState::Running
                }
                None => MachineState::Running,
            }
        }
        fn stop(&mut self) {
            self.stopping_polls.get_or_insert(3);
        }
    }

    struct FakeLauncher;

    impl Launcher for FakeLauncher {
        fn launch(&self, _image: &BootImage) -> Result<Box<dyn Machine>, MachineError> {
            Ok(Box::new(FakeMachine { endpoints: endpoints(), stopping_polls: None }))
        }
    }

    fn endpoints() -> Endpoints {
        Endpoints {
            vnc: "127.0.0.1:5900".parse().unwrap(),
            qmp: None,
            shell: None,
            serial_log: None,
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
    fn firmware_and_maps_boot_by_themselves() {
        let mut s = session();
        s.add_files(["fw.tar".into(), "map.tar".into(), "notes.txt".into()]);
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));

        assert_eq!(
            s.phase(),
            &Phase::Running { endpoints: endpoints(), version: Some("1.0".into()) }
        );
        assert_eq!(s.notices().iter().filter(|n| n.is_error).count(), 1);
        assert!(!s.can_boot());

        s.stop();
        assert!(matches!(s.phase(), Phase::Stopped { .. }));
        assert!(!s.can_boot(), "the machine is still stopping");
        poll_until(&mut s, Session::can_boot);
    }

    #[test]
    fn no_new_boot_before_a_cancelled_one_has_wound_down() {
        let mut s = session();
        s.add_files(["fw-slow.tar".into()]);
        poll_until(&mut s, Session::can_boot);
        s.boot();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Preparing(p) if p.stage == "half"));

        s.stop();
        assert!(matches!(s.phase(), Phase::Stopped { .. }));
        assert!(!s.can_boot(), "the cancelled run is still preparing");
        s.boot();
        assert!(matches!(s.phase(), Phase::Stopped { .. }), "boot waits for the old run");
        poll_until(&mut s, Session::can_boot);
    }

    #[test]
    fn errors_are_described_with_their_causes() {
        let error = FirmwareError::Io {
            path: "fw.tar".into(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
        };
        assert_eq!(describe(&error), "fw.tar: no such file");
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
