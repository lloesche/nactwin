//! The way from dropped files to a running head unit: recognise the files, prepare the boot
//! image, start the machine, record what it installed. The machine boots what is installed on
//! it (see [`crate::installed`]); dropped files are updates. Slow work runs on worker threads;
//! the UI calls [`Session::poll`] every frame and renders [`Session::phase`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use nac_image::factory::{Catalogue, CodingReport};
use nac_image::theme::ThemeTable;
use nac_link::{Stop, Traffic};
use nac_mfi::software::IdentityError;

use crate::carplay::{self, IdentityStore, StoreError, Stored};
use crate::error_chain;
use crate::firmware::{
    CacheDirs, FileKind, Firmware, FirmwareError, MediaFile, MediaSet, PrepareEvent, Progress,
};
use crate::installed::{self, Plan, Record};
use crate::machine::{
    Endpoints, Launcher, Machine, MachineError, MachineState, ShutdownMode, Stage,
};
use crate::settings::EffectiveSettings;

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
    /// A dropped file was one of the CarPlay identity's.
    Identity(Result<carplay::DroppedFile, IdentityError>),
    /// News from the boot run (there is at most one: see [`Session::run_in_flight`]).
    Run(RunEvent),
}

enum RunEvent {
    Progress(Progress),
    Notice(String),
    Prepared(Result<(), FirmwareError>),
    Launched(Result<Box<Launch>, MachineError>),
    /// The run's worker has ended, however it ended: always its last message.
    Finished,
}

/// A started machine, with what it boots.
struct Launch {
    machine: Box<dyn Machine>,
    vuc_traffic: Arc<Traffic>,
    version: Option<String>,
    media: MediaSet,
    themes: Option<ThemeTable>,
    coding: nac_image::factory::Coding,
}

/// The running machine, and what it installs until it has (see [`Machine::install_complete`]).
struct Unit {
    machine: Box<dyn Machine>,
    /// What every host connection to its VUC link carries (see [`Launcher::launch`]).
    vuc_traffic: Arc<Traffic>,
    installing: Option<MediaSet>,
}

/// Bounded last-resort wait when a session is dropped while a boot run's worker is still in
/// flight, so a machine it finishes launching is stopped without hanging window teardown.
const WIND_DOWN_TIMEOUT: Duration = Duration::from_secs(2);

type Notify = Arc<dyn Fn() + Send + Sync>;

pub struct Session {
    catalogue: Option<Catalogue>,
    coding_revision: u64,
    /// Rear axle geometry resolved from the launched boot's coding; handed out once via
    /// [`take_wheel_geometry`].
    pending_wheel_geometry: Option<crate::bsi::WheelGeometry>,
    themes: Option<ThemeTable>,
    firmware: Arc<dyn Firmware>,
    launcher: Arc<dyn Launcher>,
    cache_root: PathBuf,
    notify: Notify,
    /// The machine's record of what is installed on it, and what it says.
    record: Record,
    installed: MediaSet,
    /// The files dropped so far.
    media: MediaSet,
    /// What the next boot does, as of the last [`poll`](Self::poll).
    plan: Plan,
    phase: Phase,
    notices: Vec<Notice>,
    tx: mpsc::Sender<WorkerMessage>,
    rx: mpsc::Receiver<WorkerMessage>,
    /// Files being inspected.
    inspecting: usize,
    /// The user's CarPlay identity, and the files dropped for it while others dropped with them are
    /// still being inspected.
    identity: IdentityStore,
    identity_files: Vec<carplay::DroppedFile>,
    /// Set to cancel the boot run; its news is then ignored.
    cancel: Stop,
    /// Whether the active boot run's cancellation came from [`force_stop`](Self::force_stop), so
    /// a late-arriving machine is force-stopped rather than gracefully stopped.
    cancel_forced: bool,
    /// A boot run's worker is still going, possibly cancelled and winding down: cleared when
    /// its [`RunEvent::Finished`] is taken in, after everything it sent before. No new run
    /// starts before then: both would work in the same cache directory, and a machine the old
    /// run still launches would be missed.
    run_in_flight: bool,
    unit: Option<Unit>,
    /// Local startup progress as of the last [`poll`](Self::poll).
    startup: Option<Stage>,
    /// Machines told to stop that haven't yet; dropping one waits for it.
    stopping: Vec<Box<dyn Machine>>,
    /// The ignition: whether the head unit has power.
    powered: bool,
    /// The effective settings for the machines started from now on.
    settings: EffectiveSettings,
    /// Power came on and no boot has started since: the next chance to boot takes it (a
    /// machine switched off just before may still be stopping, the firmware still be read).
    boot_due: bool,
}

impl Session {
    fn replace_catalogue(&mut self, coding: Option<CodingReport>) {
        let catalogue = coding.map(|report| {
            for key in report.ignored {
                let text = format!("Ignoring vehicle coding {key}: unknown key or invalid value.");
                if !self.notices.iter().any(|notice| notice.text == text) {
                    self.notice(text, false);
                }
            }
            report.catalogue
        });
        if self.catalogue != catalogue {
            self.catalogue = catalogue;
            self.coding_revision += 1;
        }
    }

    /// Identifies the firmware against which the user began editing.
    pub(crate) fn coding_revision(&self) -> u64 {
        self.coding_revision
    }

    /// Coding available after a local machine has started.
    pub fn catalogue(&self) -> Option<&Catalogue> {
        self.catalogue.as_ref()
    }

    /// Touchscreen theme colours extracted from the firmware update medium after a local machine
    /// has started.
    pub fn themes(&self) -> Option<&ThemeTable> {
        self.themes.as_ref()
    }

    /// `cache_root` holds one directory per firmware; `record` is the launcher's machine's;
    /// `identity` keeps the user's CarPlay key and certificate; `notify` is called from worker
    /// threads when there is news (e.g. to request a repaint).
    pub fn new(
        firmware: Arc<dyn Firmware>,
        launcher: Arc<dyn Launcher>,
        cache_root: PathBuf,
        record: Record,
        identity: IdentityStore,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let (installed, notices) = match record.load() {
            Ok(installed) => (installed, Vec::new()),
            Err(error) => {
                (MediaSet::default(), vec![Notice { text: error_chain(&error), is_error: true }])
            }
        };
        let mut session = Session {
            catalogue: None,
            coding_revision: 0,
            pending_wheel_geometry: None,
            themes: None,
            firmware,
            launcher,
            cache_root,
            notify: Arc::new(notify),
            record,
            installed,
            media: MediaSet::default(),
            plan: Plan::NoFirmware,
            phase: Phase::Collecting,
            notices,
            tx,
            rx,
            inspecting: 0,
            identity,
            identity_files: Vec::new(),
            cancel: Stop::default(),
            cancel_forced: false,
            run_in_flight: false,
            unit: None,
            startup: None,
            stopping: Vec::new(),
            powered: false,
            boot_due: false,
            settings: EffectiveSettings::default(),
        };
        session.update_plan();
        session
    }

    /// Sets the effective settings for the machines started from now on, and pushes live settings
    /// (the virtual Wi-Fi network, the traffic) to a running local machine immediately.
    pub fn set_settings(&mut self, settings: EffectiveSettings) {
        self.settings = settings;
        if let Some(unit) = &self.unit {
            self.apply_live_settings(unit.machine.as_ref());
        }
    }

    fn apply_live_settings(&self, machine: &dyn Machine) {
        if let Some(wifi) = machine.wifi() {
            wifi.set(self.settings.wifi.clone());
        }
        machine.set_road_traffic(self.settings.road_traffic);
    }

    /// Powers the head unit on (boots the firmware as soon as there is one and nothing else is in
    /// the way, once per wake). Normal BSI-driven shutdown ends via `GuestMessage::PowerOff` ->
    /// [`shutdown(ShutdownMode::PoweredOff)`](Self::shutdown), and window close uses
    /// [`shutdown(ShutdownMode::Normal)`](Self::shutdown) once fully operational (or
    /// [`ShutdownMode::Fast`] during early boot).
    pub fn power_on(&mut self) {
        if self.powered {
            return;
        }
        self.powered = true;
        self.boot_due = true;
    }

    /// Cuts the power as a disconnected battery does: a shutdown in progress is cut short,
    /// and a running firmware gets only the supply's hold-up (it sees the voltage drop) before
    /// the machine stops.
    pub fn cut_power(&mut self) {
        self.powered = false;
        self.boot_due = false;
        self.stop("the power was cut");
    }

    /// Forces every running or stopping machine to stop right away without waiting for the
    /// firmware or a guest filesystem flush (e.g. a second close request while switching off).
    pub fn force_stop(&mut self) {
        self.powered = false;
        self.boot_due = false;
        self.stop_with("closed", true);
    }

    /// Whether a machine is running or stopping, or a boot run is still winding down.
    pub fn has_machine_work(&self) -> bool {
        self.unit.is_some() || !self.stopping.is_empty() || self.run_in_flight
    }

    /// Shuts down a running machine according to `mode`, leaving a shutdown already in progress
    /// alone and cancelling anything earlier.
    pub fn shutdown(&mut self, mode: ShutdownMode) {
        self.powered = false;
        self.boot_due = false;
        let reason = match mode {
            ShutdownMode::Normal | ShutdownMode::Fast => "closed",
            ShutdownMode::PoweredOff => "switched off",
        };
        match (&mut self.unit, &self.phase) {
            (Some(unit), Phase::Running { endpoints, version }) => {
                unit.machine.shutdown(mode);
                let (endpoints, version) = (endpoints.clone(), version.clone());
                self.phase = Phase::SwitchingOff { endpoints, version };
            }
            (Some(_), Phase::SwitchingOff { .. }) => {}
            _ => self.stop(reason),
        }
    }

    /// Cancels a pending boot that has not yet launched a running machine: leaves a running
    /// machine alive (BSI owns its lifecycle), clears a queued reboot while `SwitchingOff`
    /// without cutting the clean shutdown short, and cancels anything earlier.
    pub fn cancel_launch(&mut self) {
        match self.phase {
            Phase::Running { .. } => {}
            Phase::SwitchingOff { .. } => {
                self.powered = false;
                self.boot_due = false;
            }
            _ => {
                self.powered = false;
                self.boot_due = false;
                self.stop("switched off");
            }
        }
    }

    /// Returns `true` when a machine is currently running (not switching off).
    pub fn is_running(&self) -> bool {
        matches!(self.phase, Phase::Running { .. })
    }

    pub fn is_powered(&self) -> bool {
        self.powered
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The files dropped so far.
    pub fn media(&self) -> &MediaSet {
        &self.media
    }

    /// What is installed on the machine.
    pub fn installed(&self) -> &MediaSet {
        &self.installed
    }

    /// What the next boot does: what is installed, with the dropped files as updates.
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    fn update_plan(&mut self) {
        let unprepared = |media: &MediaSet| match self.cache_dir(media) {
            Some(dir) => self.firmware.unprepared(media, &dir),
            None => Vec::new(),
        };
        self.plan = installed::plan(&self.installed, &self.media, unprepared, Path::exists);
    }

    /// The cache directories of `media`: its firmware's own, and the maps' shared one.
    fn cache_dir(&self, media: &MediaSet) -> Option<CacheDirs> {
        let firmware = self.cache_root.join("firmware").join(media.cache_name()?);
        Some(CacheDirs { firmware, maps: self.cache_root.join("maps") })
    }

    /// The local startup stage, absent for external machines and during production.
    pub fn startup(&self) -> Option<Stage> {
        self.startup
    }

    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// Tells the user about a problem outside the session's own work, e.g. at start-up.
    pub fn report_error(&mut self, text: impl Into<String>) {
        self.notice(text.into(), true);
    }

    /// Tells the user something outside the session's own work, e.g. at start-up.
    pub fn report_info(&mut self, text: impl Into<String>) {
        self.notice(text.into(), false);
    }

    /// Files are still being recognised.
    pub fn is_inspecting(&self) -> bool {
        self.inspecting > 0
    }

    pub fn can_boot(&self) -> bool {
        self.is_idle() && matches!(self.plan, Plan::Boot { .. })
    }

    /// Nothing is in the way of a boot.
    fn is_idle(&self) -> bool {
        !self.phase.is_busy()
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
                let message = match carplay::DroppedFile::recognise(&path) {
                    Some(file) => WorkerMessage::Identity(file),
                    None => WorkerMessage::Inspected(firmware.inspect(&path)),
                };
                let _ = tx.send(message);
                notify();
            });
        }
    }

    /// Prepares the boot image of what is installed and what was dropped, and starts the
    /// machine, which installs it.
    fn boot(&mut self) {
        if !self.is_idle() {
            return;
        }
        let Plan::Boot { media } = &self.plan else { return };
        let media = MediaSet::clone(media);
        let Some(cache_dir) = self.cache_dir(&media) else { return };
        self.cancel = Stop::default();
        self.cancel_forced = false;
        self.phase = Phase::Preparing(Progress { stage: "Starting".into(), fraction: 0.0 });

        let (firmware, launcher) = (Arc::clone(&self.firmware), Arc::clone(&self.launcher));
        let settings = self.settings.clone();
        let cancel = self.cancel.clone();
        let (tx, notify) = (self.tx.clone(), Arc::clone(&self.notify));
        self.run_in_flight = true;
        let finished = Finished { tx: tx.clone(), notify: Arc::clone(&notify) };
        spawn_worker("prepare", move || {
            let _finished = finished;
            let report = |event| {
                let _ = tx.send(WorkerMessage::Run(event));
                notify();
            };
            let mut on_event = |event| match event {
                PrepareEvent::Progress(p) => report(RunEvent::Progress(p)),
                PrepareEvent::Notice(text) => report(RunEvent::Notice(text)),
            };
            let prepared = firmware.prepare(&media, &cache_dir, &mut on_event, &cancel);
            let image = match prepared {
                Ok(image) => image,
                Err(error) => return report(RunEvent::Prepared(Err(error))),
            };
            report(RunEvent::Prepared(Ok(())));
            if !cancel.is_stopped() {
                let vuc_traffic = Arc::new(Traffic::default());
                let coding = settings.coding.clone();
                let launched = launcher
                    .launch(&image, &settings, Arc::clone(&vuc_traffic), &cancel)
                    .map(|machine| {
                        Box::new(Launch {
                            machine,
                            vuc_traffic,
                            version: image.version,
                            media,
                            themes: image.themes,
                            coding,
                        })
                    });
                report(RunEvent::Launched(launched));
            }
        });
    }

    /// The GNSS location for this boot, unaffected by edits for the next one.
    pub(crate) fn place(&self) -> Option<crate::settings::Place> {
        self.unit.as_ref()?.machine.place()
    }

    /// Hands out the wheel geometry resolved from the last successful launch's coding, once per
    /// launch (picking up coding edits even when the firmware catalogue itself did not change).
    pub(crate) fn take_wheel_geometry(&mut self) -> Option<crate::bsi::WheelGeometry> {
        self.pending_wheel_geometry.take()
    }

    /// Moves the local car's GNSS receiver and radio surroundings to `fix` while a unit exists,
    /// with `sky_open == false` inside tunnels so GNSS reports no fix while IMU keeps updating.
    pub(crate) fn move_car(&mut self, fix: nac_gnss::fix::Fix, sky_open: bool) {
        if let Some(unit) = &mut self.unit {
            unit.machine.move_car(fix, sky_open);
        }
    }

    /// The running machine's telematics box, where the car has one.
    pub fn telematics_box(&self) -> Option<nac_atb::Control> {
        self.unit.as_ref()?.machine.telematics_box()
    }

    /// What the running machine's VUC link carries: the app's controls count into it, and the
    /// machine its shutdown.
    pub fn vuc_traffic(&self) -> Option<&Arc<Traffic>> {
        self.unit.as_ref().map(|unit| &unit.vuc_traffic)
    }

    /// The running machine's console connection made before its guest started (see
    /// [`Machine::take_console`]), once.
    pub fn take_console(&mut self) -> Option<std::net::TcpStream> {
        self.unit.as_mut()?.machine.take_console()
    }

    /// Cancels preparation or starts stopping the machine; returns at once.
    fn stop(&mut self, reason: &str) {
        self.stop_with(reason, false);
    }

    /// Cancels preparation, retires any active machine, and stops every stopping machine
    /// (forcefully if `forced`, without passing through an intermediate stop mode); returns at
    /// once.
    fn stop_with(&mut self, reason: &str, forced: bool) {
        self.cancel.stop();
        self.cancel_forced |= forced;
        if let Some(unit) = self.unit.take() {
            self.stopping.push(unit.machine);
        }
        for machine in &mut self.stopping {
            if forced {
                machine.force_stop();
            } else {
                machine.stop();
            }
        }
        if self.phase.is_busy() {
            self.phase = Phase::Stopped { reason: reason.into() };
        }
    }

    /// Takes in what the workers did and watches the machine, returning `true` on the edge when
    /// active machine work finishes unpowered (e.g. an unexpected exit or a completed stop with
    /// no pending reboot). Call every frame.
    pub fn poll(&mut self) -> bool {
        let was_active = self.has_machine_work();
        while let Ok(message) = self.rx.try_recv() {
            self.handle(message);
        }
        if let Some(unit) = &mut self.unit
            && let MachineState::Exited { reason } = unit.machine.state()
        {
            self.unit = None;
            if !self.boot_due {
                self.powered = false;
            }
            self.phase = Phase::Stopped { reason };
        }
        self.startup = self.unit.as_ref().and_then(|unit| unit.machine.startup());
        if let Some(unit) = &mut self.unit
            && unit.installing.is_some()
            && unit.machine.install_complete()
            && let Some(media) = unit.installing.take()
        {
            self.record_installed(media);
        }
        self.stopping.retain_mut(|machine| machine.state() == MachineState::Running);
        self.update_plan();
        if self.boot_due && self.can_boot() {
            self.boot_due = false;
            self.boot();
        }
        was_active && !self.has_machine_work() && !self.powered
    }

    /// Records `media` as installed, once the running machine has installed them. The dropped
    /// files among them are no longer updates, and the cache of a firmware they replaced goes.
    fn record_installed(&mut self, mut media: MediaSet) {
        media.remove(FileKind::Key);
        if media == self.installed {
            return;
        }
        let installed = match self.record.store(&media) {
            Ok(installed) => installed,
            Err(error) => {
                let text = format!("recording what is installed: {}", error_chain(&error));
                return self.notice(text, true);
            }
        };
        for kind in FileKind::ALL {
            if self.media.get(kind).is_some_and(|file| !installed::is_update(&installed, file)) {
                self.media.remove(kind);
            }
        }
        let replaced = std::mem::replace(&mut self.installed, installed);
        self.notice(format!("Installed {}", self.installed), false);
        if let Some(old) = self.cache_dir(&replaced).map(|dirs| dirs.firmware)
            && Some(&old) != self.cache_dir(&self.installed).map(|dirs| dirs.firmware).as_ref()
        {
            match std::fs::remove_dir_all(&old) {
                Ok(()) => log::info!("removed the replaced firmware's cache {}", old.display()),
                Err(error) => log::warn!("removing the cache {}: {error}", old.display()),
            }
        }
    }

    fn handle(&mut self, message: WorkerMessage) {
        match message {
            WorkerMessage::Inspected(result) => {
                self.inspected(result);
                self.keep_identity();
            }
            WorkerMessage::Identity(file) => {
                self.inspecting -= 1;
                match file {
                    Ok(file) => self.identity_files.push(file),
                    Err(error) => self.notice(format!("CarPlay identity: {error}"), true),
                }
                self.keep_identity();
            }
            WorkerMessage::Run(RunEvent::Finished) => self.run_in_flight = false,
            WorkerMessage::Run(event) => {
                let cancelled = self.cancel.is_stopped();
                match event {
                    _ if !cancelled => self.advance(event),
                    // A machine from a cancelled run is stopped right away, matching force-stop.
                    RunEvent::Launched(Ok(mut launch)) => {
                        if self.cancel_forced {
                            launch.machine.force_stop();
                        } else {
                            launch.machine.stop();
                        }
                        self.stopping.push(launch.machine);
                    }
                    _ => {}
                }
            }
        }
    }

    fn inspected(&mut self, result: Result<MediaFile, FirmwareError>) {
        self.inspecting -= 1;
        match result {
            Ok(file) => {
                if let Err(refused) = installed::check_update(&self.installed, &file) {
                    return self.notice(refused.to_string(), true);
                }
                let text = match file.kind {
                    FileKind::Key => "key recognised".to_owned(),
                    FileKind::License => "unit license recognised".to_owned(),
                    FileKind::Firmware | FileKind::Maps => {
                        format!("{}: {}", file.kind, file.file_name())
                    }
                };
                if !installed::is_update(&self.installed, &file) {
                    self.notice(format!("{text} (already installed)"), false);
                } else if self.phase.is_busy() {
                    self.notice(format!("{text} (used at the next boot)"), false);
                } else {
                    self.notice(text, false);
                }
                if file.kind == FileKind::Firmware && installed::is_update(&self.installed, &file) {
                    self.replace_catalogue(None);
                    self.themes = None;
                }
                self.media.add(file);
            }
            Err(error) => self.notice(error_chain(&error), true),
        }
    }

    /// Keeps the dropped files of the CarPlay identity, once every file dropped with them has been
    /// looked at, and says what is there now.
    fn keep_identity(&mut self) {
        if self.is_inspecting() || self.identity_files.is_empty() {
            return;
        }
        let files = std::mem::take(&mut self.identity_files);
        let (text, is_error) = match self.identity.keep(files) {
            Ok(Stored::Complete(identity)) => (
                format!(
                    "CarPlay key ({}) and certificate stored: the head unit has an authentication \
                     chip with them from its next start",
                    identity.key()
                ),
                false,
            ),
            Ok(Stored::KeyOnly) => {
                ("CarPlay key stored; its certificate (PKCS#7) is missing".to_owned(), false)
            }
            Ok(Stored::CertificateOnly) => {
                ("CarPlay certificate stored; its key (PKCS#8) is missing".to_owned(), false)
            }
            Ok(Stored::Nothing) => return,
            Err(error @ StoreError::Identity(_)) => {
                (format!("{}. Nothing was stored or replaced.", error_chain(&error)), true)
            }
            Err(error) => (error_chain(&error), true),
        };
        self.notice(text, is_error);
    }

    fn advance(&mut self, event: RunEvent) {
        if let RunEvent::Notice(text) = event {
            return self.notice(text, false);
        }
        self.phase = match event {
            RunEvent::Progress(progress) => Phase::Preparing(progress),
            RunEvent::Prepared(Ok(())) => Phase::Launching,
            RunEvent::Notice(_) => unreachable!("handled above"),
            RunEvent::Launched(Ok(launch)) => {
                let Launch { mut machine, vuc_traffic, version, media, themes, coding } = *launch;
                self.replace_catalogue(machine.take_coding());
                self.pending_wheel_geometry = Some(
                    self.catalogue
                        .as_ref()
                        .map_or_else(crate::bsi::WheelGeometry::default, |catalogue| {
                            crate::sidebar::wheel_geometry(catalogue, &coding)
                        }),
                );
                self.themes = themes;
                for text in machine.take_notices() {
                    self.notice(text, false);
                }
                let endpoints = machine.endpoints().clone();
                // Sync any live edits made while the machine was preparing or launching.
                self.apply_live_settings(machine.as_ref());
                self.unit = Some(Unit { machine, vuc_traffic, installing: Some(media) });
                Phase::Running { endpoints, version }
            }
            RunEvent::Prepared(Err(error)) => {
                self.replace_catalogue(None);
                self.themes = None;
                self.powered = false;
                self.boot_due = false;
                let error = error_chain(&error);
                log::error!("preparing firmware: {error}");
                Phase::Failed { error }
            }
            RunEvent::Launched(Err(error)) => {
                self.replace_catalogue(None);
                self.themes = None;
                self.powered = false;
                self.boot_due = false;
                log::error!("launching head unit: {}", error.log_detail());
                Phase::Failed { error: error_chain(&error) }
            }
            RunEvent::Finished => unreachable!("taken in by `handle`"),
        };
    }

    fn notice(&mut self, text: String, is_error: bool) {
        log::info!("{text}");
        self.notices.push(Notice { text, is_error });
    }
}

impl Drop for Session {
    /// Last-resort teardown: forces every active machine to stop, waits up to one shared deadline
    /// for any in-flight boot run and stopping machines, and drops all machines.
    fn drop(&mut self) {
        let deadline = Instant::now() + WIND_DOWN_TIMEOUT;
        self.force_stop();
        while self.run_in_flight {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(WorkerMessage::Run(RunEvent::Finished)) => self.run_in_flight = false,
                Ok(WorkerMessage::Run(RunEvent::Launched(Ok(mut launch)))) => {
                    launch.machine.force_stop();
                    self.stopping.push(launch.machine);
                }
                Ok(_) => {}
                Err(_) => {
                    log::warn!("a boot run is still winding down; leaving it");
                    break;
                }
            }
        }
        for machine in &mut self.stopping {
            machine.wait_stopped_until(deadline);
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
    use crate::firmware::BootImage;
    use crate::firmware::FileKind;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// Recognises files by their names: `fw*`, `map*`, anything else is unknown; a file's
    /// version is its name. Preparing `fw-slow*` takes until it is cancelled, and a while
    /// longer to wind down. Its cache holds every firmware until `cache_gone` is set.
    #[derive(Default)]
    struct FakeFirmware {
        cache_gone: AtomicBool,
    }

    impl Firmware for FakeFirmware {
        fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError> {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let kind = if name.starts_with("fw") {
                FileKind::Firmware
            } else if name.starts_with("map") {
                FileKind::Maps
            } else {
                return Err(FirmwareError::Unrecognised { path: path.into() });
            };
            let version = Some(name.into_owned());
            Ok(MediaFile { version, ..MediaFile::new(path, kind) })
        }

        fn unprepared(&self, _media: &MediaSet, _cache: &CacheDirs) -> Vec<FileKind> {
            if self.cache_gone.load(Ordering::SeqCst) { vec![FileKind::Firmware] } else { vec![] }
        }

        fn prepare(
            &self,
            media: &MediaSet,
            cache: &CacheDirs,
            report: &mut dyn FnMut(PrepareEvent),
            cancel: &Stop,
        ) -> Result<BootImage, FirmwareError> {
            report(PrepareEvent::Progress(Progress { stage: "half".into(), fraction: 0.5 }));
            let firmware = media.firmware.as_ref().ok_or(FirmwareError::NoFirmware)?;
            if firmware.file_name().starts_with("fw-slow") {
                while !cancel.is_stopped() {
                    thread::sleep(Duration::from_millis(1));
                }
                thread::sleep(Duration::from_millis(200));
                return Err(FirmwareError::Cancelled);
            }
            Ok(BootImage {
                rootfs: cache.firmware.join("rootfs.img"),
                test_software: cache.firmware.join("tsw.img"),
                update_system: cache.firmware.join("update-system.tar"),
                medium: cache.firmware.join("medium.img"),
                resources: cache.firmware.join("resources.tar.gz"),
                maps: media.maps.as_ref().map(|_| cache.maps.join("maps.img")),
                version: media.firmware.as_ref().and_then(|f| f.version.clone()),
                themes: None,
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
        /// Shutdown modes requested via [`Machine::shutdown`].
        shutdowns: Arc<std::sync::Mutex<Vec<ShutdownMode>>>,
        notices: Vec<String>,
        coding: Option<CodingReport>,
    }

    impl FakeMachine {
        fn new(stopped: Arc<AtomicBool>) -> Self {
            Self::recording(stopped, Arc::default())
        }

        fn recording(
            stopped: Arc<AtomicBool>,
            shutdowns: Arc<std::sync::Mutex<Vec<ShutdownMode>>>,
        ) -> Self {
            let (endpoints, notices) = (endpoints(), Vec::new());
            Self {
                endpoints,
                stopping_polls: None,
                reason: "stopped",
                stopped,
                shutdowns,
                notices,
                coding: None,
            }
        }
    }

    impl Machine for FakeMachine {
        fn take_coding(&mut self) -> Option<CodingReport> {
            self.coding.take()
        }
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
        fn shutdown(&mut self, mode: ShutdownMode) {
            self.shutdowns.lock().unwrap().push(mode);
            self.reason = "switched off";
            self.stop();
        }
    }

    struct FakeLauncher;

    impl Launcher for FakeLauncher {
        fn launch(
            &self,
            _image: &BootImage,
            _settings: &EffectiveSettings,
            _vuc_traffic: Arc<Traffic>,
            _cancel: &Stop,
        ) -> Result<Box<dyn Machine>, MachineError> {
            Ok(Box::new(FakeMachine::new(Arc::default())))
        }
    }

    /// Launches a machine with something to tell.
    struct NoticingLauncher;

    impl Launcher for NoticingLauncher {
        fn launch(
            &self,
            _image: &BootImage,
            _settings: &EffectiveSettings,
            _vuc_traffic: Arc<Traffic>,
            _cancel: &Stop,
        ) -> Result<Box<dyn Machine>, MachineError> {
            let mut machine = FakeMachine::new(Arc::default());
            machine.coding =
                Some(CodingReport { catalogue: Catalogue::new(), ignored: vec!["old".into()] });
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
        fn launch(
            &self,
            _image: &BootImage,
            _settings: &EffectiveSettings,
            _vuc_traffic: Arc<Traffic>,
            _cancel: &Stop,
        ) -> Result<Box<dyn Machine>, MachineError> {
            self.gate.lock().unwrap().recv().unwrap();
            Ok(Box::new(FakeMachine::new(Arc::clone(&self.stopped))))
        }
    }

    /// A session whose launches wait for the returned gate; and the launched machine's stop flag.
    fn gated_session() -> (TestSession, mpsc::Sender<()>, Arc<AtomicBool>) {
        let (open, gate) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let launcher =
            GatedLauncher { gate: std::sync::Mutex::new(gate), stopped: Arc::clone(&stopped) };
        (TestSession::new(launcher), open, stopped)
    }

    /// A session with a machine folder of its own, removed with it.
    struct TestSession {
        session: Session,
        machine_dir: PathBuf,
    }

    impl TestSession {
        fn new(launcher: impl Launcher + 'static) -> Self {
            Self::with(Arc::default(), launcher)
        }

        fn with(firmware: Arc<FakeFirmware>, launcher: impl Launcher + 'static) -> Self {
            static SESSIONS: std::sync::atomic::AtomicUsize =
                std::sync::atomic::AtomicUsize::new(0);
            let n = SESSIONS.fetch_add(1, Ordering::SeqCst);
            let machine_dir =
                std::env::temp_dir().join(format!("nactwin-session-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&machine_dir);
            TestSession { session: Self::open(&firmware, launcher, &machine_dir), machine_dir }
        }

        /// A session for the machine at `machine_dir`, as the app starts it.
        fn open(
            firmware: &Arc<FakeFirmware>,
            launcher: impl Launcher + 'static,
            machine_dir: &Path,
        ) -> Session {
            let (record, cache) = (Record::new(machine_dir), machine_dir.join("cache"));
            let identity = IdentityStore::new(&cache);
            Session::new(firmware.clone(), Arc::new(launcher), cache, record, identity, || {})
        }
    }

    impl std::ops::Deref for TestSession {
        type Target = Session;
        fn deref(&self) -> &Session {
            &self.session
        }
    }

    impl std::ops::DerefMut for TestSession {
        fn deref_mut(&mut self) -> &mut Session {
            &mut self.session
        }
    }

    impl Drop for TestSession {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.machine_dir);
        }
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
            vnc: "127.0.0.1:1".parse().unwrap(),
            qmp: None,
            shell: None,
            serial: None,
            serial_log: None,
            vuc: None,
            touch: None,
            position: None,
            usb_gadget: None,
        }
    }

    fn session() -> TestSession {
        TestSession::new(FakeLauncher)
    }

    #[test]
    fn replacing_an_identical_catalogue_keeps_the_same_revision() {
        let mut s = session();
        let report = || CodingReport { catalogue: Catalogue::new(), ignored: Vec::new() };
        s.replace_catalogue(Some(report()));
        let revision = s.coding_revision();
        s.replace_catalogue(Some(report()));
        assert_eq!(s.coding_revision(), revision);
    }

    #[test]
    fn an_ignored_key_is_reported_once_per_session() {
        let mut s = session();
        for _ in 0..2 {
            s.replace_catalogue(Some(CodingReport {
                catalogue: Catalogue::new(),
                ignored: vec!["old".into()],
            }));
        }
        assert_eq!(s.notices().iter().filter(|n| n.text.contains("coding old")).count(), 1);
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

        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        assert_eq!(
            s.phase(),
            &Phase::Running { endpoints: endpoints(), version: Some("fw.tar".into()) }
        );
        assert_eq!(s.notices().iter().filter(|n| n.is_error).count(), 1);
        assert!(!s.can_boot());

        s.shutdown(ShutdownMode::PoweredOff);
        assert!(matches!(s.phase(), Phase::SwitchingOff { .. }), "the firmware shuts down");
        assert!(s.phase().endpoints().is_some(), "its screens still show");
        assert!(!s.can_boot(), "the machine is still stopping");
        poll_until(&mut s, Session::can_boot);
        assert_eq!(s.phase(), &Phase::Stopped { reason: "switched off".into() }, "off stays off");
    }

    #[test]
    fn external_display_with_firmware_files_never_waits_for_a_local_announcement() {
        let mut s = TestSession::new(crate::machine::ExternalLauncher::new(endpoints()));
        s.add_files(["fw.tar".into()]);
        s.power_on();
        poll_until(&mut s, Session::is_running);
        assert_eq!(s.startup(), None);
    }

    #[test]
    fn what_the_launch_reports_is_shown_once() {
        let mut s = TestSession::new(NoticingLauncher);
        s.add_files(["fw.tar".into()]);
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        assert!(s.catalogue().is_some());
        let reset = Notice { text: "The unit's eMMC was reset".into(), is_error: false };
        assert_eq!(s.notices().iter().filter(|n| **n == reset).count(), 1);
    }

    #[test]
    fn firmware_arriving_with_the_power_on_boots() {
        let mut s = session();
        s.power_on();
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
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        s.shutdown(ShutdownMode::PoweredOff);
        s.power_on();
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

    /// Boots what the session has, until the machine has installed it, and switches it off.
    fn install(s: &mut Session) {
        s.power_on();
        poll_until(s, |s| s.unit.as_ref().is_some_and(|unit| unit.installing.is_none()));
        s.shutdown(ShutdownMode::PoweredOff);
        poll_until(s, Session::can_boot);
    }

    #[test]
    fn an_installed_firmware_boots_without_its_package() {
        let mut s = session();
        assert_eq!(s.plan(), &Plan::NoFirmware);
        s.add_files(["fw.tar".into(), "map.tar".into()]);
        poll_until(&mut s, |s| !s.is_inspecting());
        install(&mut s);
        let installed = s.installed().clone();
        assert_eq!(installed.to_string(), "firmware update fw.tar, map update map.tar");
        assert_eq!(s.media(), &MediaSet::default(), "the dropped files are installed now");

        // The app starts again, nothing dropped: like the car, it boots what is installed.
        let firmware = Arc::default();
        let mut again = TestSession::open(&firmware, FakeLauncher, &s.machine_dir);
        assert_eq!(again.installed(), &installed);
        assert!(again.can_boot());
        again.power_on();
        poll_until(&mut again, |s| matches!(s.phase(), Phase::Running { .. }));
        let Phase::Running { version, .. } = again.phase() else { unreachable!() };
        assert_eq!(version.as_deref(), Some("fw.tar"));
    }

    #[test]
    fn a_dropped_carplay_identity_is_kept_and_checked_once_all_its_files_are_in() {
        use nac_mfi::software::testing;
        let mut s = session();
        std::fs::create_dir_all(&s.machine_dir).unwrap();
        let drop_files = |s: &mut TestSession, files: &[(&str, &[u8])]| {
            let before = s.notices().len();
            let paths = files.iter().map(|(name, bytes)| {
                let path = s.machine_dir.join(name);
                std::fs::write(&path, bytes).unwrap();
                path
            });
            let paths: Vec<_> = paths.collect();
            s.add_files(paths);
            poll_until(s, |s| !s.is_inspecting());
            let notices = s.notices()[before..].to_vec();
            let [notice] = &notices[..] else { panic!("one notice: {notices:?}") };
            (notice.text.clone(), notice.is_error)
        };
        let (ours, other) = (testing::ec(), testing::ec());
        let (text, is_error) = drop_files(&mut s, &[("a", &ours.pkcs8)]);
        assert_eq!(text, "CarPlay key stored; its certificate (PKCS#7) is missing");
        assert!(!is_error);
        let (text, is_error) = drop_files(&mut s, &[("b", &other.pkcs7)]);
        assert_eq!(
            text,
            "CarPlay identity: the private key and the certificate don't belong together. Nothing \
             was stored or replaced."
        );
        assert!(is_error);
        let (text, is_error) = drop_files(&mut s, &[("a", &other.pkcs8), ("b", &other.pkcs7)]);
        assert!(text.starts_with("CarPlay key (EC P-256) and certificate stored"), "{text}");
        assert!(!is_error);
        assert_eq!(s.media(), &MediaSet::default());
    }

    #[test]
    fn a_dropped_update_is_recorded_once_installed_the_same_again_changes_nothing() {
        let mut s = session();
        s.add_files(["fw.tar".into()]);
        poll_until(&mut s, |s| !s.is_inspecting());
        install(&mut s);

        s.add_files(["fw2.tar".into()]);
        poll_until(&mut s, |s| !s.is_inspecting());
        let old_cache = s.machine_dir.join("cache/firmware/fw.tar");
        std::fs::create_dir_all(&old_cache).unwrap();
        let installed_firmware = |s: &Session| s.installed().firmware.as_ref().unwrap().file_name();
        assert_eq!(installed_firmware(&s), "fw.tar", "not yet installed");
        install(&mut s);
        assert_eq!(installed_firmware(&s), "fw2.tar");
        assert!(!old_cache.exists(), "the replaced firmware's cache is gone");

        s.add_files(["fw2.tar".into()]);
        poll_until(&mut s, |s| !s.is_inspecting());
        let notice = &s.notices().last().unwrap().text;
        assert!(notice.ends_with("(already installed)"), "{notice}");
    }

    #[test]
    fn a_unit_that_hasnt_finished_installing_keeps_its_record() {
        let mut s = TestSession::new(crate::machine::ExternalLauncher::new(endpoints()));
        s.add_files(["fw.tar".into()]);
        poll_until(&mut s, Session::can_boot);
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        s.poll();
        assert_eq!(s.installed(), &MediaSet::default());
        assert!(!s.machine_dir.join("installed.json").exists());
    }

    #[test]
    fn a_firmware_whose_cache_is_gone_needs_its_package_again() {
        let firmware = Arc::new(FakeFirmware::default());
        let mut s = TestSession::with(Arc::clone(&firmware), FakeLauncher);
        std::fs::create_dir_all(&s.machine_dir).unwrap();
        let package = s.machine_dir.join("fw.tar");
        std::fs::write(&package, "package").unwrap();
        s.add_files([package.clone()]);
        poll_until(&mut s, |s| !s.is_inspecting());
        install(&mut s);
        std::fs::remove_file(&package).unwrap();

        firmware.cache_gone.store(true, Ordering::SeqCst);
        s.poll();
        let Plan::PackagesNeeded(needed) = s.plan() else { panic!("{:?}", s.plan()) };
        assert_eq!(needed, &[s.installed().firmware.clone().unwrap()]);
        assert!(!s.can_boot(), "never boots something half-prepared");

        std::fs::write(&package, "package").unwrap();
        s.add_files([package.clone()]);
        poll_until(&mut s, Session::can_boot);
        std::fs::remove_file(&package).unwrap();
    }

    #[test]
    fn updated_settings_are_passed_to_the_next_launch() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<EffectiveSettings>::new()));
        struct RecordingLauncher(Arc<std::sync::Mutex<Vec<EffectiveSettings>>>);
        impl Launcher for RecordingLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                _cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                self.0.lock().unwrap().push(settings.clone());
                Ok(Box::new(FakeMachine::new(Arc::default())))
            }
        }
        let mut s = TestSession::new(RecordingLauncher(Arc::clone(&seen)));
        let custom = EffectiveSettings {
            coding: Default::default(),
            place: crate::settings::Place::new(53.55, 9.99, 10.0).unwrap(),
            radio_sound: crate::settings::RadioSound::Off,
            road_traffic: false,
            watchdog: nac_vuc::config::Watchdog::Log,
            wifi: nac_csr::wifi::Network::default(),
        };
        s.set_settings(custom.clone());
        s.add_files(["fw.tar".into()]);
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        assert_eq!(seen.lock().unwrap().as_slice(), &[custom]);
    }

    #[test]
    fn force_stop_calls_force_stop_directly_without_calling_stop_first() {
        let stopped = Arc::new(AtomicBool::new(false));
        let force_stopped = Arc::new(AtomicBool::new(false));
        struct TrackingMachine {
            endpoints: Endpoints,
            stopped: Arc<AtomicBool>,
            force_stopped: Arc<AtomicBool>,
        }
        impl Machine for TrackingMachine {
            fn endpoints(&self) -> &Endpoints {
                &self.endpoints
            }
            fn state(&mut self) -> MachineState {
                if self.force_stopped.load(Ordering::SeqCst) {
                    MachineState::Exited { reason: "closed".into() }
                } else {
                    MachineState::Running
                }
            }
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
            }
            fn force_stop(&mut self) {
                self.force_stopped.store(true, Ordering::SeqCst);
            }
        }
        struct TrackingLauncher(Arc<AtomicBool>, Arc<AtomicBool>);
        impl Launcher for TrackingLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                _settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                _cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                Ok(Box::new(TrackingMachine {
                    endpoints: endpoints(),
                    stopped: Arc::clone(&self.0),
                    force_stopped: Arc::clone(&self.1),
                }))
            }
        }

        let mut s =
            TestSession::new(TrackingLauncher(Arc::clone(&stopped), Arc::clone(&force_stopped)));
        s.add_files(["fw.tar".into()]);
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));

        s.force_stop();
        assert!(force_stopped.load(Ordering::SeqCst));
        assert!(!stopped.load(Ordering::SeqCst), "force_stop must not go through stop()");
    }

    #[test]
    fn dropping_session_cancels_a_stalled_launch_promptly() {
        use nac_link::Deadline;

        struct StalledLauncher {
            entered: mpsc::Sender<()>,
            cancelled: Arc<AtomicBool>,
        }
        impl Launcher for StalledLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                _settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                let _ = self.entered.send(());
                let _ = Deadline::after(Duration::from_secs(30))
                    .with_stop(cancel)
                    .sleep(Duration::from_secs(30));
                self.cancelled.store(cancel.is_stopped(), Ordering::SeqCst);
                Err(MachineError::Launch("cancelled".into()))
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut s = TestSession::new(StalledLauncher {
            entered: entered_tx,
            cancelled: Arc::clone(&cancelled),
        });
        boot_until_launching(&mut s);
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("launch started");

        let dropping = Instant::now();
        drop(s);
        assert!(dropping.elapsed() < WIND_DOWN_TIMEOUT, "drop hung: {:?}", dropping.elapsed());
        assert!(cancelled.load(Ordering::SeqCst), "launch should observe cancel Stop");
    }

    #[test]
    fn force_stop_during_launch_calls_force_stop_on_late_machine() {
        use std::sync::Mutex;

        struct LateMachine {
            endpoints: Endpoints,
            stopped: Arc<AtomicBool>,
            force_stopped: Arc<AtomicBool>,
        }
        impl Machine for LateMachine {
            fn endpoints(&self) -> &Endpoints {
                &self.endpoints
            }
            fn state(&mut self) -> MachineState {
                if self.force_stopped.load(Ordering::SeqCst) {
                    MachineState::Exited { reason: "closed".into() }
                } else {
                    MachineState::Running
                }
            }
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
            }
            fn force_stop(&mut self) {
                self.force_stopped.store(true, Ordering::SeqCst);
            }
        }
        struct LateLauncher {
            entered: mpsc::Sender<()>,
            release: Mutex<mpsc::Receiver<()>>,
            stopped: Arc<AtomicBool>,
            force_stopped: Arc<AtomicBool>,
        }
        impl Launcher for LateLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                _settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                _cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                let _ = self.entered.send(());
                let _ = self.release.lock().unwrap().recv_timeout(Duration::from_secs(5));
                Ok(Box::new(LateMachine {
                    endpoints: endpoints(),
                    stopped: Arc::clone(&self.stopped),
                    force_stopped: Arc::clone(&self.force_stopped),
                }))
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let force_stopped = Arc::new(AtomicBool::new(false));
        let mut s = TestSession::new(LateLauncher {
            entered: entered_tx,
            release: Mutex::new(release_rx),
            stopped: Arc::clone(&stopped),
            force_stopped: Arc::clone(&force_stopped),
        });
        boot_until_launching(&mut s);
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("launch started");

        // Escalate cut_power -> force_stop while the launch is finishing, then let the machine
        // arrive: Session::handle must invoke force_stop(), not graceful stop().
        s.cut_power();
        s.force_stop();
        let _ = release_tx.send(());
        poll_until(&mut s, |s| !s.has_machine_work());
        assert!(force_stopped.load(Ordering::SeqCst), "late machine must be force-stopped");
        assert!(!stopped.load(Ordering::SeqCst), "late machine must not fall back to stop()");
    }

    #[test]
    fn shutdown_modes_and_cancel_launch_behave_consistently() {
        let shutdowns = Arc::new(std::sync::Mutex::new(Vec::<ShutdownMode>::new()));
        struct ShutdownLauncher(Arc<std::sync::Mutex<Vec<ShutdownMode>>>);
        impl Launcher for ShutdownLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                _settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                _cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                Ok(Box::new(FakeMachine::recording(Arc::default(), Arc::clone(&self.0))))
            }
        }

        // Fast shutdown transitions Running -> SwitchingOff and ignores duplicate PoweredOff.
        let mut s = TestSession::new(ShutdownLauncher(Arc::clone(&shutdowns)));
        s.add_files(["fw.tar".into()]);
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        assert!(s.has_machine_work());

        // cancel_launch leaves a running machine alive.
        s.cancel_launch();
        assert!(matches!(s.phase(), Phase::Running { .. }));
        assert!(s.has_machine_work());

        // Normal from Running forwards ShutdownMode::Normal cleanly.
        s.shutdown(ShutdownMode::Normal);
        assert!(matches!(s.phase(), Phase::SwitchingOff { .. }));
        assert_eq!(shutdowns.lock().unwrap().as_slice(), &[ShutdownMode::Normal]);
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Stopped { .. }));
        assert!(!s.has_machine_work());

        // Fast from Running enters SwitchingOff and ignores a follow-up PoweredOff.
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        s.shutdown(ShutdownMode::Fast);
        assert!(matches!(s.phase(), Phase::SwitchingOff { .. }));
        // A second shutdown (e.g. PoweredOff arriving while SwitchingOff) does not force-stop.
        s.shutdown(ShutdownMode::PoweredOff);
        assert!(matches!(s.phase(), Phase::SwitchingOff { .. }));
        assert_eq!(
            shutdowns.lock().unwrap().as_slice(),
            &[ShutdownMode::Normal, ShutdownMode::Fast]
        );
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Stopped { .. }));
        assert!(!s.has_machine_work());

        // PoweredOff from Running forwards ShutdownMode::PoweredOff cleanly.
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        s.shutdown(ShutdownMode::PoweredOff);
        assert!(matches!(s.phase(), Phase::SwitchingOff { .. }));
        assert_eq!(
            shutdowns.lock().unwrap().as_slice(),
            &[ShutdownMode::Normal, ShutdownMode::Fast, ShutdownMode::PoweredOff]
        );
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Stopped { .. }));

        // cancel_launch stops a Preparing session before it launches.
        let mut slow = TestSession::new(FakeLauncher);
        slow.add_files(["fw-slow.tar".into()]);
        slow.power_on();
        poll_until(&mut slow, |s| matches!(s.phase(), Phase::Preparing(_)));
        slow.cancel_launch();
        assert!(!slow.is_powered());
        assert!(matches!(slow.phase(), Phase::Stopped { .. }));

        // cancel_launch while SwitchingOff cancels a queued power_on without force-stopping.
        let mut s2 = TestSession::new(ShutdownLauncher(Arc::clone(&shutdowns)));
        s2.add_files(["fw.tar".into()]);
        s2.power_on();
        poll_until(&mut s2, |s| matches!(s.phase(), Phase::Running { .. }));
        s2.shutdown(ShutdownMode::PoweredOff);
        assert!(matches!(s2.phase(), Phase::SwitchingOff { .. }));
        s2.power_on();
        assert!(s2.is_powered());
        s2.cancel_launch();
        assert!(!s2.is_powered());
        assert!(matches!(s2.phase(), Phase::SwitchingOff { .. }));
        poll_until(&mut s2, |s| matches!(s.phase(), Phase::Stopped { .. }));
        s2.poll();
        assert!(matches!(s2.phase(), Phase::Stopped { .. }), "must not reboot after cancel_launch");
    }

    #[test]
    fn power_on_reboots_after_unexpected_exit_or_launch_failure() {
        let exit_flag = Arc::new(AtomicBool::new(false));
        let fail_launch = Arc::new(AtomicBool::new(true));

        struct ControllableMachine {
            exited: Arc<AtomicBool>,
        }
        impl Machine for ControllableMachine {
            fn endpoints(&self) -> &Endpoints {
                static ENDPOINTS: std::sync::OnceLock<Endpoints> = std::sync::OnceLock::new();
                ENDPOINTS.get_or_init(|| Endpoints {
                    vnc: "127.0.0.1:1".parse().unwrap(),
                    qmp: None,
                    shell: None,
                    serial: None,
                    serial_log: None,
                    vuc: None,
                    touch: None,
                    position: None,
                    usb_gadget: None,
                })
            }
            fn take_console(&mut self) -> Option<std::net::TcpStream> {
                None
            }
            fn take_notices(&mut self) -> Vec<String> {
                Vec::new()
            }
            fn telematics_box(&self) -> Option<nac_atb::Control> {
                None
            }
            fn install_complete(&mut self) -> bool {
                false
            }
            fn state(&mut self) -> MachineState {
                if self.exited.load(Ordering::SeqCst) {
                    MachineState::Exited { reason: "crashed".into() }
                } else {
                    MachineState::Running
                }
            }
            fn shutdown(&mut self, _mode: ShutdownMode) {
                self.exited.store(true, Ordering::SeqCst);
            }
            fn stop(&mut self) {
                self.exited.store(true, Ordering::SeqCst);
            }
        }
        struct FlakyLauncher {
            fail: Arc<AtomicBool>,
            exited: Arc<AtomicBool>,
        }
        impl Launcher for FlakyLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                _settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                _cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                if self.fail.swap(false, Ordering::SeqCst) {
                    return Err(MachineError::Launch("boom".into()));
                }
                self.exited.store(false, Ordering::SeqCst);
                Ok(Box::new(ControllableMachine { exited: Arc::clone(&self.exited) }))
            }
        }

        let mut s = TestSession::new(FlakyLauncher {
            fail: Arc::clone(&fail_launch),
            exited: Arc::clone(&exit_flag),
        });
        s.add_files(["fw.tar".into()]);
        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Failed { .. }));
        assert!(!s.is_powered(), "Failed clears powered so next power_on boots");

        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));

        // Unexpected exit while still powered (e.g. QEMU exits in VisualOff).
        exit_flag.store(true, Ordering::SeqCst);
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Stopped { .. }));
        assert!(!s.is_powered(), "Exited clears powered so next power_on boots");

        s.power_on();
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));

        // Queued shutdown-then-wake reboot preserves `is_powered() == true` across Exited.
        s.shutdown(ShutdownMode::PoweredOff);
        s.power_on();
        assert!(s.is_powered());
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Running { .. }));
        assert!(s.is_powered(), "queued reboot must stay powered into the restarted session");
    }

    #[test]
    fn wheel_geometry_hands_out_once_per_boot_and_move_car_works_while_unit_exists() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct CarSpy {
            exited: Arc<AtomicBool>,
            moves: Arc<AtomicUsize>,
            coding: Option<CodingReport>,
        }
        impl Machine for CarSpy {
            fn endpoints(&self) -> &Endpoints {
                static EP: std::sync::OnceLock<Endpoints> = std::sync::OnceLock::new();
                EP.get_or_init(|| Endpoints {
                    vnc: "127.0.0.1:1".parse().unwrap(),
                    qmp: None,
                    shell: None,
                    serial: None,
                    serial_log: None,
                    vuc: None,
                    touch: None,
                    position: None,
                    usb_gadget: None,
                })
            }
            fn take_console(&mut self) -> Option<std::net::TcpStream> {
                None
            }
            fn take_coding(&mut self) -> Option<CodingReport> {
                self.coding.take()
            }
            fn take_notices(&mut self) -> Vec<String> {
                Vec::new()
            }
            fn telematics_box(&self) -> Option<nac_atb::Control> {
                None
            }
            fn place(&self) -> Option<crate::settings::Place> {
                Some(crate::settings::Place::DEFAULT)
            }
            fn move_car(&mut self, _fix: nac_gnss::fix::Fix, _sky_open: bool) {
                self.moves.fetch_add(1, Ordering::SeqCst);
            }
            fn install_complete(&mut self) -> bool {
                false
            }
            fn state(&mut self) -> MachineState {
                if self.exited.load(Ordering::SeqCst) {
                    MachineState::Exited { reason: "stopped".into() }
                } else {
                    MachineState::Running
                }
            }
            fn shutdown(&mut self, _mode: ShutdownMode) {}
            fn stop(&mut self) {
                self.exited.store(true, Ordering::SeqCst);
            }
        }
        struct SpyLauncher {
            exited: Arc<AtomicBool>,
            moves: Arc<AtomicUsize>,
        }
        impl Launcher for SpyLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                _settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                _cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                self.exited.store(false, Ordering::SeqCst);
                let mut catalogue = Catalogue::new();
                for (key, car) in [
                    ("ERG_OVIP_ATT_DG_WHEEL_DIAMETER", "019d"),
                    ("ERG_OVIP_ATT_DG_TICKS_REVOLUTION", "30"),
                    ("ERG_OVIP_ATT_DG_VHL_WIDTH", "0626"),
                ] {
                    catalogue.insert(
                        key.into(),
                        nac_image::factory::CodingEntry {
                            car: car.into(),
                            factory: car.into(),
                            flag: false,
                            group: "wheel",
                        },
                    );
                }
                Ok(Box::new(CarSpy {
                    exited: Arc::clone(&self.exited),
                    moves: Arc::clone(&self.moves),
                    coding: Some(CodingReport { catalogue, ignored: Vec::new() }),
                }))
            }
        }

        let exited = Arc::new(AtomicBool::new(false));
        let moves = Arc::new(AtomicUsize::new(0));
        let mut s = TestSession::new(SpyLauncher {
            exited: Arc::clone(&exited),
            moves: Arc::clone(&moves),
        });
        s.add_files(["fw.tar".into()]);
        s.power_on();
        poll_until(&mut s, |s| s.is_running());

        assert_eq!(s.take_wheel_geometry(), Some(crate::bsi::WheelGeometry::default()));
        assert_eq!(s.take_wheel_geometry(), None, "wheel geometry handed out once per launch");

        s.move_car(nac_gnss::fix::Fix::PARKED, true);
        assert_eq!(moves.load(Ordering::SeqCst), 1);

        // Shutdown keeps the unit alive so closing can still park the GNSS receiver.
        s.shutdown(ShutdownMode::Normal);
        s.move_car(nac_gnss::fix::Fix::PARKED, true);
        assert_eq!(moves.load(Ordering::SeqCst), 2);

        // Editing wheel coding and rebooting picks up the edited geometry on the next launch even
        // though the firmware's coding catalogue itself did not change.
        exited.store(true, Ordering::SeqCst);
        poll_until(&mut s, |s| matches!(s.phase(), Phase::Stopped { .. }));
        let mut edited = EffectiveSettings::default();
        edited.coding.insert("ERG_OVIP_ATT_DG_WHEEL_DIAMETER".into(), "028a".into()); // 650 mm
        s.set_settings(edited);
        s.power_on();
        poll_until(&mut s, |s| s.is_running());
        assert_eq!(
            s.take_wheel_geometry(),
            Some(crate::bsi::WheelGeometry { diameter_mm: 650, ticks_per_rev: 48, track_mm: 1574 })
        );
        s.move_car(nac_gnss::fix::Fix::PARKED, true);
        assert_eq!(moves.load(Ordering::SeqCst), 3);
    }
}
