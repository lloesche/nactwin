//! The window: the cockpit in the middle, a status bar below, a sidebar with everything the app
//! has to say (the head unit's state, settings, logs, input, files). The cockpit shows only what
//! the car would, plus a laptop on the head unit's serial console; START/STOP powers the head
//! unit. Ties the session (files → boot image → machine), the display and console connections
//! and the dashboard together.

mod status_bar;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use nac_lvds::host::TouchLink;
use nac_lvds::panel::Finger;

use eframe::egui::{
    self, Color32, Context, Panel, Stroke, TextureHandle, Ui, ViewportCommand, vec2,
};

use self::status_bar::{StatusBar, drop_overlay};
use crate::activity::{Board, Monitor, Sources};
use crate::bsi::{Bsi, BsiUpdate, DrivingCommand, PowerDemand};
use crate::console::{GridSize, SerialLink};
use crate::dashboard::{ClusterVideo, Dashboard, Displays, Video};
use crate::display::{self, Display};
use crate::events::{
    self, EventLog, InputEvent, InputReceiver, InputSender, Key, KeyAction, PanelKey, Touch,
    TouchPhase, Unit,
};
use crate::machine::ShutdownMode;
use crate::net::Status;
use crate::route::Route;
use crate::screenshot::Screenshot;
use crate::session::{Phase, Session};
use crate::settings::{Place, UserSettings};
use crate::sidebar::{DisplayInfo, RouteCommand, Sidebar, SidebarAction, SidebarView};
use crate::ssh::{SshExecutor, SshForward};
use crate::usb::{Target as UsbTarget, UsbPassthrough};
use crate::vnc::{self, VncClient};
use crate::vuc::{VucSession, VucStatus};

use nac_usb::CarPlay;
use nac_vuc::can::{ClusterDisplayMode, DriveButton, VehicleSettings};
use nac_vuc::protocol::HostMessage;

pub use crate::sidebar::FolderOpener;

/// How the app was started.
pub struct Config {
    /// Files to load right away (e.g. dropped onto the executable).
    pub files: Vec<PathBuf>,
    /// Connect to this display right away, without booting anything.
    pub attach: Option<SocketAddr>,
    /// Connect to this serial console right away (with `attach`).
    pub attach_console: Option<SocketAddr>,
    /// Send touches to this touch link (with `attach`).
    pub attach_touch: Option<SocketAddr>,
    /// Connect to this VUC link (with `attach`).
    pub attach_vuc: Option<SocketAddr>,
    /// Start with the serial console enlarged over the cockpit.
    pub enlarge_console: bool,
    /// The car has a telematics box: its roof panel is shown (machines started here get the
    /// box, see the launcher).
    pub telematics_box: bool,
    /// Show CAN turn-by-turn guidance in the cluster map pane when no live LVDS2 picture is shown.
    pub cluster_guidance: bool,
    /// Press START at the start: the head unit boots once its firmware is read.
    pub start: bool,
    pub screenshot: Option<crate::cli::Screenshot>,
    /// Data folder holding `settings.json` and `logs/`.
    pub data_dir: PathBuf,
    /// Machine folder holding the emulator's own logs and images (`machines/<name>/`).
    pub machine_dir: PathBuf,
    /// Persisted user settings and any one-run CLI overrides.
    pub settings: UserSettings,
}

pub struct NactwinApp {
    session: Session,
    sidebar: Sidebar,
    weather: crate::weather::Weather,
    /// Place used for outside weather lookups: starts at the car's initial origin and updates on
    /// each [`RouteCommand`], rather than staying at the machine's boot place or following live
    /// driving position.
    weather_place: Place,
    attach: Option<SocketAddr>,
    attach_console: Option<SocketAddr>,
    attach_touch: Option<SocketAddr>,
    attach_vuc: Option<SocketAddr>,
    /// The car has a telematics box (false under `--no-atb`).
    telematics_box: bool,
    display: Option<Display>,
    /// The serial line to the machine's console, kept after the machine stops so its last
    /// words stay readable.
    console: Option<SerialLink>,
    dashboard: Dashboard,
    /// Simulated vehicle / BSI (ignition, doors, central lock, power save, comfort CAN sleep).
    vehicle: Bsi,
    input: InputSender,
    input_rx: InputReceiver,
    log: EventLog,
    /// The touchscreen's link to the machine: touches on the cockpit's screen go to the unit.
    touchscreen: Option<TouchLink>,
    /// The live VUC session (BSI power signals, keys, wheels, cluster CAN state, lifecycle mode,
    /// and watchdog reports) while the machine runs.
    controls: VucSession,
    /// Latest greet snapshot read by the VUC link thread whenever the guest connects or reconnects.
    vuc_sync: Arc<Mutex<Vec<HostMessage>>>,
    /// Last cluster display mode sent to the VUC and display outputs.
    last_cluster_display: ClusterDisplayMode,
    /// The console terminal's size as last reported to the unit.
    console_size: Option<GridSize>,
    /// The devices' activity: what reads it, and the lights it makes.
    activity: Monitor,
    lights: Board,
    /// The folder of the pairings with iPhones (`nac-iphone`).
    pairings: PathBuf,
    /// Physical host USB devices bridged to the running machine.
    usb: UsbPassthrough,
    /// Runtime SSH port forwarding managed through QEMU's monitor (QMP).
    ssh: SshForward,
    screenshot: Option<Screenshot>,
    /// Tracks window-close interception: first close shuts down cleanly, second forces kill.
    closing: Closing,
}

/// The longest pause between two logic ticks, whether the window is drawn or not: machine state,
/// weather and timeouts are polled, and spinners and the clock need an occasional frame.
const HEARTBEAT: Duration = Duration::from_millis(500);

/// How often the window repaints while waiting for the emulator worker to finish shutting down.
const CLOSE_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Room for a 24-point expand button and a four-point margin on each side.
const SIDEBAR_STRIP_WIDTH: f32 = 32.0;

/// How the app is handling a request to close its window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Closing {
    #[default]
    Open,
    /// First close intercepted: waiting for the machine worker to finish switching off.
    ShuttingDown,
    /// Shutdown done or force-closed: let the next close pass through without `CancelClose`.
    AllowClose,
}

impl NactwinApp {
    pub fn new(ctx: &Context, mut session: Session, config: Config) -> Self {
        style(ctx);
        session.set_settings(config.settings.effective());
        session.add_files(config.files);
        let pairings = config.data_dir.join("pairings");
        let sidebar = Sidebar::new(config.data_dir, config.machine_dir, config.settings);
        let mut dashboard = Dashboard::new(ctx, config.telematics_box);
        dashboard.cluster_guidance = config.cluster_guidance;
        let mut vehicle = Bsi::default();
        let saved = sidebar.settings().saved();
        dashboard.laptop_closed = saved.laptop_closed;
        vehicle.restore_switches(saved.driving_aids, saved.vehicle_settings);
        vehicle.set_clock_offset(saved.clock_offset_minutes);
        vehicle.set_language(saved.language);
        vehicle.set_outside_temperature(saved.fixed_temperature);
        // The car's place belongs to the car: set once at app start (saved place, --place, or
        // the bundled Hamburg loop start) and updated only on explicit route/place commands.
        let weather_place = if sidebar.settings().has_custom_place() {
            let place = sidebar.settings().effective().place;
            let _ = vehicle.set_free_driving_place(place);
            place
        } else {
            let route = Route::hamburg_loop();
            let start = route.start_fix();
            let _ = vehicle.set_route(route);
            Place::new(start.latitude, start.longitude, start.altitude).unwrap_or(Place::DEFAULT)
        };
        // A unit attached to or launched with `--start` is running, so the car is unlocked and
        // ignition is on; interactive sessions otherwise start parked and centrally locked.
        if config.start || config.attach.is_some() {
            vehicle.set_ignition(true);
        }
        if config.attach.is_none() && config.start {
            session.power_on();
        }
        dashboard.console_enlarged = config.enlarge_console;
        let (input, input_rx) = events::channel();
        let mut app = NactwinApp {
            session,
            sidebar,
            weather: Default::default(),
            weather_place,
            attach: config.attach,
            attach_console: config.attach_console,
            attach_touch: config.attach_touch,
            attach_vuc: config.attach_vuc,
            telematics_box: config.telematics_box,
            display: None,
            console: None,
            dashboard,
            vehicle,
            input,
            input_rx,
            log: EventLog::new(200),
            touchscreen: None,
            controls: VucSession::default(),
            vuc_sync: Arc::new(Mutex::new(Vec::new())),
            last_cluster_display: ClusterDisplayMode::default(),
            console_size: None,
            activity: {
                let ctx = ctx.clone();
                Monitor::spawn(move || ctx.request_repaint())
            },
            lights: Board::default(),
            pairings,
            usb: {
                let ctx = ctx.clone();
                UsbPassthrough::spawn(move || ctx.request_repaint())
            },
            ssh: {
                let ctx = ctx.clone();
                SshForward::new(move || ctx.request_repaint())
            },
            screenshot: config
                .screenshot
                .map(|s| Screenshot::new(s.path, s.after_secs, Instant::now())),
            closing: Closing::Open,
        };
        app.last_cluster_display = app.cluster_display_mode();
        app
    }

    /// Replaces the default file-manager opener (for headless tests).
    pub fn with_folder_opener(mut self, opener: FolderOpener) -> Self {
        self.sidebar.set_folder_opener(opener);
        self
    }

    /// Replaces the QMP executor used by runtime SSH forwarding (for headless tests).
    pub fn with_ssh_executor(mut self, exec: SshExecutor) -> Self {
        self.ssh.set_executor(exec);
        self
    }

    /// The current user settings model (persisted settings and one-run CLI overrides).
    pub fn settings(&self) -> &UserSettings {
        self.sidebar.settings()
    }

    /// The simulated vehicle / BSI state (shared with the cluster and VUC link).
    pub fn vehicle(&self) -> &crate::bsi::Bsi {
        &self.vehicle
    }

    /// The display to show: the running machine's, or the one given to attach to.
    fn display_target(&self) -> Option<SocketAddr> {
        match self.session.phase().endpoints() {
            Some(endpoints) => Some(endpoints.vnc),
            None => self.attach,
        }
    }

    fn cluster_display_mode(&self) -> ClusterDisplayMode {
        let cluster = self.controls.cluster();
        self.dashboard.cluster_display_mode(self.vehicle.upper_display(), cluster.as_ref())
    }

    fn touchscreen_on(&self) -> bool {
        display::touchscreen_on(
            self.touchscreen.as_ref().and_then(TouchLink::display_on),
            self.controls.status().mode,
        )
    }

    /// Keeps the display connection on the machine's: a new machine gets a new connection.
    fn update_display(&mut self, ctx: &Context) {
        let target = self.display_target();
        if self.display.as_ref().map(|d| d.client.addr()) != target {
            let cluster_mode = self.cluster_display_mode();
            self.display = target.map(|addr| {
                let ctx = ctx.clone();
                Display::new(VncClient::spawn(addr, move || ctx.request_repaint()), cluster_mode)
            });
        }
    }

    /// Uploads what the machine has drawn since the last frame.
    fn refresh_display(&mut self, ctx: &Context) {
        let touchscreen_on = self.touchscreen_on();
        if let Some(display) = &mut self.display {
            display.refresh(ctx, touchscreen_on);
        }
    }

    /// The console to show: the running machine's, or the one given to attach to.
    fn console_target(&self) -> Option<SocketAddr> {
        match self.session.phase().endpoints() {
            Some(endpoints) => endpoints.serial,
            None => self.attach_console,
        }
    }

    /// Keeps the serial line on the machine's console: a new machine gets a new line, starting
    /// with the connection made before its guest ran; a stopped machine's line is closed.
    fn update_console(&mut self, ctx: &Context) {
        let repaint = || {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let fresh = self.session.take_console();
        match (self.console_target(), &mut self.console) {
            (Some(addr), _) if fresh.is_some() => {
                self.console = Some(SerialLink::spawn(addr, fresh, repaint()));
            }
            (Some(addr), Some(link)) if link.addr() == addr && link.status() != Status::Closed => {}
            (Some(addr), _) => self.console = Some(SerialLink::spawn(addr, None, repaint())),
            (None, Some(link)) => link.close(),
            (None, None) => {}
        }
    }

    /// The touch link to feed: the running machine's, or the one given to attach to.
    fn touch_target(&self) -> Option<SocketAddr> {
        match self.session.phase().endpoints() {
            Some(endpoints) => endpoints.touch,
            None => self.attach_touch,
        }
    }

    /// Keeps the touch link on the machine's: a new machine gets a new link.
    fn update_touchscreen(&mut self, ctx: &Context) {
        let target = self.touch_target();
        if self.touchscreen.as_ref().map(TouchLink::addr) != target {
            self.touchscreen = target.map(|addr| {
                let repaint_ctx = ctx.clone();
                TouchLink::spawn(addr, move || repaint_ctx.request_repaint())
            });
        }
    }

    /// Keeps the app's links on the machine's touchscreen, display and console. Part of the logic,
    /// not of drawing: the machine must find its peers, and its console a reader, while the window
    /// is covered.
    fn update_links(&mut self, ctx: &Context) {
        self.update_touchscreen(ctx);
        self.update_display(ctx);
        self.update_console(ctx);
    }

    /// The VUC link to feed: the running machine's (kept open across visual-off and BSI sleep so
    /// vehicle signals, the power knob, and cluster frames keep flowing), or the one given to
    /// attach to. Dropped while `SwitchingOff` so a one-shot shutdown or supply failure can take
    /// the link.
    fn controls_target(&self) -> Option<SocketAddr> {
        match self.session.phase() {
            Phase::Running { endpoints, .. } => endpoints.vuc,
            Phase::SwitchingOff { .. } => None,
            _ => self.attach_vuc,
        }
    }

    /// Runs a vehicle/BSI interaction `f`, forwards any emitted CAN updates through the VUC
    /// session, and applies the resulting [`PowerDemand`] to `Session`.
    fn drive_vehicle(&mut self, now: Instant, f: impl FnOnce(&mut Bsi) -> BsiUpdate) {
        let update = f(&mut self.vehicle);
        if !update.messages.is_empty() {
            self.send_vuc(&update.messages);
        }
        if self.attach.is_some() {
            return;
        }
        match update.demand {
            Some(PowerDemand::Boot) => self.session.power_on(),
            Some(PowerDemand::CancelUnstarted { sleep_bus }) if !self.session.is_running() => {
                self.session.cancel_launch();
                if sleep_bus {
                    self.vehicle.on_power_off(now);
                }
            }
            _ => {}
        }
    }

    fn sync_car_position(&mut self) {
        self.session.move_car(self.vehicle.dynamics().gnss_fix(), !self.vehicle.in_tunnel());
    }

    fn apply_route_command(&mut self, command: RouteCommand, now: Instant) {
        match command {
            RouteCommand::Route(route) => {
                let start = route.start_fix();
                if let Ok(place) = Place::new(start.latitude, start.longitude, start.altitude) {
                    self.weather_place = place;
                }
                self.drive_vehicle(now, |v| v.set_route(route));
                self.drive_vehicle(now, |v| v.set_autopilot(true));
            }
            RouteCommand::Autopilot(on) => self.drive_vehicle(now, |v| v.set_autopilot(on)),
            RouteCommand::FreeDriving(place) => {
                self.weather_place = place;
                self.drive_vehicle(now, |v| v.set_free_driving_place(place));
            }
        }
    }
    /// Applies typed actions returned by the sidebar: BSI interactions go through
    /// [`Self::drive_vehicle`], while settings changes go straight to the VUC session.
    fn apply_sidebar_actions(&mut self, ctx: &Context, actions: Vec<SidebarAction>, now: Instant) {
        for action in actions {
            match action {
                SidebarAction::DriverDoor(open) => {
                    self.drive_vehicle(now, |v| v.set_driver_door(open, now));
                }
                SidebarAction::Locked(locked) => {
                    self.drive_vehicle(now, |v| v.set_locked(locked, now));
                }
                SidebarAction::PowerSave(on) => {
                    self.drive_vehicle(now, |v| v.set_economy_mode(on, now));
                }
                SidebarAction::SleepBusNow => {
                    self.drive_vehicle(now, |v| v.sleep_bus_now(now));
                }
                SidebarAction::DisconnectBattery => {
                    if self.attach.is_none() {
                        if let Some(atb) = self.session.telematics_box() {
                            atb.cancel_hold();
                        }
                        self.controls.disconnect();
                        self.vehicle.disconnect_battery();
                        self.sync_car_position();
                        self.session.cut_power();
                        self.update_qmp_services();
                        ctx.request_repaint();
                    }
                }
                SidebarAction::ReconnectBattery => {
                    if self.attach.is_none() {
                        self.vehicle.reconnect_battery();
                        ctx.request_repaint();
                    }
                }
                SidebarAction::ResetClock => self.apply_clock_offset(0),
                SidebarAction::Language(language) => {
                    self.vehicle.set_language(language);
                    self.send_vuc(&[HostMessage::Language(language)]);
                    ctx.request_repaint();
                }
                SidebarAction::ShutdownMediaEvo(enabled) => {
                    self.send_vuc(&[HostMessage::ShutdownMediaEvo { enabled }]);
                }
                SidebarAction::StartSshForward => {
                    let expose_lan = self.sidebar.settings().saved().expose_ssh_lan;
                    self.ssh.start(expose_lan);
                }
                SidebarAction::StopSshForward => {
                    self.ssh.stop();
                }
                SidebarAction::UsePcMicrophone(enabled) => {
                    self.send_vuc(&[HostMessage::Microphone { enabled }]);
                }
                SidebarAction::Driving(cmd) => {
                    self.drive_vehicle(now, |v| v.apply_driving(cmd));
                }
                SidebarAction::Route(cmd) => {
                    self.apply_route_command(cmd, now);
                }
            }
        }
    }

    fn weather_place(&self) -> Option<Place> {
        self.session.place().map(|_| self.weather_place)
    }

    fn update_temperature(&mut self, now: Instant) {
        let saved = self.sidebar.settings().saved();
        let degrees = self
            .weather_place()
            .and_then(|place| self.weather.poll(place, saved.real_weather, now))
            .unwrap_or(saved.fixed_temperature);
        if degrees != self.vehicle.can().outside_temperature {
            self.vehicle.set_outside_temperature(degrees);
            self.send_vuc(&[HostMessage::OutsideTemperature(degrees)]);
        }
    }

    fn apply_clock_offset(&mut self, offset: i32) {
        self.vehicle.set_clock_offset(offset);
        self.sidebar.save_clock_offset(offset, &mut self.session);
    }

    /// Initial VUC-link messages synced eagerly on every greeting (reusing `Bsi::sync_message`).
    fn vuc_sync_messages(&self) -> Vec<HostMessage> {
        let saved = self.sidebar.settings().saved();
        let mut messages = vec![
            HostMessage::ShutdownMediaEvo { enabled: saved.shutdown_media_evo },
            HostMessage::Microphone { enabled: saved.use_pc_microphone },
            HostMessage::Language(self.vehicle.can().language),
            HostMessage::OutsideTemperature(self.vehicle.can().outside_temperature),
            HostMessage::ClusterTheme(saved.cluster_theme),
            HostMessage::ClusterDisplay(self.cluster_display_mode()),
            HostMessage::Climate(saved.climate),
            self.vehicle.aid_message(),
            self.vehicle.settings_message(),
            HostMessage::BlackPanel { active: self.vehicle.can().black_panel },
            self.vehicle.sync_message(),
            HostMessage::Driving(self.vehicle.can().driving_state()),
        ];
        messages.extend(self.console_size_message());
        messages
    }

    fn refresh_vuc_sync(&self) {
        *self.vuc_sync.lock().unwrap_or_else(|e| e.into_inner()) = self.vuc_sync_messages();
    }

    fn apply_switches(&mut self, presses: HashSet<DriveButton>, settings: Option<VehicleSettings>) {
        if self.vehicle.apply_switches(presses, settings) {
            self.send_vuc(&[self.vehicle.aid_message(), self.vehicle.settings_message()]);
            let car = self.vehicle.can();
            self.sidebar.save_switches(car.aids, car.settings, &mut self.session);
        }
    }

    /// Refreshes the greet snapshot strictly before sending `messages` so any pre-greet drop on
    /// the link thread happens-before `on_greet` reads the snapshot.
    fn send_vuc(&self, messages: &[HostMessage]) {
        self.refresh_vuc_sync();
        self.controls.send(messages);
    }

    /// Keeps the VUC session on the machine's VUC while it runs, syncs VUC settings and BSI CAN
    /// state eagerly on fresh connections, and reacts to `power off` and watchdog reports.
    fn update_controls(&mut self, ctx: &Context, now: Instant) {
        let target = self.controls_target();
        if self.controls.target() != target {
            if target.is_none() {
                self.vehicle.reset_driving_motion();
            }
            // Counting into the unit's VUC traffic, which its shutdown adds to.
            let traffic = self.session.vuc_traffic().cloned().unwrap_or_default();
            self.last_cluster_display = self.cluster_display_mode();
            // The VUC may greet before this frame ends: it gets this snapshot, and changes made
            // later in the frame are sent.
            self.refresh_vuc_sync();
            let sync = Arc::clone(&self.vuc_sync);
            let repaint_ctx = ctx.clone();
            self.controls.set_target(
                target,
                traffic,
                self.sidebar.settings().saved().climate,
                move || sync.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                move || repaint_ctx.request_repaint(),
            );
        }
        if let Some(theme) = self.controls.take_cluster_theme() {
            self.sidebar.save_cluster_theme(theme, &mut self.session);
            self.send_vuc(&[HostMessage::ClusterTheme(theme)]);
        }
        if let Some(climate) =
            self.controls.confirm_climate(self.vehicle.can().life_phase.is_awake())
        {
            self.sidebar.save_climate(climate, &mut self.session);
            self.send_vuc(&[HostMessage::Climate(climate)]);
        }
        let (presses, trip_resets, settings) = self.controls.take_switch_changes();
        self.apply_switches(presses, settings);
        for trip in trip_resets {
            self.drive_vehicle(now, |v| v.apply_driving(DrivingCommand::ResetTrip(trip)));
        }
        if let Some(request) = self.controls.take_clock_request()
            && let Some(offset) = self.vehicle.requested_offset(
                request,
                SystemTime::now(),
                crate::os::local_utc_offset_secs(),
            )
        {
            self.apply_clock_offset(offset);
        }
        for reset in self.controls.drain_watchdog_reports() {
            if reset {
                self.session.report_error("The unit's watchdog fired: the VUC reset the SoC.");
            } else {
                self.session.report_info(
                    "The unit's watchdog triggered: the VUC would have reset it (reset is off).",
                );
            }
        }
        if self.controls.take_power_off() {
            if self.attach.is_none() {
                self.controls.disconnect();
                // If ignition or a parked door/unlock/knob wake re-woke the bus during shutdown,
                // let QEMU finish stopping cleanly and immediately re-arm the boot.
                let restart = self.vehicle.wants_unit();
                if !restart {
                    self.vehicle.on_power_off(now);
                }
                self.session.shutdown(ShutdownMode::PoweredOff);
                if restart {
                    self.session.power_on();
                }
            } else {
                // Attached to an external emulator: keep the link open (disconnecting would
                // immediately reconnect and re-receive `power off` in a loop).
                self.vehicle.on_power_off(now);
            }
        }
    }

    fn handle_input(&mut self, ctx: &Context, now: Instant) {
        let events: Vec<_> = self.input_rx.drain().collect();
        for event in events {
            self.log.push(event);
            if matches!(event.owner(), Unit::Vehicle | Unit::Engine) {
                self.drive_vehicle(now, |v| v.apply(&event, now));
                ctx.request_repaint();
            }
            if self.dashboard.apply_input(&event, &self.vehicle, now) {
                ctx.request_repaint();
            }
            if let InputEvent::Key { key: Key::Roof(button), action } = event {
                self.roof_button(button, action == KeyAction::Press);
            }
            if let (InputEvent::Touch(Touch { phase, x, y }), Some(link)) =
                (event, &self.touchscreen)
            {
                // The mouse is one finger.
                let fingers = match phase {
                    TouchPhase::Down | TouchPhase::Move => vec![Finger { slot: 0, x, y }],
                    TouchPhase::Up => Vec::new(),
                };
                link.touch(fingers);
            }
            match event {
                InputEvent::Key { key: Key::Panel(PanelKey::Power), action } => {
                    self.handle_power_knob(action, now);
                }
                InputEvent::Key { key, action } => {
                    if let (Some(key), Some(link)) = (key.vuc_key(), self.controls.link()) {
                        link.key(key, action == KeyAction::Press);
                    }
                }
                InputEvent::Rotate { rotary, steps } => {
                    if let (Some(rotary), Some(link)) = (rotary.vuc_rotary(), self.controls.link())
                    {
                        link.turn(rotary, steps);
                    }
                }
                InputEvent::LimitCruise(_) | InputEvent::Touch(_) => {}
            }
        }
    }

    /// Handles the head unit's power/volume knob press & release in one place: pressing toggles
    /// `CDE_M_A_RADIO` on the BSI (waking and booting a parked car into `UserOn`) and with
    /// ignition on forwards `Key::Standby` to Linux, while releasing always clears any pressed
    /// `Key::Standby` even if ignition changed while held.
    fn handle_power_knob(&mut self, action: KeyAction, now: Instant) {
        match action {
            KeyAction::Press => {
                self.drive_vehicle(now, |v| v.press_power_knob(now));
                if self.vehicle.can().is_ignition_on() {
                    self.controls.set_power_standby(true);
                }
            }
            KeyAction::Release => self.controls.set_power_standby(false),
        }
    }

    /// A roof button goes to the running machine's telematics box, which starts a call once held
    /// past `HOLD_TO_CALL` (or cancels an active call on press). Only presses (`down == true`) are
    /// gated on `battery_connected`; releases always forward so a held button can never remain
    /// armed across a battery disconnect.
    fn roof_button(&self, button: nac_atb::Button, down: bool) {
        if down && !self.vehicle.battery_connected() {
            return;
        }
        let Some(telematics_box) = self.session.telematics_box() else {
            if down {
                log::info!("{} pressed: no telematics box is running", button.label());
            }
            return;
        };
        telematics_box.button(button, down);
    }

    /// Where the running machine takes physical USB devices; cleared as soon as the unit switches
    /// off or stops so attached devices return to the host at once.
    fn usb_target(&self) -> Option<UsbTarget> {
        let Phase::Running { endpoints, .. } = self.session.phase() else { return None };
        let carplay =
            endpoints.usb_gadget.map(|gadget| CarPlay { gadget, pairings: self.pairings.clone() });
        endpoints.qmp.map(|qmp| UsbTarget { qmp, carplay })
    }

    /// The running local machine's QMP endpoint for runtime SSH forwarding; `None` when stopped,
    /// switching off, attached externally, or running without a telematics box (`--no-atb`).
    fn ssh_target(&self) -> Option<SocketAddr> {
        (self.telematics_box && self.attach.is_none())
            .then(|| self.usb_target())
            .flatten()
            .map(|target| target.qmp)
    }

    fn update_qmp_services(&mut self) {
        self.usb.set_target(self.usb_target());
        self.ssh.sync(self.ssh_target());
    }

    /// Keeps the activity monitor on what the machine and the app's links have, and brings
    /// the lights up to date; frames keep coming while they change without new readings (a dot
    /// fading, a rate falling).
    fn update_activity(&mut self, ctx: &Context) {
        let sources = Sources {
            drives: self.session.phase().endpoints().and_then(|endpoints| endpoints.qmp),
            vuc: self
                .session
                .vuc_traffic()
                .cloned()
                .or_else(|| self.controls.link().map(|link| Arc::clone(link.traffic()))),
            telematics_box: self.session.telematics_box(),
            touch: self.touchscreen.as_ref().map(|link| Arc::clone(link.traffic())),
            // A closed console stays readable, but is no longer the machine's.
            console: (self.console.as_ref())
                .filter(|link| link.status() != Status::Closed)
                .map(|link| Arc::clone(link.traffic())),
        };
        self.activity.set_sources(sources);
        let now = Instant::now();
        self.activity.with_readings(|readings| self.lights.update(readings, now));
        if let Some(change) = self.lights.next_change(now) {
            ctx.request_repaint_after(change);
        }
    }

    fn displays(&self) -> Displays {
        let live = self.display.as_ref().is_some_and(|d| d.client.status() == Status::Connected);
        let output_size = vec2(vnc::OUTPUT_WIDTH as f32, vnc::OUTPUT_HEIGHT as f32);
        let video =
            |texture: &TextureHandle| Video { texture: texture.id(), size: output_size, live };
        let outputs = self.display.as_ref().map(|d| &d.outputs);
        Displays {
            touchscreen: outputs.and_then(|o| o.touchscreen.as_ref()).map(video),
            cluster_map: outputs
                .and_then(display::Outputs::cluster_feed)
                .map(|(tex, mode)| ClusterVideo { texture: tex.clone(), live, mode }),
        }
    }

    fn display_info(&self) -> Option<DisplayInfo> {
        self.display.as_ref().map(|d| DisplayInfo {
            addr: d.client.addr(),
            status: d.client.status(),
            has_picture: d.outputs.touchscreen.is_some(),
        })
    }

    /// Advances session, links, VUC, and BSI timers, takes the `--screenshot` picture and
    /// intercepts window close requests. Runs once per tick from [`eframe::App::logic`] (covering
    /// both visible frames and minimized/occluded ticks) and from [`Self::show`] in headless
    /// tests.
    ///
    /// Whatever must go on while the window is hidden belongs here, timed by `now`: egui's own
    /// clock and input stand still then. Each tick schedules the next, as drawing may not.
    fn step_logic(&mut self, ctx: &Context, now: Instant) {
        ctx.request_repaint_after(HEARTBEAT);
        if let Some(route_cmd) = self.sidebar.poll_background(&mut self.session) {
            self.apply_route_command(route_cmd, now);
        }
        let machine_stopped = self.session.poll();
        self.handle_close(ctx);
        self.update_screenshot(ctx, now);
        self.update_links(ctx);
        if self.closing != Closing::Open {
            self.update_qmp_services();
            return;
        }
        if self.attach.is_none() && machine_stopped {
            self.drive_vehicle(now, |v| v.on_machine_stopped(now));
        }
        if let Some(geometry) = self.session.take_wheel_geometry() {
            self.vehicle.set_wheel_geometry(geometry);
        }
        self.release_lost_controls(ctx, now);
        // Tick the BSI ahead of `update_controls` so a new link greets the VUC with the car's
        // current state.
        self.drive_vehicle(now, |v| v.tick(now));
        self.update_temperature(now);
        self.update_controls(ctx, now);
        self.sync_car_position();
        if let Some(clock) =
            self.vehicle.clock(now, || (SystemTime::now(), crate::os::local_utc_offset_secs()))
        {
            self.send_vuc(&[clock]);
        }
        self.sync_cluster_display();
        // Attached power-off can put the BSI in standby without sending another message.
        self.refresh_vuc_sync();
        self.update_qmp_services();
        if let Some(at) = self.vehicle.deadline() {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        }
    }

    /// Lets go of a control held while the window was hidden or lost the focus: until the next
    /// drawn frame no pointer input is taken in, so the control would stay pressed. The focus
    /// stands in where the system doesn't tell that a window is covered (Wayland).
    fn release_lost_controls(&mut self, ctx: &Context, now: Instant) {
        if ctx.input(|i| i.viewport().visible() == Some(false) || !i.raw.focused) {
            self.dashboard.cancel_capture(&self.input);
            self.handle_input(ctx, now);
            self.drive_vehicle(now, |v| v.apply_driving(DrivingCommand::Steering(None)));
        }
    }

    /// Takes the `--screenshot` picture once it is due, then quits.
    fn update_screenshot(&mut self, ctx: &Context, now: Instant) {
        if self.closing == Closing::Open
            && let Some(screenshot) = &mut self.screenshot
            && screenshot.update(ctx, now)
        {
            self.screenshot = None;
            self.finish_screenshot(ctx);
        }
    }

    /// Allows the window to close, sending `ViewportCommand::Close` unless a close request is
    /// already in flight on this tick.
    fn allow_close(&mut self, ctx: &Context, close_requested: bool) {
        self.closing = Closing::AllowClose;
        if !close_requested {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            ctx.request_repaint();
        }
    }

    /// Starts the non-blocking shutdown after `--screenshot` finishes: plain quick `stop()` with
    /// no VUC fast shutdown and no force kill, or closes right away if nothing is running.
    fn finish_screenshot(&mut self, ctx: &Context) {
        if self.attach.is_none() && self.session.has_machine_work() {
            self.closing = Closing::ShuttingDown;
            if let Some(atb) = self.session.telematics_box() {
                atb.cancel_hold();
            }
            self.controls.disconnect();
            self.vehicle.reset_driving_motion();
            self.sync_car_position();
            self.session.cut_power();
            self.update_qmp_services();
            ctx.request_repaint_after(CLOSE_POLL_INTERVAL);
        } else {
            self.allow_close(ctx, false);
        }
    }

    /// Intercepts window close requests so the first close shuts the unit down cleanly (normal
    /// ignition-off → standby once fully operational, fast `01 11` during early boot, or a quick
    /// power cut before the first mode; the worker falls back to supply failure on non-production
    /// systems) on the worker thread while keeping the window responsive, closing automatically
    /// once the machine has stopped. A second close request forces an immediate kill and lets the
    /// window close.
    fn handle_close(&mut self, ctx: &Context) {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        match self.closing {
            Closing::Open => {
                if !close_requested || self.attach.is_some() || !self.session.has_machine_work() {
                    return;
                }
                self.closing = Closing::ShuttingDown;
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                if let Some(atb) = self.session.telematics_box() {
                    atb.cancel_hold();
                }
                let status = self.controls.status();
                self.controls.disconnect();
                self.vehicle.set_ignition(false);
                self.sync_car_position();
                match close_action(self.session.phase(), status) {
                    CloseAction::CancelLaunch => self.session.cancel_launch(),
                    CloseAction::CutPower => self.session.cut_power(),
                    CloseAction::Shutdown(mode) => self.session.shutdown(mode),
                }
                self.update_qmp_services();
                ctx.request_repaint_after(CLOSE_POLL_INTERVAL);
            }
            Closing::ShuttingDown => {
                if !self.session.has_machine_work() {
                    self.allow_close(ctx, close_requested);
                } else if close_requested {
                    self.closing = Closing::AllowClose;
                    self.session.force_stop();
                } else {
                    ctx.request_repaint_after(CLOSE_POLL_INTERVAL);
                }
            }
            Closing::AllowClose => {}
        }
    }

    fn weather_available(&self) -> bool {
        self.weather.last.is_some() && self.weather_place().is_some()
    }

    fn status_bar(&mut self, ui: &mut Ui, vuc: VucStatus, sidebar_visible: bool) {
        let show_weather_credit = !sidebar_visible
            && self.sidebar.settings().saved().real_weather
            && self.weather_available();
        StatusBar {
            session: &self.session,
            lights: &self.lights,
            vuc,
            shutting_down: self.closing == Closing::ShuttingDown,
            attached: self.attach.is_some(),
            battery_connected: self.vehicle.battery_connected(),
            ignition_on: self.vehicle.can().is_ignition_on(),
            show_weather_credit,
            console_enlarged: &mut self.dashboard.console_enlarged,
            console_available: self.console.is_some(),
        }
        .show(ui);
    }

    /// Runs one complete frame of logic and UI (for headless UI tests).
    pub fn show(&mut self, ui: &mut Ui) {
        self.step_logic(ui.ctx(), Instant::now());
        self.show_ui(ui);
    }

    /// Dispatches interactive inputs (dropped files, sidebar actions, and cockpit controls) only
    /// while the window is open.
    fn dispatch_open(&mut self, ctx: &Context, actions: Vec<SidebarAction>, now: Instant) {
        if self.closing != Closing::Open {
            self.input_rx.drain().for_each(drop);
            return;
        }
        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        if !dropped.is_empty() {
            self.session.add_files(dropped);
        }
        self.apply_sidebar_actions(ctx, actions, now);
        self.handle_input(ctx, now);
    }

    /// Renders one frame of the app UI after [`Self::step_logic`] has advanced the session.
    fn show_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        let open = self.closing == Closing::Open;
        self.refresh_display(&ctx);
        self.update_qmp_services();
        self.update_activity(&ctx);

        let bar = egui::Frame::new()
            .fill(Color32::from_rgb(16, 17, 20))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .stroke(Stroke::new(1.0, Color32::from_rgb(34, 36, 40)));
        let vuc_status = self.controls.status();
        let visible = self.sidebar.visible(ctx.content_rect().width());
        self.usb.set_sidebar_visible(visible);
        Panel::bottom("status").frame(bar).show(ui, |ui| self.status_bar(ui, vuc_status, visible));
        let side = egui::Frame::new().fill(Color32::from_rgb(14, 15, 18));
        let panel = if visible {
            Panel::right("sidebar").frame(side.inner_margin(10)).resizable(true).default_size(300.0)
        } else {
            Panel::right("sidebar_strip")
                .frame(side.inner_margin(4))
                .resizable(false)
                .exact_size(SIDEBAR_STRIP_WIDTH)
        };
        let sidebar_actions = panel
            .show(ui, |ui| {
                if !open {
                    ui.disable();
                }
                self.sidebar.show_toggle(ui, visible, &mut self.session);
                if !visible {
                    return Vec::new();
                }
                let display = self.display_info();
                let attached = self.attach.is_some();
                let console_available = self.console.is_some();
                let machine_running = self.usb_target().is_some();
                let weather_available = self.weather_available();
                self.sidebar.show(
                    ui,
                    SidebarView {
                        session: &mut self.session,
                        vehicle: &self.vehicle,
                        vuc_status,
                        now,
                        attached,
                        telematics_box: self.telematics_box,
                        weather_available,
                        display,
                        console_enlarged: &mut self.dashboard.console_enlarged,
                        console_available,
                        input_log: &self.log,
                        usb: &self.usb,
                        ssh: &self.ssh,
                        machine_running,
                    },
                )
            })
            .inner;
        let displays = self.displays();
        let cluster = self.controls.cluster();
        let upper = self.vehicle.upper_display();
        let active_theme = self.sidebar.settings().saved().cluster_theme;
        let theme_colors =
            self.session.themes().and_then(|table| table.get(&active_theme)).copied();
        self.dashboard.set_theme_colors(theme_colors, upper, now);
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let rect = ui.max_rect();
            use crate::dashboard::Command;
            let mut commands = self.dashboard.show(
                ui,
                rect,
                &displays,
                &self.vehicle,
                cluster.as_ref(),
                &self.input,
                self.console.as_ref(),
                now,
            );
            self.sidebar.save_laptop_closed(self.dashboard.laptop_closed, &mut self.session);
            if let Some(cmd) = self.dashboard.steer(
                &ctx,
                self.vehicle.dynamics().inputs().steering_deg,
                self.sidebar.settings().saved().turn_steering_wheel,
            ) {
                commands.push(Command::Drive(cmd));
            }
            if open {
                for command in commands {
                    self.drive_vehicle(now, |v| match command {
                        Command::Shift(gear) => v.shift(gear).unwrap_or_default(),
                        Command::Drive(cmd) => v.apply_driving(cmd),
                    });
                    ctx.request_repaint();
                }
                drop_overlay(ui);
            }
        });
        self.dispatch_open(&ctx, sidebar_actions, now);
        self.sync_cluster_display();
        self.sync_console_size();
    }

    /// Tells the unit how large the console's terminal is now, for the programs on it.
    fn sync_console_size(&mut self) {
        let size = self.console.as_ref().map(|console| console.terminal().size());
        if size != self.console_size {
            self.console_size = size;
            self.send_vuc(self.console_size_message().as_slice());
        }
    }

    fn console_size_message(&self) -> Option<HostMessage> {
        self.console_size.map(|GridSize { rows, cols }| HostMessage::ConsoleSize { rows, cols })
    }

    fn sync_cluster_display(&mut self) {
        let mode = self.cluster_display_mode();
        if mode != self.last_cluster_display {
            self.last_cluster_display = mode;
            self.send_vuc(&[HostMessage::ClusterDisplay(mode)]);
        }
        if let Some(display) = &mut self.display {
            display.outputs.set_cluster_mode(mode);
        }
    }
}

impl Drop for NactwinApp {
    fn drop(&mut self) {
        // Release the VUC link before `Session::drop` stops the machine.
        self.controls.disconnect();
    }
}

impl eframe::App for NactwinApp {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.step_logic(ctx, Instant::now());
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show_ui(ui);
    }
}

/// What a first window close asks the session to do, given the current phase and VUC state.
/// Non-production systems (factory loading, update) are handled by the machine worker itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseAction {
    CancelLaunch,
    CutPower,
    Shutdown(ShutdownMode),
}

fn close_action(phase: &Phase, status: VucStatus) -> CloseAction {
    match phase {
        Phase::SwitchingOff { .. } => CloseAction::CancelLaunch,
        Phase::Running { endpoints, .. } if endpoints.vuc.is_some() && status.mode.is_some() => {
            CloseAction::Shutdown(if status.operational {
                ShutdownMode::Normal
            } else {
                ShutdownMode::Fast
            })
        }
        _ => CloseAction::CutPower,
    }
}

fn style(ctx: &Context) {
    ctx.set_visuals(egui::Visuals::dark());
    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = vec2(8.0, 5.0);
    });
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use eframe::egui::{
        Align, Layout, Pos2, RawInput, Rect, ViewportEvent, ViewportId, ViewportInfo, pos2,
    };
    use nac_link::testing::accept;
    use nac_link::{Stop, Traffic};

    use super::status_bar::{media_chip, phase_summary, show_if_fits};
    use super::*;
    use crate::activity;
    use crate::carplay::IdentityStore;
    use crate::dashboard::UpperDisplay;
    use crate::firmware::{
        BootImage, CacheDirs, FileKind, Firmware, FirmwareError, MediaFile, MediaSet, PrepareEvent,
        Progress,
    };
    use crate::installed::Record;
    use crate::machine::{Endpoints, Launcher, Machine, MachineError, MachineState, Stage};
    use crate::settings::{EffectiveSettings, Settings, UserSettings};
    use crate::ui::{BUSY, ChipState, GOOD};

    // Debug frames can take seconds under load. Only use this bound to catch a stalled test.
    const FRAME_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

    struct TestFirmware;

    impl Firmware for TestFirmware {
        fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError> {
            let kind =
                if path == Path::new("maps.tar") { FileKind::Maps } else { FileKind::Firmware };
            Ok(MediaFile { version: Some("fw".into()), ..MediaFile::new(path, kind) })
        }

        fn unprepared(&self, _media: &MediaSet, _cache: &CacheDirs) -> Vec<FileKind> {
            Vec::new()
        }

        fn prepare(
            &self,
            _media: &MediaSet,
            cache: &CacheDirs,
            _report: &mut dyn FnMut(PrepareEvent),
            _cancel: &Stop,
        ) -> Result<BootImage, FirmwareError> {
            Ok(BootImage {
                rootfs: cache.firmware.join("rootfs.img"),
                test_software: cache.firmware.join("tsw.img"),
                update_system: cache.firmware.join("update-system.tar"),
                medium: cache.firmware.join("medium.img"),
                resources: cache.firmware.join("resources.tar.gz"),
                maps: None,
                version: Some("fw".into()),
                themes: None,
            })
        }
    }

    struct ControlledMachine {
        endpoints: Endpoints,
        stopped: Arc<AtomicBool>,
        switched_off: Arc<AtomicBool>,
        shutdown_modes: Arc<Mutex<Vec<ShutdownMode>>>,
        force_stopped: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
        startup: Arc<Mutex<Option<Stage>>>,
        atb: Option<nac_atb::Control>,
    }

    impl Machine for ControlledMachine {
        fn endpoints(&self) -> &Endpoints {
            &self.endpoints
        }

        fn startup(&self) -> Option<Stage> {
            *self.startup.lock().unwrap()
        }

        fn telematics_box(&self) -> Option<nac_atb::Control> {
            self.atb.clone()
        }

        fn state(&mut self) -> MachineState {
            if self.done.load(Ordering::SeqCst) {
                MachineState::Exited { reason: "switched off".into() }
            } else {
                MachineState::Running
            }
        }

        fn stop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
        }

        fn shutdown(&mut self, mode: ShutdownMode) {
            self.shutdown_modes.lock().unwrap().push(mode);
            if matches!(mode, ShutdownMode::Normal | ShutdownMode::Fast) {
                self.switched_off.store(true, Ordering::SeqCst);
            }
        }

        fn force_stop(&mut self) {
            self.force_stopped.store(true, Ordering::SeqCst);
            self.done.store(true, Ordering::SeqCst);
        }
    }

    fn test_endpoints() -> Endpoints {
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

    /// START only starts the car with the brake pressed.
    fn press_brake(app: &mut NactwinApp) {
        app.vehicle.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 20.0 });
    }

    fn idle() -> (Color32, String) {
        unreachable!("the unit isn't idle")
    }

    #[test]
    fn sleeping_the_bus_reports_shutdown_while_the_emulator_is_running() {
        let phase = Phase::Running { endpoints: test_endpoints(), version: Some("21".into()) };
        for (phase, attached) in [(&phase, false), (&Phase::Collecting, true)] {
            assert_eq!(
                phase_summary(phase, None, attached, Some(nac_vuc::sys::AppMode::Shutdown), idle),
                (BUSY, "switching off".into())
            );
        }
    }

    #[test]
    fn a_local_boot_waits_for_production_before_reporting_running_firmware() {
        use nac_image::update::System;

        let phase = Phase::Running { endpoints: test_endpoints(), version: Some("21".into()) };
        for (system, expected) in [
            (None, "starting the head unit"),
            (Some(System::FactoryLoading), "loading the new unit in the factory"),
            (Some(System::Update), "installing the firmware update"),
        ] {
            let (dot, message) = phase_summary(&phase, Stage::local(system), false, None, idle);
            assert_ne!(dot, GOOD);
            assert_eq!(message, expected);
        }
        assert_eq!(
            phase_summary(&phase, Stage::local(Some(System::Production)), false, None, idle),
            (GOOD, "running firmware 21".into())
        );
        assert_eq!(
            phase_summary(&Phase::Collecting, None, true, None, idle).1,
            "attached to a running emulator"
        );
    }

    struct ControlledLauncher {
        stopped: Arc<AtomicBool>,
        switched_off: Arc<AtomicBool>,
        shutdown_modes: Arc<Mutex<Vec<ShutdownMode>>>,
        force_stopped: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
        startup: Arc<Mutex<Option<Stage>>>,
        endpoints: Endpoints,
        atb: Option<nac_atb::Control>,
    }

    impl Launcher for ControlledLauncher {
        fn launch(
            &self,
            _image: &BootImage,
            _settings: &EffectiveSettings,
            _vuc_traffic: Arc<Traffic>,
            _cancel: &Stop,
        ) -> Result<Box<dyn Machine>, MachineError> {
            Ok(Box::new(ControlledMachine {
                endpoints: self.endpoints.clone(),
                stopped: Arc::clone(&self.stopped),
                switched_off: Arc::clone(&self.switched_off),
                shutdown_modes: Arc::clone(&self.shutdown_modes),
                force_stopped: Arc::clone(&self.force_stopped),
                done: Arc::clone(&self.done),
                startup: Arc::clone(&self.startup),
                atb: self.atb.clone(),
            }))
        }
    }

    struct TestApp {
        ctx: Context,
        app: NactwinApp,
        dir: PathBuf,
        stopped: Arc<AtomicBool>,
        switched_off: Arc<AtomicBool>,
        shutdown_modes: Arc<Mutex<Vec<ShutdownMode>>>,
        force_stopped: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
        startup: Arc<Mutex<Option<Stage>>>,
    }

    impl TestApp {
        fn new(name: &str, start_machine: bool) -> Self {
            Self::new_with_links(name, start_machine, None, None)
        }

        fn new_with_links(
            name: &str,
            start_machine: bool,
            touch: Option<SocketAddr>,
            vuc: Option<SocketAddr>,
        ) -> Self {
            let endpoints = Endpoints { touch, vuc, ..test_endpoints() };
            Self::new_with_devices(name, start_machine, endpoints, None)
        }

        fn new_with_devices(
            name: &str,
            start_machine: bool,
            endpoints: Endpoints,
            atb: Option<nac_atb::Control>,
        ) -> Self {
            let dir =
                std::env::temp_dir().join(format!("nactwin-app-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let stopped = Arc::new(AtomicBool::new(false));
            let switched_off = Arc::new(AtomicBool::new(false));
            let shutdown_modes = Arc::new(Mutex::new(Vec::new()));
            let force_stopped = Arc::new(AtomicBool::new(false));
            let done = Arc::new(AtomicBool::new(false));
            let startup = Arc::new(Mutex::new(None));
            let launcher = Arc::new(ControlledLauncher {
                stopped: Arc::clone(&stopped),
                switched_off: Arc::clone(&switched_off),
                shutdown_modes: Arc::clone(&shutdown_modes),
                force_stopped: Arc::clone(&force_stopped),
                done: Arc::clone(&done),
                startup: Arc::clone(&startup),
                endpoints,
                atb,
            });
            let ctx = Context::default();
            let session = Session::new(
                Arc::new(TestFirmware),
                launcher,
                dir.join("cache"),
                Record::new(&dir),
                IdentityStore::new(&dir),
                || {},
            );
            let config = Config {
                files: if start_machine { vec![PathBuf::from("fw.tar")] } else { Vec::new() },
                attach: None,
                attach_console: None,
                attach_touch: None,
                attach_vuc: None,
                enlarge_console: false,
                telematics_box: false,
                cluster_guidance: crate::dashboard::DEFAULT_CLUSTER_GUIDANCE,
                start: start_machine,
                screenshot: None,
                data_dir: dir.clone(),
                machine_dir: dir.clone(),
                settings: UserSettings::new(
                    Settings { show_sidebar: true, ..Default::default() },
                    Default::default(),
                ),
            };
            let mut test = Self {
                app: NactwinApp::new(&ctx, session, config),
                ctx,
                dir,
                stopped,
                switched_off,
                shutdown_modes,
                force_stopped,
                done,
                startup,
            };
            if start_machine {
                let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
                while !matches!(test.app.session.phase(), Phase::Running { .. }) {
                    assert!(Instant::now() < deadline, "machine never started");
                    test.frame(false);
                    thread::sleep(Duration::from_millis(5));
                }
            }
            test
        }

        fn frame(&mut self, close_requested: bool) -> Vec<ViewportCommand> {
            let mut info = ViewportInfo::default();
            if close_requested {
                info.events.push(ViewportEvent::Close);
            }
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 800.0))),
                ..Default::default()
            };
            input.viewports.insert(ViewportId::ROOT, info);
            let mut output = crate::ui::test_frame(&self.ctx, input, |ui| self.app.show(ui));
            output.viewport_output.remove(&ViewportId::ROOT).map(|v| v.commands).unwrap_or_default()
        }

        /// One tick of a covered window: eframe runs the logic at `now`, but draws nothing.
        fn covered_tick(&mut self, now: Instant, close_requested: bool) -> Vec<ViewportCommand> {
            let mut info = ViewportInfo { occluded: Some(true), ..Default::default() };
            if close_requested {
                info.events.push(ViewportEvent::Close);
            }
            self.undrawn_tick(now, info, true)
        }

        /// One tick of the logic alone, for a window eframe doesn't draw.
        fn undrawn_tick(
            &mut self,
            now: Instant,
            info: ViewportInfo,
            focused: bool,
        ) -> Vec<ViewportCommand> {
            let mut input = RawInput { focused, ..Default::default() };
            input.viewports.insert(ViewportId::ROOT, info);
            let mut output = self.ctx.run_logic(&input, |ctx| self.app.step_logic(ctx, now));
            output.viewport_commands.remove(&ViewportId::ROOT).unwrap_or_default()
        }

        /// The texts of a frame high enough for the whole sidebar, whatever rows the PC gives it.
        fn frame_texts(&mut self) -> Vec<String> {
            fn collect(shape: &egui::Shape, out: &mut Vec<String>) {
                match shape {
                    egui::Shape::Vec(group) => {
                        for child in group {
                            collect(child, out);
                        }
                    }
                    egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                    _ => {}
                }
            }
            let input = RawInput {
                screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 1600.0))),
                ..Default::default()
            };
            let output = crate::ui::test_frame(&self.ctx, input, |ui| self.app.show(ui));
            let mut texts = Vec::new();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut texts);
            }
            texts
        }
    }

    impl Drop for TestApp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn preparing_maps_does_not_tell_the_user_to_start_again() {
        let mut t = TestApp::new("map-preparation", false);
        t.app.session.add_files(["fw.tar".into(), "maps.tar".into()]);
        t.app.session.power_on();
        let deadline = Instant::now() + Duration::from_secs(5);
        while t.app.session.is_inspecting() {
            assert!(Instant::now() < deadline, "file inspection timed out");
            thread::sleep(Duration::from_millis(5));
            t.app.session.poll();
        }
        // Render without polling the worker again, while the packages are still pending.
        assert!(matches!(t.app.session.phase(), Phase::Preparing(_)));
        assert!(t.app.session.media().maps.is_some());
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 800.0))),
            ..Default::default()
        };
        let output = crate::ui::test_frame(&t.ctx, raw, |ui| t.app.show_ui(ui));
        let labels = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(labels.contains(&"Starting"));
        assert!(!labels.iter().any(|label| label.contains("next start")));
    }

    #[test]
    fn the_pending_map_chip_does_not_promise_another_start() {
        let ctx = Context::default();
        let file = MediaFile::new("map.tar", FileKind::Maps);
        ctx.memory_mut(|m| m.set_everything_is_visible(true));
        let draw = |ui: &mut Ui| media_chip(ui, FileKind::Maps, ChipState::Pending(&file));
        let _ = crate::ui::test_frame(&ctx, Default::default(), draw);
        let output = crate::ui::test_frame(&ctx, Default::default(), draw);
        assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.text().contains("Pending: map update"))));
    }

    fn sidebar_toggle(t: &mut TestApp, width: f32, events: Vec<egui::Event>, label: &str) -> Pos2 {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 404.0))),
            events,
            ..Default::default()
        };
        let output = crate::ui::test_frame(&t.ctx, input, |ui| t.app.show_ui(ui));
        output
            .shapes
            .iter()
            .find_map(|s| {
                let egui::Shape::Text(text) = &s.shape else { return None };
                (text.galley.text() == label).then(|| text.pos + text.galley.size() * 0.5)
            })
            .expect("sidebar toggle")
    }

    #[test]
    fn a_first_start_shows_the_whole_cockpit_and_what_to_do() {
        let defaults = Settings::default();
        assert!(!defaults.show_sidebar && defaults.laptop_closed);

        let mut t = TestApp::new("first-start", false);
        t.app.sidebar.set_show_sidebar(false);
        let mut bar_says = |text: &str| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                ..Default::default()
            };
            let output = crate::ui::test_frame(&t.ctx, input, |ui| t.app.show_ui(ui));
            let shown = output.shapes.iter().any(
                |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains(text)),
            );
            t.app.session.report_error("not a firmware update");
            shown
        };
        assert!(bar_says("drop a firmware update onto the window"));
        assert!(bar_says("not a firmware update"));
    }

    #[test]
    fn resizing_collapses_the_sidebar_without_saving_a_preference() {
        let mut t = TestApp::new("sidebar-width", false);
        sidebar_toggle(&mut t, 1024.0, vec![], "> Sidebar");
        sidebar_toggle(&mut t, 1023.0, vec![], "<");
        let pos = sidebar_toggle(&mut t, 678.0, vec![], "<");
        assert!(pos.x >= 678.0 - SIDEBAR_STRIP_WIDTH);
        sidebar_toggle(&mut t, 1280.0, vec![], "> Sidebar");
        assert!(!t.dir.join(crate::settings::FILE).exists());
    }

    #[test]
    fn the_collapsed_sidebar_has_a_spoken_button_name() {
        let mut t = TestApp::new("sidebar-name", false);
        t.ctx.enable_accesskit();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(678.0, 404.0))),
            ..Default::default()
        };
        let output = crate::ui::test_frame(&t.ctx, input, |ui| t.app.show_ui(ui));
        let tree = output.platform_output.accesskit_update.unwrap();
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.role() == egui::Role::Button && node.label() == Some("Show sidebar")
        }));
    }

    #[test]
    fn clicking_the_sidebar_toggle_saves_the_choice_in_a_narrow_window() {
        let mut t = TestApp::new("sidebar-click", false);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        let mut click = |label| {
            let pos = sidebar_toggle(&mut t, 678.0, vec![], label);
            sidebar_toggle(
                &mut t,
                678.0,
                vec![egui::Event::PointerMoved(pos), button(pos, true)],
                label,
            );
            sidebar_toggle(&mut t, 678.0, vec![button(pos, false)], label);
            crate::settings::Settings::load(&t.dir).unwrap().show_sidebar
        };
        assert!(click("<"));
        assert!(!click("> Sidebar"));
        sidebar_toggle(&mut t, 1280.0, vec![], "<");
    }

    #[test]
    fn media_chips_disappear_before_device_labels_then_dots_on_a_narrow_bar() {
        use activity::{Device, Direction, Reading};
        let mut t = TestApp::new("status-bar", false);
        let devices = [
            Device::Nand,
            Device::Emmc,
            Device::Vuc,
            Device::Touch,
            Device::TelematicsBox,
            Device::Console,
        ];
        let readings = devices.map(|device| Reading {
            device,
            channel: None,
            direction: Direction::FromUnit,
            unit: None,
            total: Default::default(),
        });
        t.app.lights.update(&readings, Instant::now());
        for (width, chips, labels, dots) in [
            (1600.0, true, true, 12),
            (900.0, false, true, 12),
            (690.0, false, false, 12),
            (480.0, false, false, 0),
            (1600.0, true, true, 12),
        ] {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 32.0))),
                ..Default::default()
            };
            let output = crate::ui::test_frame(&t.ctx, input, |ui| {
                t.app.status_bar(ui, VucStatus::default(), true)
            });
            let visible = |label: &str| {
                output.shapes.iter().any(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else { return false };
                    text.galley.text() == label
                        && text.pos.x >= 0.0
                        && text.pos.x + text.galley.size().x <= width
                })
            };
            assert!(visible("Serial console"));
            assert_eq!(visible("firmware update"), chips, "width {width}");
            for device in devices {
                assert_eq!(visible(device.label()), labels, "width {width}, {device:?}");
            }
            // The phase dot is always present alongside the two dots per visible device.
            let circles = output
                .shapes
                .iter()
                .filter(|shape| matches!(shape.shape, egui::Shape::Circle(_)))
                .count();
            assert_eq!(circles, dots + 1, "width {width}");
        }
    }

    #[test]
    fn an_indicator_group_fits_exactly_or_leaves_the_row_untouched() {
        let ctx = Context::default();
        crate::ui::test_frame(&ctx, RawInput::default(), |ui| {
            for layout in
                [Layout::left_to_right(Align::Center), Layout::right_to_left(Align::Center)]
            {
                ui.with_layout(layout, |ui| {
                    let width = ui.available_width();
                    let group = |ui: &mut Ui, size| {
                        ui.allocate_exact_size(vec2(size, 10.0), egui::Sense::hover());
                    };
                    assert!(!show_if_fits(ui, |ui| group(ui, width + 1.0)));
                    assert_eq!(ui.available_width(), width);
                    assert!(show_if_fits(ui, |ui| group(ui, width)));
                    assert_eq!(ui.available_width(), 0.0);
                });
            }
        });
    }

    fn operational_vuc_app(name: &str) -> (TestApp, thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, ErrorKind, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            stream.set_read_timeout(Some(FRAME_WAIT_TIMEOUT)).unwrap();
            stream.set_write_timeout(Some(FRAME_WAIT_TIMEOUT)).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "hello 1\n");
            stream.write_all(b"hello 1\nmode user-on\nreached user-on\noperational\n").unwrap();
            stream.flush().unwrap();
            if let Err(err) = std::io::copy(&mut reader, &mut std::io::sink()) {
                assert!(
                    matches!(err.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted),
                    "{err}"
                );
            }
        });
        let mut t = TestApp::new_with_links(name, true, None, Some(addr));
        let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
        while t.app.controls.status().mode != Some(nac_vuc::sys::AppMode::UserOn)
            || !t.app.controls.status().operational
        {
            assert!(Instant::now() < deadline, "VUC operational status did not arrive");
            t.frame(false);
            thread::sleep(Duration::from_millis(5));
        }
        (t, server)
    }

    #[test]
    fn first_close_runs_vuc_shutdown_and_closes_when_done() {
        let (mut t, server) = operational_vuc_app("graceful-close");

        let commands = t.frame(true);
        assert!(commands.contains(&ViewportCommand::CancelClose));
        assert!(t.switched_off.load(Ordering::SeqCst));
        assert_eq!(t.shutdown_modes.lock().unwrap().as_slice(), &[ShutdownMode::Normal]);
        assert!(!t.force_stopped.load(Ordering::SeqCst));
        assert_eq!(t.app.vehicle.upper_display(), UpperDisplay::Dark);
        assert!(matches!(t.app.session.phase(), Phase::SwitchingOff { .. }));

        // Still switching off: window stays responsive and doesn't close yet.
        let commands = t.frame(false);
        assert!(!commands.contains(&ViewportCommand::Close));

        // Once the worker finishes, the app requests the window to close.
        t.done.store(true, Ordering::SeqCst);
        let commands = t.frame(false);
        assert!(commands.contains(&ViewportCommand::Close));

        // The resulting close event passes through without `CancelClose`.
        let commands = t.frame(true);
        assert!(!commands.contains(&ViewportCommand::CancelClose));
        drop(t);
        server.join().unwrap();
    }

    #[test]
    fn second_close_while_switching_off_forces_kill() {
        let (mut t, server) = operational_vuc_app("force-close");

        let commands = t.frame(true);
        assert!(commands.contains(&ViewportCommand::CancelClose));
        assert!(t.switched_off.load(Ordering::SeqCst));

        let commands = t.frame(true);
        assert!(!commands.contains(&ViewportCommand::CancelClose));
        assert!(t.force_stopped.load(Ordering::SeqCst));
        assert!(!t.stopped.load(Ordering::SeqCst), "second close must not route through stop()");
        drop(t);
        server.join().unwrap();
    }

    #[test]
    fn closing_when_idle_passes_through_at_once() {
        let mut t = TestApp::new("idle-close", false);
        let commands = t.frame(true);
        assert!(!commands.contains(&ViewportCommand::CancelClose));
    }

    #[test]
    fn close_action_selects_tier_from_phase_and_vuc_status() {
        use nac_vuc::sys::AppMode;

        let vuc = Some("127.0.0.1:4000".parse().unwrap());
        let running =
            Phase::Running { endpoints: Endpoints { vuc, ..test_endpoints() }, version: None };
        let running_no_vuc = Phase::Running { endpoints: test_endpoints(), version: None };
        let switching_off =
            Phase::SwitchingOff { endpoints: Endpoints { vuc, ..test_endpoints() }, version: None };
        let pre_mode = VucStatus::default();
        let early = VucStatus { mode: Some(AppMode::UserOn), operational: false, ..pre_mode };
        let operational = VucStatus { mode: Some(AppMode::UserOn), operational: true, ..pre_mode };
        let visual_off =
            VucStatus { mode: Some(AppMode::VisualOff), operational: true, ..pre_mode };

        // Already switching off: keep the shutdown in flight and only cancel any queued reboot.
        assert_eq!(close_action(&switching_off, operational), CloseAction::CancelLaunch);
        assert_eq!(close_action(&switching_off, pre_mode), CloseAction::CancelLaunch);

        // Non-running phases and Running without a VUC link cut power directly.
        for phase in [
            Phase::Collecting,
            Phase::Preparing(Progress { stage: "Extracting".into(), fraction: 0.5 }),
            Phase::Launching,
            Phase::Stopped { reason: "stopped".into() },
            Phase::Failed { error: "boom".into() },
            running_no_vuc,
        ] {
            assert_eq!(close_action(&phase, operational), CloseAction::CutPower, "{phase:?}");
        }

        // Running with a VUC link chooses cut power (pre-mode), fast (early boot), or normal
        // (once operational, whether UserOn or VisualOff).
        assert_eq!(close_action(&running, pre_mode), CloseAction::CutPower);
        assert_eq!(close_action(&running, early), CloseAction::Shutdown(ShutdownMode::Fast));
        assert_eq!(
            close_action(&running, operational),
            CloseAction::Shutdown(ShutdownMode::Normal)
        );
        assert_eq!(close_action(&running, visual_off), CloseAction::Shutdown(ShutdownMode::Normal));
    }

    #[test]
    fn logic_only_close_supports_graceful_completion_and_second_close_force_kill() {
        let (mut t, server) = operational_vuc_app("logic-close");

        let commands = t.covered_tick(Instant::now(), true);
        assert!(commands.contains(&ViewportCommand::CancelClose));
        assert!(t.switched_off.load(Ordering::SeqCst));
        assert!(!t.force_stopped.load(Ordering::SeqCst));

        // Shutdown completes while still hidden: emits Close and requests a repaint immediately.
        t.done.store(true, Ordering::SeqCst);
        let commands = t.covered_tick(Instant::now(), false);
        assert!(commands.contains(&ViewportCommand::Close));
        assert!(t.ctx.has_requested_repaint(), "must wake event loop to process Close");
        drop(t);
        server.join().unwrap();

        // Second close while still hidden force-kills without sending CancelClose.
        let (mut t2, server2) = operational_vuc_app("logic-force-close");
        t2.covered_tick(Instant::now(), true);
        let commands = t2.covered_tick(Instant::now(), true);
        assert!(!commands.contains(&ViewportCommand::CancelClose));
        assert!(t2.force_stopped.load(Ordering::SeqCst));
        drop(t2);
        server2.join().unwrap();
    }

    #[test]
    fn without_a_local_car_the_cluster_and_the_greeting_use_the_fixed_temperature() {
        let mut test = TestApp::new("weather", false);
        let mut settings = UserSettings::default();
        settings.set_weather(true, -17);
        test.app.sidebar = Sidebar::new(test.dir.clone(), test.dir.clone(), settings);
        test.app.weather.last = Some(25);
        test.app.update_temperature(Instant::now());
        assert!(!test.app.weather_available());
        assert_eq!(test.app.vehicle.can().outside_temperature, -17);
        assert!(test.app.vuc_sync_messages().contains(&HostMessage::OutsideTemperature(-17)));
    }

    #[test]
    fn language_changes_reach_the_cluster_even_before_the_vuc_connects() {
        use nac_vuc::can::Language;

        let mut t = TestApp::new("language", false);
        for language in [Language::English, Language::German] {
            t.app.apply_sidebar_actions(
                &t.ctx,
                vec![SidebarAction::Language(language)],
                Instant::now(),
            );
            assert_eq!(t.app.vehicle.can().language, language);
            assert!(t.app.vuc_sync_messages().contains(&HostMessage::Language(language)));
        }
    }

    #[test]
    fn screenshot_finishes_with_quick_stop_without_vuc_switch_off_or_force_kill() {
        let mut t = TestApp::new("screenshot-close", true);
        let start = Instant::now();
        t.app.screenshot = Some(Screenshot::new(t.dir.join("shot.png"), 0.0, start));

        // Tick 1 asks egui for the screenshot; tick 2 hits the picture timeout and finishes.
        t.covered_tick(start, false);
        let commands = t.covered_tick(start + Duration::from_secs(100), false);
        assert!(t.stopped.load(Ordering::SeqCst), "screenshot run must use plain stop()");
        assert!(!t.switched_off.load(Ordering::SeqCst), "must not run VUC fast shutdown");
        assert!(!t.force_stopped.load(Ordering::SeqCst), "must not force-kill");
        assert!(!commands.contains(&ViewportCommand::Close), "waits for quick stop to finish");

        // Once the quick stop finishes, the app closes cleanly.
        t.done.store(true, Ordering::SeqCst);
        let commands = t.frame(false);
        assert!(commands.contains(&ViewportCommand::Close));
        assert!(!t.force_stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn a_covered_window_still_takes_its_screenshot_and_quits() {
        let mut t = TestApp::new("covered-screenshot", false);
        let start = Instant::now();
        let after = |secs| start + Duration::from_secs(secs);
        t.app.screenshot = Some(Screenshot::new(t.dir.join("shot.png"), 5.0, start));

        assert_eq!(t.covered_tick(after(4), false), []);
        let commands = t.covered_tick(after(5), false);
        assert!(matches!(commands.as_slice(), [ViewportCommand::Screenshot(_)]));
        assert_eq!(t.covered_tick(after(9), false), []);
        // No picture came: the timeout quits all the same.
        assert_eq!(t.covered_tick(after(10), false), [ViewportCommand::Close]);
    }

    #[test]
    fn a_covered_window_keeps_ticking() {
        let mut t = TestApp::new("covered-heartbeat", false);
        let delays = Arc::new(Mutex::new(Vec::new()));
        let requested = Arc::clone(&delays);
        t.ctx.set_request_repaint_callback(move |info| requested.lock().unwrap().push(info.delay));
        // Egui repaints a few times by itself to settle, and background threads ask for a repaint
        // when they have news. An app that repaints all the time never waits for the heartbeat.
        let waits_for_heartbeat = (0..20).any(|_| {
            delays.lock().unwrap().clear();
            t.covered_tick(Instant::now(), false);
            delays.lock().unwrap().iter().min() == Some(&HEARTBEAT)
        });
        assert!(waits_for_heartbeat);
    }

    #[test]
    fn a_machine_started_behind_a_covered_window_gets_its_links() {
        use crate::net::test_support::accept_peer;
        use std::net::TcpListener;

        let [touch, serial] = [(); 2].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
        let endpoints = Endpoints {
            touch: Some(touch.local_addr().unwrap()),
            serial: Some(serial.local_addr().unwrap()),
            ..test_endpoints()
        };
        let mut t = TestApp::new_with_devices("covered-links", false, endpoints.clone(), None);
        t.app.session.add_files([PathBuf::from("fw.tar")]);
        t.app.session.power_on();
        let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
        while !t.app.session.is_running() {
            assert!(Instant::now() < deadline, "machine never started");
            t.covered_tick(Instant::now(), false);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(t.app.display.as_ref().map(|d| d.client.addr()), Some(endpoints.vnc));
        for listener in [touch, serial] {
            accept_peer(&listener, FRAME_WAIT_TIMEOUT);
        }
    }

    #[test]
    fn covering_the_window_or_losing_the_focus_releases_a_held_control() {
        let covered = ViewportInfo { occluded: Some(true), ..Default::default() };
        let media = |action| InputEvent::Key { key: Key::Panel(PanelKey::Media), action };
        // Wayland doesn't tell that a window is covered: only the focus is lost.
        for (info, focused, releases) in [
            (covered, true, true),
            (ViewportInfo::default(), false, true),
            (ViewportInfo::default(), true, false),
        ] {
            let mut t = TestApp::new("lost-release", false);
            t.app.dashboard.press_panel_key(PanelKey::Media, &t.app.input);
            t.frame(false);
            t.undrawn_tick(Instant::now(), info, focused);
            let newest = t.app.log.recent().next().map(|(_, event)| *event);
            let expected = if releases { KeyAction::Release } else { KeyAction::Press };
            assert_eq!(newest, Some(media(expected)));
        }
    }

    #[test]
    fn losing_the_window_keeps_manual_pressure_without_a_drawn_frame() {
        let covered = ViewportInfo { occluded: Some(true), ..Default::default() };
        for (info, focused, gas, brake) in
            [(covered, true, 0., 40.), (ViewportInfo::default(), false, 60., 0.)]
        {
            let mut t = TestApp::new("lost-pedal", false);
            let now = Instant::now();
            t.app.vehicle.switch_ignition(true, now);
            t.app.vehicle.apply_driving(DrivingCommand::Pedals { gas, brake });
            t.undrawn_tick(now, info, focused);
            assert_eq!(t.app.vehicle.dynamics().user_pedals(), Some((gas, brake)));
        }
    }

    #[test]
    fn resetting_the_car_clock_clears_the_saved_adjustment() {
        let mut t = TestApp::new("clock-reset", false);
        t.app.vehicle.set_ignition(true);
        t.app.apply_clock_offset(60);
        let now = Instant::now();
        t.app.apply_sidebar_actions(&t.ctx, vec![SidebarAction::ResetClock], now);
        let saved = crate::settings::Settings::load(&t.dir).unwrap();
        assert_eq!(saved.clock_offset_minutes, 0);
        let utc = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        assert_eq!(
            t.app.vehicle.clock(now, || (utc, 0)),
            Some(HostMessage::Clock([0x9a, 12, 31, 23, 59, 0, 0, 0]))
        );
    }

    #[test]
    fn upper_display_follows_bsi_life_phase_and_ignition() {
        let now = Instant::now();
        let mut vehicle = Bsi::default();
        // Default interactive start: parked, locked, bus asleep -> Dark.
        assert_eq!(vehicle.upper_display(), UpperDisplay::Dark);
        // Unlocking wakes the bus -> PreStart.
        vehicle.set_locked(false, now);
        assert_eq!(vehicle.upper_display(), UpperDisplay::PreStart);

        // Ignition on -> Cluster.
        vehicle.switch_ignition(true, now);
        assert_eq!(vehicle.upper_display(), UpperDisplay::Cluster);

        // START -> off keeps the comfort CAN bus awake in after-run -> PreStart.
        vehicle.switch_ignition(false, now);
        assert_eq!(vehicle.upper_display(), UpperDisplay::PreStart);

        // Once the bus sleeps or power is cut (`on_power_off`): Dark.
        vehicle.on_power_off(now);
        assert_eq!(vehicle.upper_display(), UpperDisplay::Dark);

        // Sidebar Disconnect battery cuts power immediately -> Dark, blocks START/STOP while
        // disconnected, and Reconnect battery restores cold-start capability.
        let mut t = TestApp::new("cut-power-dark", true);
        t.app.apply_sidebar_actions(&t.ctx, vec![SidebarAction::DisconnectBattery], now);
        assert!(matches!(t.app.session.phase(), Phase::Stopped { .. }));
        assert!(!t.app.vehicle.battery_connected());
        assert_eq!(t.app.vehicle.upper_display(), UpperDisplay::Dark);
        // Pressing START/STOP while battery is disconnected does nothing.
        t.app.drive_vehicle(now, |v| {
            v.apply(
                &InputEvent::Key { key: Key::Panel(PanelKey::StartStop), action: KeyAction::Press },
                now,
            )
        });
        assert!(matches!(t.app.session.phase(), Phase::Stopped { .. }));
        assert_eq!(t.app.vehicle.upper_display(), UpperDisplay::Dark);
        // Reconnecting restores parked Standby so START/STOP boots cleanly again.
        t.app.apply_sidebar_actions(&t.ctx, vec![SidebarAction::ReconnectBattery], now);
        assert!(t.app.vehicle.battery_connected());
        assert_eq!(t.app.vehicle.upper_display(), UpperDisplay::Dark);
        press_brake(&mut t.app);
        t.app.drive_vehicle(now, |v| {
            v.apply(
                &InputEvent::Key { key: Key::Panel(PanelKey::StartStop), action: KeyAction::Press },
                now,
            )
        });
        assert_eq!(t.app.vehicle.upper_display(), UpperDisplay::Cluster);
    }

    #[test]
    fn wheel_blackout_key_toggles_cluster_dark_and_bsi_black_panel() {
        use crate::events::WheelButton;
        use nac_vuc::protocol::{GuestMessage, HostMessage, VERSION};
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
            stream.write_all(GuestMessage::Hello { version: VERSION }.line().as_bytes()).unwrap();
            stream.flush().unwrap();
            // Receiving the initial sync lines proves VucSession finished its handshake.
            assert_eq!(lines.next().unwrap().unwrap(), "option shutdown-media-evo off");
            assert_eq!(lines.next().unwrap().unwrap(), "mic on");
            assert_eq!(lines.next().unwrap().unwrap(), "language german");
            assert_eq!(lines.next().unwrap().unwrap(), "outside-temperature 20");
            let _ = ready_tx.send(());
            for line in lines {
                let Ok(line) = line else { break };
                match HostMessage::parse(&line) {
                    Ok(Some(HostMessage::BlackPanel { active })) => {
                        let _ = seen_tx.send(active);
                    }
                    Ok(Some(HostMessage::Key { key: nac_vuc::keys::Key::Dark, .. })) => {
                        panic!(
                            "WheelButton::Display must use CAN 0x036 black-panel, not Key::Dark"
                        );
                    }
                    _ => {}
                }
            }
        });

        let mut t = TestApp::new("dark-key-vuc", false);
        t.app.attach_vuc = Some(addr);
        t.app.vehicle.set_ignition(true);
        // Pump frames until VucSession connects, greets, and sends its initial sync.
        loop {
            t.frame(false);
            match ready_rx.recv_timeout(Duration::from_millis(5)) {
                Ok(()) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("VUC test server exited before completing handshake");
                }
            }
        }
        assert!(!t.app.dashboard.is_cluster_blackout());
        // Consume initial sync `black-panel off`.
        assert!(!seen_rx.recv_timeout(Duration::from_secs(2)).unwrap());

        // Press 1: enters Dark blackout on cluster AND asserts BSI CAN 0x036 BLACK_PANEL=1.
        t.app.input.send(InputEvent::Key {
            key: Key::Wheel(WheelButton::Display),
            action: KeyAction::Press,
        });
        t.frame(false);
        assert!(t.app.dashboard.is_cluster_blackout());
        assert!(t.app.vehicle.can().black_panel);
        assert!(seen_rx.recv_timeout(Duration::from_secs(2)).unwrap());

        // Press 2: exits Dark blackout on cluster AND clears BSI CAN 0x036 BLACK_PANEL=0 (waking
        // the touchscreen).
        t.app.input.send(InputEvent::Key {
            key: Key::Wheel(WheelButton::Display),
            action: KeyAction::Press,
        });
        t.frame(false);
        assert!(!t.app.dashboard.is_cluster_blackout());
        assert!(!t.app.vehicle.can().black_panel);
        assert!(!seen_rx.recv_timeout(Duration::from_secs(2)).unwrap());

        drop(t);
        server.join().unwrap();
    }

    #[test]
    fn microphone_toggle_and_live_capture_indicator_render_cleanly_even_with_sidebar_collapsed() {
        use nac_vuc::protocol::{GuestMessage, HostMessage, VERSION};
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (mic_live_tx, mic_live_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "hello 1");
            stream
                .write_all(
                    format!(
                        "{}{}",
                        GuestMessage::Hello { version: VERSION }.line(),
                        GuestMessage::Microphone { capturing: true }.line()
                    )
                    .as_bytes(),
                )
                .unwrap();
            stream.flush().unwrap();
            let _ = mic_live_tx.send(());
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if let Ok(Some(HostMessage::Microphone { enabled })) = HostMessage::parse(&line) {
                    let _ = cmd_tx.send(enabled);
                }
            }
        });

        let mut t = TestApp::new("mic-ui", false);
        assert!(t.app.settings().saved().use_pc_microphone, "PC microphone defaults ON");
        t.app.attach_vuc = Some(addr);
        // The status bar shows errors, and this one is longer than it is wide.
        t.app.session.report_error("The emulator can't start on this PC. ".repeat(12));
        t.app.vehicle.set_ignition(true);
        loop {
            t.frame(false);
            match mic_live_rx.recv_timeout(Duration::from_millis(5)) {
                Ok(()) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("VUC test server exited before completing handshake");
                }
            }
        }
        assert!(cmd_rx.recv_timeout(Duration::from_secs(2)).unwrap());

        // Wait until the app observes `mic capturing`.
        let mut saw_capturing = false;
        for _ in 0..50 {
            let texts = t.frame_texts();
            if texts.iter().any(|s| s == "Mic active")
                && texts.iter().any(|s| s == "Microphone active (listening)")
                && texts.iter().any(|s| s == "Use this PC's microphone")
            {
                saw_capturing = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_capturing, "must render both sidebar and status-bar live mic indicators");

        // Collapse sidebar: status bar must STILL show the live "Mic active" pill!
        t.app.sidebar.set_show_sidebar(false);
        let collapsed_texts = t.frame_texts();
        assert!(
            collapsed_texts.iter().any(|s| s == "Mic active"),
            "live mic indicator must remain visible when sidebar is collapsed: {collapsed_texts:?}"
        );

        // Toggle OFF via SidebarAction: sends `mic off` over VUC.
        t.app.apply_sidebar_actions(
            &t.ctx.clone(),
            vec![SidebarAction::UsePcMicrophone(false)],
            Instant::now(),
        );
        assert!(!cmd_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        drop(t);
        server.join().unwrap();
    }

    /// Spawns a test VUC server that completes `hello 1` + eager initial sync, then forwards
    /// received `ClusterDisplay` changes to a channel.
    fn spawn_cluster_display_vuc()
    -> (SocketAddr, std::sync::mpsc::Receiver<ClusterDisplayMode>, thread::JoinHandle<()>) {
        use nac_vuc::protocol::{GuestMessage, HostMessage, VERSION};
        use std::io::{BufRead, BufReader, ErrorKind, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let mut stream = crate::net::test_support::accept_peer(&listener, FRAME_WAIT_TIMEOUT);
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
            stream.write_all(GuestMessage::Hello { version: VERSION }.line().as_bytes()).unwrap();
            stream.flush().unwrap();
            for line in lines {
                let line = match line {
                    Ok(line) => line,
                    Err(err) => match err.kind() {
                        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => break,
                        _ => panic!("{err}"),
                    },
                };
                if let Ok(Some(HostMessage::ClusterDisplay(mode))) = HostMessage::parse(&line) {
                    let _ = tx.send(mode);
                }
            }
        });
        (addr, rx, server)
    }

    fn wait_for_cluster_mode(
        t: &mut TestApp,
        rx: &std::sync::mpsc::Receiver<ClusterDisplayMode>,
        expected: ClusterDisplayMode,
    ) {
        use std::sync::mpsc::RecvTimeoutError;

        let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
        while Instant::now() < deadline {
            t.frame(false);
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(mode) if mode == expected => return,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("VUC disconnected before {expected:?}")
                }
            }
        }
        panic!("VUC never received cluster-display {expected:?}");
    }

    #[test]
    fn vehicle_switches_survive_a_restart_together() {
        use nac_vuc::can::{DriveButton, VehicleSettings};
        let mut t = TestApp::new("switches", false);
        t.app.vehicle.set_ignition(true);
        let settings = VehicleSettings { cornering_lights: false, ..Default::default() };
        t.app
            .apply_switches([DriveButton::HighBeam, DriveButton::StopStart].into(), Some(settings));
        let saved = crate::settings::Settings::load(&t.dir).unwrap();
        assert!(saved.driving_aids.high_beam);
        assert!(saved.driving_aids.stop_start);
        assert_eq!(saved.vehicle_settings, settings);
    }

    fn confirm_on_link(
        name: &str,
        before: &'static str,
        event: nac_vuc::protocol::GuestMessage,
        after: &'static str,
    ) -> TestApp {
        use nac_vuc::protocol::{GuestMessage, VERSION};
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            stream.set_read_timeout(Some(FRAME_WAIT_TIMEOUT)).unwrap();
            stream.set_write_timeout(Some(FRAME_WAIT_TIMEOUT)).unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
            stream.write_all(GuestMessage::Hello { version: VERSION }.line().as_bytes()).unwrap();
            assert!(lines.any(|line| line.unwrap() == before));
            stream.write_all(event.line().as_bytes()).unwrap();
            assert!(lines.any(|line| line.unwrap() == after));
        });
        let mut t = TestApp::new(name, false);
        t.app.vehicle.set_ignition(true);
        t.app.attach_vuc = Some(addr);
        t.frame(false);
        let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
        while !server.is_finished() {
            assert!(Instant::now() < deadline, "missing confirmation: {after}");
            t.frame(false);
            thread::sleep(Duration::from_millis(5));
        }
        server.join().unwrap();
        t
    }

    #[test]
    fn a_vuc_that_greets_within_the_frame_that_connects_it_gets_the_saved_state() {
        use nac_vuc::protocol::{GuestMessage, VERSION};
        use std::io::{BufRead, BufReader, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut t = TestApp::new("vuc-early-greeting", false);
        t.app.attach_vuc = Some(listener.local_addr().unwrap());
        // Only the step of the first frame that connects: the VUC is faster than the rest.
        t.app.update_controls(&t.ctx, Instant::now());

        let mut vuc = crate::net::test_support::accept_peer(&listener, FRAME_WAIT_TIMEOUT);
        vuc.write_all(GuestMessage::Hello { version: VERSION }.line().as_bytes()).unwrap();
        let mut lines = BufReader::new(vuc).lines().map(Result::unwrap);
        assert_eq!(lines.next().unwrap(), "hello 1");
        for message in t.app.vuc_sync_messages() {
            assert_eq!(lines.next().unwrap(), message.line().trim_end());
        }
    }

    #[test]
    fn confirmed_climate_survives_a_restart() {
        let rear = nac_vuc::protocol::GuestMessage::Can {
            id: 0x364,
            data: vec![0, 0, 0x3e, 0x78, 0, 0, 0, 0],
        };
        let t = confirm_on_link(
            "climate",
            "climate 0100000c0c000000 on",
            rear,
            "climate 0100000c0c000000 off",
        );
        let restored = crate::settings::Settings::load(&t.dir).unwrap().climate;
        assert!(!restored.rear);
        let now = Instant::now();
        let mut restarted = nac_vuc::controller::Vuc::new(now);
        restarted.host_message(&HostMessage::Climate(restored), now);
        assert!(
            restarted
                .vehicle()
                .frames()
                .contains(&nac_vuc::can::bus_frame(0x3d0, &[0, 0, 0, 2, 0, 0, 0, 0]))
        );
    }

    #[test]
    fn confirmed_cluster_theme_survives_a_restart() {
        use nac_vuc::can::ClusterTheme;
        let brown = ClusterTheme::new(4).unwrap();
        let t = confirm_on_link(
            "cluster-theme",
            "cluster-theme 3",
            nac_vuc::protocol::GuestMessage::ClusterTheme(brown),
            "cluster-theme 4",
        );
        let restored = Settings::load(&t.dir).unwrap().cluster_theme;
        assert_eq!(restored, brown);
        let now = Instant::now();
        let mut restarted = nac_vuc::controller::Vuc::new(now);
        restarted.host_message(&HostMessage::ClusterTheme(restored), now);
        assert!(
            restarted
                .vehicle()
                .frames()
                .contains(&nac_vuc::can::bus_frame(0x217, &[0, 0, 0, 0, 0, 0, 0, 4]))
        );
    }

    #[test]
    fn cluster_display_start_reaches_vuc_through_real_frame_order() {
        let (addr, rx, server) = spawn_cluster_display_vuc();
        let mut t = TestApp::new("cluster-display-start", false);
        t.app.attach_vuc = Some(addr);
        wait_for_cluster_mode(&mut t, &rx, ClusterDisplayMode::NoVideo);

        press_brake(&mut t.app);
        t.app.input.send(InputEvent::Key {
            key: Key::Panel(PanelKey::StartStop),
            action: KeyAction::Press,
        });
        wait_for_cluster_mode(&mut t, &rx, ClusterDisplayMode::FullScreen);
        assert_eq!(t.app.cluster_display_mode(), ClusterDisplayMode::FullScreen);
        drop(t);
        server.join().unwrap();
    }

    #[test]
    fn cluster_display_blackout_reaches_vuc_through_real_frame_order() {
        use crate::events::WheelButton;

        let (addr, rx, server) = spawn_cluster_display_vuc();
        let mut t = TestApp::new("cluster-display-blackout", false);
        t.app.attach_vuc = Some(addr);
        t.app.vehicle.set_ignition(true);
        wait_for_cluster_mode(&mut t, &rx, ClusterDisplayMode::FullScreen);

        t.app.input.send(InputEvent::Key {
            key: Key::Wheel(WheelButton::Display),
            action: KeyAction::Press,
        });
        wait_for_cluster_mode(&mut t, &rx, ClusterDisplayMode::NoVideo);
        assert_eq!(t.app.cluster_display_mode(), ClusterDisplayMode::NoVideo);
        drop(t);
        server.join().unwrap();
    }

    #[test]
    fn the_unit_follows_the_size_of_the_console() {
        let console = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut t = TestApp::new("console-size", false);
        assert_eq!(t.app.console_size_message(), None, "there is no console");
        t.app.attach_console = Some(console.local_addr().unwrap());
        t.app.dashboard.laptop_closed = false;
        let mut reported = |window: egui::Vec2| {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, window));
            for _ in 0..3 {
                let input = RawInput { screen_rect, ..Default::default() };
                let _ = crate::ui::test_frame(&t.ctx, input, |ui| t.app.show(ui));
            }
            let GridSize { rows, cols } = t.app.console.as_ref().unwrap().terminal().size();
            assert!(
                t.app.vuc_sync_messages().contains(&HostMessage::ConsoleSize { rows, cols }),
                "a unit that connects later is told, too"
            );
            assert_eq!(t.app.console_size, Some(GridSize { rows, cols }));
            (rows, cols)
        };
        assert_ne!(reported(vec2(1280.0, 800.0)), reported(vec2(2000.0, 900.0)));
    }

    #[test]
    fn attach_without_links_and_economy_boot_keep_touchscreen_visible() {
        let mut attached = TestApp::new("touchscreen-attach-vnc-only", false);
        attached.app.attach = Some("127.0.0.1:1".parse().unwrap());
        attached.frame(false);
        assert!(attached.app.touchscreen.is_none());
        assert_eq!(attached.app.controls.status().mode, None);
        assert!(attached.app.touchscreen_on(), "--vnc attach without links must stay visible");

        let mut eco = TestApp::new("touchscreen-economy-boot", true);
        eco.app.apply_sidebar_actions(
            &eco.ctx,
            vec![SidebarAction::PowerSave(true)],
            Instant::now(),
        );
        eco.frame(false);
        assert!(eco.app.vehicle.can().electrical_network.is_economy());
        assert!(
            eco.app.touchscreen_on(),
            "economy boot must not hide the early logo before VUC/LVDS report"
        );
    }

    #[test]
    fn normal_boot_and_update_systems_show_touchscreen_before_lvds_sets_mode() {
        use nac_link::testing::wait_for;
        use nac_lvds::protocol::VERSION as LVDS_VERSION;
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut normal = TestApp::new_with_links("touchscreen-normal-boot", true, Some(addr), None);
        *normal.startup.lock().unwrap() = None;
        normal.frame(false);
        assert!(normal.app.touchscreen.is_some());
        assert_eq!(normal.app.touchscreen.as_ref().unwrap().display_on(), None);
        assert!(normal.app.touchscreen_on(), "normal boot must show logo before LVDS greets");

        for stage in [Stage::Starting, Stage::Updating, Stage::FactoryLoading] {
            *normal.startup.lock().unwrap() = Some(stage);
            normal.frame(false);
            assert!(normal.app.touchscreen_on(), "{stage:?} stays visible without nac-lvdsd");
        }

        // Explicit LVDS off overrides; disconnect on production -> update restores visibility.
        *normal.startup.lock().unwrap() = None;
        let mut guest = accept(&listener);
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), format!("hello {LVDS_VERSION}"));
        guest.write_all(format!("hello {LVDS_VERSION}\ndisplay off on\n").as_bytes()).unwrap();
        wait_for(|| normal.app.touchscreen.as_ref().unwrap().display_on() == Some(false));
        assert!(!normal.app.touchscreen_on());
        drop((guest, lines));
        wait_for(|| normal.app.touchscreen.as_ref().unwrap().display_on().is_none());
        *normal.startup.lock().unwrap() = Some(Stage::Updating);
        assert!(normal.app.touchscreen_on());
    }

    /// Runs a real `nac_vuc::controller::Vuc` over TCP, answering host messages and firing
    /// `soc_ready` (`c1 00`) right after the eager `bsi` snapshot arrives.
    fn spawn_real_vuc_boot_server() -> (SocketAddr, thread::JoinHandle<()>) {
        use nac_vuc::controller::{Action, Vuc};
        use nac_vuc::cuse_device::DeviceEvent;
        use nac_vuc::devices::VucDevice;
        use nac_vuc::protocol::HostMessage as VucHostMessage;
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let now = Instant::now();
            let mut vuc = Vuc::new(now);
            for line in lines.by_ref() {
                let Ok(line) = line else { break };
                let Ok(Some(msg)) = VucHostMessage::parse(&line) else { continue };
                let is_bsi = matches!(msg, VucHostMessage::Bsi { .. });
                for action in vuc.host_message(&msg, now) {
                    if let Action::Host(guest) = action {
                        stream.write_all(guest.line().as_bytes()).unwrap();
                    }
                }
                if is_bsi {
                    let ready =
                        DeviceEvent::Wrote { handle: 1, frame: vec![0xc1, 0x00, 0, 0, 0, 0] };
                    for action in vuc.device_event(VucDevice::Sys, &ready, now) {
                        if let Action::Host(guest) = action {
                            stream.write_all(guest.line().as_bytes()).unwrap();
                        }
                    }
                }
                stream.flush().unwrap();
            }
        });
        (addr, server)
    }

    #[test]
    fn silent_prewake_goes_dark_on_vuc_visual_off_and_lights_on_lvds_on() {
        use nac_link::testing::wait_for;
        use nac_lvds::protocol::VERSION as LVDS_VERSION;
        use nac_vuc::sys::AppMode;
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let lvds_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let lvds_addr = lvds_listener.local_addr().unwrap();
        let (vuc_addr, vuc_server) = spawn_real_vuc_boot_server();

        let mut prewake =
            TestApp::new_with_links("touchscreen-prewake", false, Some(lvds_addr), Some(vuc_addr));
        prewake.app.session.add_files(vec![PathBuf::from("fw.tar")]);
        prewake.app.apply_sidebar_actions(
            &prewake.ctx,
            vec![SidebarAction::DriverDoor(true)],
            Instant::now(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while prewake.app.controls.status().mode != Some(AppMode::VisualOff) {
            assert!(Instant::now() < deadline, "real VUC never reported VisualOff");
            prewake.frame(false);
            assert_ne!(
                prewake.app.controls.status().mode,
                Some(AppMode::UserOn),
                "real VUC must never report premature UserOn on pre-wake greeting"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!prewake.app.touchscreen_on(), "VUC VisualOff keeps touchscreen dark");

        let mut guest = accept(&lvds_listener);
        let mut lines = BufReader::new(guest.try_clone().unwrap()).lines();
        assert_eq!(lines.next().unwrap().unwrap(), format!("hello {LVDS_VERSION}"));
        guest
            .write_all(
                format!("hello {LVDS_VERSION}\ndisplay unset on\ndisplay off on\n").as_bytes(),
            )
            .unwrap();
        wait_for(|| prewake.app.touchscreen.as_ref().unwrap().display_on() == Some(false));
        assert!(!prewake.app.touchscreen_on(), "LVDS off keeps pre-wake dark");

        guest.write_all(b"display on on\n").unwrap();
        wait_for(|| prewake.app.touchscreen.as_ref().unwrap().display_on() == Some(true));
        assert!(prewake.app.touchscreen_on(), "panel lights up when LVDS reports on");

        drop((guest, lines, prewake));
        vuc_server.join().unwrap();
    }

    #[test]
    fn interactive_session_starts_parked_locked_and_fob_unlock_prewakes_silently() {
        use crate::events::KeyFobButton;

        // Interactive default (`start: false`): parked, centrally locked, dark upper panel, unit
        // not powered until Unlock or START.
        let mut parked = TestApp::new("key-fob-parked-default", false);
        parked.app.session.add_files(vec![PathBuf::from("fw.tar")]);
        parked.frame(false);
        assert!(parked.app.vehicle.locked());
        assert!(!parked.app.vehicle.can().is_ignition_on());
        assert!(!parked.app.session.is_powered());
        assert_eq!(parked.app.vehicle.upper_display(), UpperDisplay::Dark);

        // Clicking Unlock on the key fob wakes the BSI and starts a silent VisualOff pre-wake.
        parked.app.input.send(InputEvent::Key {
            key: Key::KeyFob(KeyFobButton::Unlock),
            action: KeyAction::Press,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(parked.app.session.phase(), Phase::Running { .. }) {
            assert!(Instant::now() < deadline, "fob unlock never booted machine");
            parked.frame(false);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!parked.app.vehicle.locked());
        assert!(!parked.app.vehicle.can().is_ignition_on());
        assert_eq!(parked.app.vehicle.upper_display(), UpperDisplay::PreStart);
        // `WAKEUP_PULSE` is 1 s, so under load `life_phase` may have advanced from Wakeup to Normal
        // before the worker reaches `Running`; both boot silently into `VisualOff`.
        assert!(matches!(
            parked.app.vehicle.sync_message(),
            nac_vuc::protocol::HostMessage::Bsi {
                life_phase: nac_vuc::can::LifePhase::Wakeup | nac_vuc::can::LifePhase::Normal,
                ignition: nac_vuc::can::Ignition::Off,
                shutdown_media: false,
                electrical_network: nac_vuc::can::ElectricalNetwork::Normal,
                radio_toggle: false,
            }
        ));

        // Pressing START moves to UserOn; pressing Lock on the fob while ignition is on is ignored.
        press_brake(&mut parked.app);
        parked.app.input.send(InputEvent::Key {
            key: Key::Panel(PanelKey::StartStop),
            action: KeyAction::Press,
        });
        parked.frame(false);
        assert!(parked.app.vehicle.can().is_ignition_on());
        assert_eq!(parked.app.vehicle.upper_display(), UpperDisplay::Cluster);
        parked.app.input.send(InputEvent::Key {
            key: Key::KeyFob(KeyFobButton::Lock),
            action: KeyAction::Press,
        });
        parked.frame(false);
        assert!(!parked.app.vehicle.locked(), "lock on fob must do nothing while ignition is on");

        // `--start` keeps its immediate-on, unlocked behaviour.
        let immediate = TestApp::new("key-fob-start-flag", true);
        assert!(!immediate.app.vehicle.locked());
        assert!(immediate.app.vehicle.can().is_ignition_on());
        assert!(immediate.app.session.is_powered());
        assert_eq!(immediate.app.vehicle.upper_display(), UpperDisplay::Cluster);

        // `--vnc` attach starts unlocked with ignition on and Cluster, even without `--start`.
        let attach_dir =
            std::env::temp_dir().join(format!("nactwin-app-key-fob-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&attach_dir);
        std::fs::create_dir_all(&attach_dir).unwrap();
        let attach_session = Session::new(
            Arc::new(TestFirmware),
            Arc::new(ControlledLauncher {
                stopped: Arc::new(AtomicBool::new(false)),
                switched_off: Arc::new(AtomicBool::new(false)),
                shutdown_modes: Arc::new(Mutex::new(Vec::new())),
                force_stopped: Arc::new(AtomicBool::new(false)),
                done: Arc::new(AtomicBool::new(false)),
                startup: Arc::new(Mutex::new(None)),
                endpoints: test_endpoints(),
                atb: None,
            }),
            attach_dir.join("cache"),
            Record::new(&attach_dir),
            IdentityStore::new(&attach_dir),
            || {},
        );
        let attached = NactwinApp::new(
            &egui::Context::default(),
            attach_session,
            Config {
                files: Vec::new(),
                attach: Some("127.0.0.1:1".parse().unwrap()),
                attach_console: None,
                attach_touch: None,
                attach_vuc: None,
                enlarge_console: false,
                telematics_box: false,
                cluster_guidance: crate::dashboard::DEFAULT_CLUSTER_GUIDANCE,
                start: false,
                screenshot: None,
                data_dir: attach_dir.clone(),
                machine_dir: attach_dir.clone(),
                settings: UserSettings::default(),
            },
        );
        assert!(!attached.vehicle.locked());
        assert!(attached.vehicle.can().is_ignition_on());
        assert_eq!(attached.vehicle.upper_display(), UpperDisplay::Cluster);
        let _ = std::fs::remove_dir_all(&attach_dir);
    }

    #[test]
    fn unexpected_exit_while_ignition_off_sleeps_bsi_so_door_wake_can_reboot() {
        let mut t = TestApp::new("unexpected-exit-bsi", true);
        // Switch ignition off via START/STOP: unit stays running in after-run (bus awake).
        t.app.input.send(InputEvent::Key {
            key: Key::Panel(PanelKey::StartStop),
            action: KeyAction::Press,
        });
        t.frame(false);
        assert!(!t.app.vehicle.can().is_ignition_on());
        assert!(t.app.vehicle.can().life_phase.is_awake());

        // Machine exits unexpectedly while ignition is off: BSI goes to sleep and upper panel Dark.
        t.done.store(true, Ordering::SeqCst);
        t.frame(false);
        assert!(matches!(t.app.session.phase(), Phase::Stopped { .. }));
        assert!(!t.app.vehicle.can().life_phase.is_awake());
        assert_eq!(t.app.vehicle.upper_display(), UpperDisplay::Dark);

        // Opening the driver's door wakes the BSI and re-boots the unit.
        t.done.store(false, Ordering::SeqCst);
        t.app.apply_sidebar_actions(&t.ctx, vec![SidebarAction::DriverDoor(true)], Instant::now());
        assert!(t.app.vehicle.can().life_phase.is_awake());
        assert!(t.app.session.is_powered());
    }

    #[test]
    fn attached_power_off_keeps_vuc_link_open_without_reconnect_spin() {
        use nac_vuc::protocol::{GuestMessage, VERSION};
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            assert_eq!(line.trim_end(), "hello 1");
            stream
                .write_all(
                    format!("{}power off\n", GuestMessage::Hello { version: VERSION }.line())
                        .as_bytes(),
                )
                .unwrap();
            stream.flush().unwrap();
            done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            stream.set_nonblocking(true).unwrap();
            let mut probe = [0u8; 64];
            let closed = loop {
                match stream.read(&mut probe) {
                    Ok(0) => break true,
                    Ok(_) => continue,
                    Err(_) => break false,
                }
            };
            listener.set_nonblocking(true).unwrap();
            let reconnected = listener.accept().is_ok();
            drop(reader);
            drop(stream);
            (closed, reconnected)
        });

        let mut t = TestApp::new("attach-power-off", false);
        t.app.attach = Some("127.0.0.1:1".parse().unwrap());
        t.app.attach_vuc = Some(addr);
        t.app.vehicle.set_ignition(true);
        let deadline = Instant::now() + Duration::from_secs(5);
        while t.app.vehicle.can().life_phase.is_awake() {
            assert!(Instant::now() < deadline, "timed out waiting for standby");
            assert!(!server.is_finished(), "VUC test server exited unexpectedly");
            t.frame(false);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*t.app.vuc_sync.lock().unwrap(), t.app.vuc_sync_messages());
        // Pump several more frames: the link must stay on the single original connection.
        for _ in 0..10 {
            t.frame(false);
        }
        assert_eq!(t.app.controls.target(), Some(addr));
        let _ = done_tx.send(());
        let (closed, reconnected) = server.join().unwrap();
        assert!(!closed, "original VUC link must remain open on attached power off");
        assert!(!reconnected, "must not reconnect-spin on power off");
    }

    #[test]
    fn dropping_a_unit_key_and_license_recognises_them_by_content_without_saving_key_paths() {
        use crate::firmware::PackageFirmware;
        use nac_firmware::Artifact;
        use nac_firmware::testutil::{
            LengthForm, TempDir, TestPackage, device_key_pem, key_pem, license,
        };

        let temp = TempDir::new("nactwin-app-unit-keys");
        let dir = temp.path().to_owned();

        let device_path = dir.join("unit_secret_blob");
        let license_path = dir.join("signed_unit_file");
        std::fs::write(&device_path, device_key_pem()).unwrap();
        std::fs::write(&license_path, license(&key_pem(), LengthForm::Minimal)).unwrap();
        let pkg_path =
            TestPackage::firmware_version("21.08.90.52_NAC-r0", b"synthetic rootfs", 2).write(&dir);

        // Pre-populate the other four artifacts so preparation genuinely unwraps the license and
        // decrypts rootfs.ubifs from the synthetic package.
        let fw_cache = dir.join("cache").join("firmware").join("0001");
        std::fs::create_dir_all(&fw_cache).unwrap();
        for artifact in Artifact::ALL {
            if artifact != Artifact::Rootfs {
                std::fs::write(fw_cache.join(artifact.file_name()), artifact.name()).unwrap();
            }
        }

        let key_cache = dir.join("keys");
        let firmware = Arc::new(PackageFirmware::new(key_cache.clone()));
        let stopped = Arc::new(AtomicBool::new(false));
        let launcher = Arc::new(ControlledLauncher {
            stopped,
            switched_off: Arc::new(AtomicBool::new(false)),
            shutdown_modes: Arc::new(Mutex::new(Vec::new())),
            force_stopped: Arc::new(AtomicBool::new(false)),
            done: Arc::new(AtomicBool::new(false)),
            startup: Arc::new(Mutex::new(None)),
            endpoints: test_endpoints(),
            atb: None,
        });
        let ctx = Context::default();
        let session = Session::new(
            firmware,
            launcher,
            dir.join("cache"),
            Record::new(&dir),
            IdentityStore::new(&dir),
            || {},
        );
        let config = Config {
            files: Vec::new(),
            attach: None,
            attach_console: None,
            attach_touch: None,
            attach_vuc: None,
            enlarge_console: false,
            telematics_box: false,
            cluster_guidance: crate::dashboard::DEFAULT_CLUSTER_GUIDANCE,
            start: false,
            screenshot: None,
            data_dir: dir.clone(),
            machine_dir: dir.clone(),
            settings: UserSettings::default(),
        };
        let mut app = NactwinApp::new(&ctx, session, config);

        #[derive(Debug)]
        struct TestDroppedFile(PathBuf);
        impl egui::DroppedFile for TestDroppedFile {
            fn path(&self) -> &Path {
                &self.0
            }
            fn bytes(&self) -> Result<Vec<u8>, String> {
                std::fs::read(&self.0).map_err(|e| e.to_string())
            }
        }

        let dropped: Vec<egui::DroppedFileHandle> =
            [device_path.clone(), license_path.clone(), pkg_path]
                .into_iter()
                .map(|path| Arc::new(TestDroppedFile(path)) as egui::DroppedFileHandle)
                .collect();
        let drop_input = RawInput {
            screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 800.0))),
            dropped_files: dropped,
            ..Default::default()
        };
        let _ = crate::ui::test_frame(&ctx, drop_input, |ui| app.show(ui));

        let deadline = Instant::now() + Duration::from_secs(5);
        while app.session.is_inspecting() {
            assert!(Instant::now() < deadline, "inspection timed out");
            thread::sleep(Duration::from_millis(5));
            let input = RawInput {
                screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 800.0))),
                ..Default::default()
            };
            let _ = crate::ui::test_frame(&ctx, input, |ui| app.show(ui));
        }

        assert!(app.session.media().key.is_some());
        assert!(app.session.media().license.is_some());
        assert!(app.session.media().firmware.is_some());

        // Power on to run real PackageFirmware::prepare with the dropped device key and license.
        app.session.power_on();
        let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
        while !matches!(app.session.phase(), Phase::Running { .. }) {
            assert!(Instant::now() < deadline, "preparation timed out: {:?}", app.session.phase());
            thread::sleep(Duration::from_millis(5));
            let input = RawInput {
                screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 800.0))),
                ..Default::default()
            };
            let _ = crate::ui::test_frame(&ctx, input, |ui| app.show(ui));
        }

        assert_eq!(
            std::fs::read(fw_cache.join(Artifact::Rootfs.file_name())).unwrap(),
            b"synthetic rootfs"
        );

        let input = RawInput {
            screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 800.0))),
            ..Default::default()
        };
        let output = crate::ui::test_frame(&ctx, input, |ui| app.show(ui));
        let labels: Vec<&str> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&"key"), "key chip should be visible: {labels:?}");
        assert!(labels.contains(&"unit license"), "license chip should be visible: {labels:?}");
        assert!(
            app.session.notices().iter().any(|n| n.text == "key recognised"),
            "notices: {:?}",
            app.session.notices()
        );
        assert!(
            app.session.notices().iter().any(|n| n.text == "unit license recognised"),
            "notices: {:?}",
            app.session.notices()
        );
        assert!(
            app.session
                .notices()
                .iter()
                .any(|n| n.text == "device key recognised; license opened; key for 21.08.90.52"),
            "notices: {:?}",
            app.session.notices()
        );
        // Key filenames/paths must never appear in notices, settings.json, or key cache.
        for notice in app.session.notices() {
            assert!(!notice.text.contains("unit_secret_blob"), "key path leaked: {}", notice.text);
            assert!(
                !notice.text.contains("signed_unit_file"),
                "license name leaked: {}",
                notice.text
            );
        }
        assert!(!dir.join(crate::settings::FILE).exists());
        assert!(!key_cache.exists(), "derived key must not be persisted into key cache");
    }

    #[test]
    fn battery_disconnected_status_renders_in_sidebar_and_bar_and_is_ignored_when_attached() {
        let mut t = TestApp::new("battery-ui", true);
        let now = Instant::now();
        t.app.apply_sidebar_actions(&t.ctx, vec![SidebarAction::DisconnectBattery], now);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1400.0, 900.0))),
            ..Default::default()
        };
        let output = crate::ui::test_frame(&t.ctx, input.clone(), |ui| t.app.show(ui));
        let texts: Vec<&str> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"Battery disconnected"), "sidebar title: {texts:?}");
        assert!(texts.contains(&"battery disconnected"), "status bar: {texts:?}");
        assert!(texts.contains(&"Reconnect battery"), "vehicle button: {texts:?}");

        // Attached mode ignores DisconnectBattery / ReconnectBattery actions.
        let mut attached = TestApp::new("battery-attached", false);
        attached.app.attach = Some("127.0.0.1:1".parse().unwrap());
        attached.app.apply_sidebar_actions(
            &attached.ctx,
            vec![SidebarAction::DisconnectBattery],
            now,
        );
        assert!(attached.app.vehicle.battery_connected());
    }

    #[test]
    fn disconnecting_battery_while_sos_is_held_cancels_hold_and_never_starts_call() {
        use std::net::{Ipv4Addr, TcpListener};

        let start_box = || {
            let listen = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let (usb, network, mqtt) = (listen(), listen(), listen());
            let links = nac_atb::Links {
                usb: usb.local_addr().unwrap(),
                network: network.local_addr().unwrap(),
                mqtt: mqtt.local_addr().unwrap(),
            };
            nac_atb::TelematicsBox::start(
                links,
                nac_atb::Identity::atb2_eu(),
                nac_atb::Fix::PARKED,
                None,
            )
            .unwrap()
        };

        let now = Instant::now();

        // Case 1: DisconnectBattery cancels the pending hold via `Control::cancel_hold` even if
        // no release edge ever arrives afterwards.
        let mut box_cut = start_box();
        let control_cut = box_cut.control();
        let mut t_cut = TestApp::new_with_devices(
            "sos-battery-cut",
            true,
            test_endpoints(),
            Some(control_cut.clone()),
        );
        t_cut.app.input.send(InputEvent::Key {
            key: Key::Roof(nac_atb::Button::Sos),
            action: KeyAction::Press,
        });
        t_cut.app.handle_input(&t_cut.ctx, now);
        t_cut.app.apply_sidebar_actions(&t_cut.ctx, vec![SidebarAction::DisconnectBattery], now);
        // Pressing down again while disconnected is ignored.
        t_cut.app.roof_button(nac_atb::Button::Sos, true);

        // Case 2: If battery_connected flips false before a synthetic release arrives,
        // `roof_button(..., false)` still forwards the release rather than dropping it.
        let mut box_rel = start_box();
        let control_rel = box_rel.control();
        let mut t_rel = TestApp::new_with_devices(
            "sos-battery-release",
            true,
            test_endpoints(),
            Some(control_rel.clone()),
        );
        t_rel.app.roof_button(nac_atb::Button::Sos, true);
        t_rel.app.vehicle.disconnect_battery();
        t_rel.app.roof_button(nac_atb::Button::Sos, false);
        t_rel.app.roof_button(nac_atb::Button::Sos, true);

        // Wait past HOLD_TO_CALL once for both boxes: neither may place a call.
        thread::sleep(nac_atb::telematics::HOLD_TO_CALL + Duration::from_millis(250));
        assert_eq!(control_cut.state().call, None);
        assert_eq!(control_rel.state().call, None);
        box_cut.stop();
        box_rel.stop();
    }

    #[test]
    fn step_logic_resets_car_origin_on_fresh_boot_and_forwards_live_fixes() {
        use crate::bsi::{DrivingCommand, GearSelector};
        use crate::settings::Place;

        struct MovingMachine {
            endpoints: Endpoints,
            place: Place,
            moves: Arc<Mutex<Vec<nac_gnss::fix::Fix>>>,
            done: Arc<AtomicBool>,
        }
        impl Machine for MovingMachine {
            fn endpoints(&self) -> &Endpoints {
                &self.endpoints
            }
            fn place(&self) -> Option<Place> {
                Some(self.place)
            }
            fn move_car(&mut self, fix: nac_gnss::fix::Fix, _sky_open: bool) {
                self.moves.lock().unwrap().push(fix);
            }
            fn state(&mut self) -> MachineState {
                if self.done.load(Ordering::SeqCst) {
                    MachineState::Exited { reason: "stopped".into() }
                } else {
                    MachineState::Running
                }
            }
            fn stop(&mut self) {
                self.done.store(true, Ordering::SeqCst);
            }
        }
        struct MovingLauncher {
            place: Place,
            moves: Arc<Mutex<Vec<nac_gnss::fix::Fix>>>,
            done: Arc<AtomicBool>,
        }
        impl Launcher for MovingLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                _settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                _cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                self.done.store(false, Ordering::SeqCst);
                Ok(Box::new(MovingMachine {
                    endpoints: test_endpoints(),
                    place: self.place,
                    moves: Arc::clone(&self.moves),
                    done: Arc::clone(&self.done),
                }))
            }
        }

        let munich = Place::new(48.1351, 11.5820, 519.0).unwrap();
        let moves = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let root =
            std::env::temp_dir().join(format!("nactwin-app-gnss-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ctx = Context::default();
        let session = Session::new(
            Arc::new(TestFirmware),
            Arc::new(MovingLauncher {
                place: munich,
                moves: Arc::clone(&moves),
                done: Arc::clone(&done),
            }),
            root.join("cache"),
            Record::new(root.join("machine")),
            IdentityStore::new(&root),
            || {},
        );
        let mut settings = UserSettings::default();
        settings.set_place(Some(munich), None);
        let config = Config {
            files: vec![PathBuf::from("fw.tar")],
            attach: None,
            attach_console: None,
            attach_touch: None,
            attach_vuc: None,
            enlarge_console: false,
            telematics_box: false,
            cluster_guidance: crate::dashboard::DEFAULT_CLUSTER_GUIDANCE,
            start: true,
            screenshot: None,
            data_dir: root.join("data"),
            machine_dir: root.join("machine"),
            settings,
        };
        let mut app = NactwinApp::new(&ctx, session, config);

        // Wait for the fresh boot to become Running; first forwarded fix must be Munich (not Hamburg).
        let mut now = Instant::now();
        let deadline = now + FRAME_WAIT_TIMEOUT;
        while !app.session.is_running() {
            assert!(Instant::now() < deadline, "session did not reach Running");
            now += Duration::from_millis(10);
            app.step_logic(&ctx, now);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.vehicle.dynamics().gnss_fix(), munich.parked());
        assert!(
            moves.lock().unwrap().iter().all(|f| (f.latitude - munich.latitude()).abs() < 1e-6),
            "stale Hamburg pose must never reach a Munich boot: {:?}",
            moves.lock().unwrap()
        );

        // Driving forward streams moving fixes northward from Munich.
        app.drive_vehicle(now, |v| v.brake_and_shift(GearSelector::Drive));
        app.apply_sidebar_actions(
            &ctx,
            vec![SidebarAction::Driving(DrivingCommand::Pedals { gas: 50.0, brake: 0.0 })],
            now,
        );
        for _ in 0..35 {
            now += Duration::from_millis(100);
            app.step_logic(&ctx, now);
        }
        let driven = *moves.lock().unwrap().last().expect("live fix forwarded");
        assert!(driven.speed > 5.0 && driven.latitude > munich.latitude(), "{driven:?}");

        // Stopping and rebooting finds the car where it stopped (parked at driven position, not reset).
        done.store(true, Ordering::SeqCst);
        now += Duration::from_millis(10);
        app.step_logic(&ctx, now);
        moves.lock().unwrap().clear();
        app.session.power_on();
        let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
        while !app.session.is_running() {
            assert!(Instant::now() < deadline, "reboot did not reach Running");
            now += Duration::from_millis(10);
            app.step_logic(&ctx, now);
            thread::sleep(Duration::from_millis(5));
        }
        let after_reboot = app.vehicle.dynamics().gnss_fix();
        assert_eq!(after_reboot.speed, 0.0);
        assert!(
            (after_reboot.latitude - driven.latitude).abs() < 1e-6,
            "restarted unit must find the car where it stood: {after_reboot:?} vs {driven:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fresh_app_in_d_drives_hamburg_loop_at_speed_limits_and_stops_in_p() {
        use crate::bsi::{DrivingCommand, GearSelector};

        let root =
            std::env::temp_dir().join(format!("nactwin-app-hamburg-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ctx = Context::default();
        let session = Session::new(
            Arc::new(TestFirmware),
            Arc::new(ControlledLauncher {
                stopped: Arc::new(AtomicBool::new(false)),
                switched_off: Arc::new(AtomicBool::new(false)),
                shutdown_modes: Arc::new(Mutex::new(Vec::new())),
                force_stopped: Arc::new(AtomicBool::new(false)),
                done: Arc::new(AtomicBool::new(false)),
                startup: Arc::new(Mutex::new(None)),
                endpoints: test_endpoints(),
                atb: None,
            }),
            root.join("cache"),
            Record::new(root.join("machine")),
            IdentityStore::new(&root),
            || {},
        );
        let config = Config {
            files: Vec::new(),
            attach: None,
            attach_console: None,
            attach_touch: None,
            attach_vuc: None,
            enlarge_console: false,
            telematics_box: false,
            cluster_guidance: crate::dashboard::DEFAULT_CLUSTER_GUIDANCE,
            start: false,
            screenshot: None,
            data_dir: root.join("data"),
            machine_dir: root.join("machine"),
            settings: UserSettings::default(),
        };
        let mut app = NactwinApp::new(&ctx, session, config);
        let mut now = Instant::now();

        // Ignition and autopilot on, nothing else: the car drives off along the Hamburg loop.
        app.drive_vehicle(now, |v| v.switch_ignition(true, now));
        app.apply_route_command(RouteCommand::Autopilot(true), now);

        let start_pos = app.vehicle.dynamics().pose().position;
        let mut max_kmh = 0.0_f64;
        // 3 minutes (180 s) of simulated driving along Ring 2 (50 km/h urban stretch).
        for _ in 0..1800 {
            now += Duration::from_millis(100);
            app.step_logic(&ctx, now);
            max_kmh = max_kmh.max(app.vehicle.dynamics().speed_mps() * 3.6);
        }
        let end_pos = app.vehicle.dynamics().pose().position;
        let straight_km = start_pos.distance_km(&end_pos);
        assert!(
            max_kmh > 42.0 && max_kmh <= 70.0,
            "expected about Ring 2's 50 km/h speed limit, peaked at {max_kmh:.1} km/h"
        );
        assert!(
            straight_km > 1.5,
            "car should have driven > 1.5 km along Hamburg Ring 2 in 3 min, moved {straight_km:.2} km"
        );

        // Brake to a halt, then shift lever to P: car stops and stays stopped in P.
        app.drive_vehicle(now, |v| {
            v.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 100.0 })
        });
        for _ in 0..50 {
            now += Duration::from_millis(100);
            app.step_logic(&ctx, now);
        }
        assert_eq!(app.vehicle.dynamics().speed_mps(), 0.0);
        app.drive_vehicle(now, |v| {
            v.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 })
        });
        app.drive_vehicle(now, |v| v.brake_and_shift(GearSelector::Park));
        let parked_pos = app.vehicle.dynamics().pose().position;
        for _ in 0..20 {
            now += Duration::from_millis(100);
            app.step_logic(&ctx, now);
        }
        assert_eq!(app.vehicle.dynamics().speed_mps(), 0.0);
        assert_eq!(app.vehicle.dynamics().pose().position, parked_pos);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn release_lost_controls_releases_held_wheel_and_keeps_pedals_without_drawing() {
        use crate::bsi::{DrivingCommand, GearSelector};

        let mut test = TestApp::new("lost-controls-driving", false);
        let now = Instant::now();
        test.app.drive_vehicle(now, |v| v.switch_ignition(true, now));
        test.app.drive_vehicle(now, |v| v.brake_and_shift(GearSelector::Drive));
        test.app.drive_vehicle(now, |v| v.apply_driving(DrivingCommand::Steering(Some(45))));
        test.app.drive_vehicle(now, |v| {
            v.apply_driving(DrivingCommand::Pedals { gas: 30.0, brake: 0.0 })
        });
        assert!(test.app.vehicle().dynamics().steering_wheel_held());
        assert_eq!(test.app.vehicle().dynamics().user_pedals(), Some((30.0, 0.0)));

        // Window loses focus (no UI draw): step_logic releases the wheel directly while pedals
        // keep their pressure.
        let mut raw = egui::RawInput { focused: false, ..Default::default() };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(false);
        test.ctx.begin_pass(raw);
        test.app.step_logic(&test.ctx, now + Duration::from_millis(100));
        let mut output = test.ctx.end_pass();
        output.textures_delta.clear();

        assert!(
            !test.app.vehicle().dynamics().steering_wheel_held(),
            "held wheel must be released when window loses focus without drawing"
        );
        assert_eq!(
            test.app.vehicle().dynamics().user_pedals(),
            Some((30.0, 0.0)),
            "pedals must keep their pressure when window loses focus"
        );
    }

    #[test]
    fn weather_place_follows_last_route_command_not_boot_or_live_position() {
        use crate::bsi::GearSelector;
        use crate::route::RoutePoint;
        use nac_broadcast::geo::Position;

        struct PlaceMachine {
            endpoints: Endpoints,
            place: Place,
        }
        impl Machine for PlaceMachine {
            fn endpoints(&self) -> &Endpoints {
                &self.endpoints
            }
            fn place(&self) -> Option<Place> {
                Some(self.place)
            }
            fn state(&mut self) -> MachineState {
                MachineState::Running
            }
            fn stop(&mut self) {}
        }
        struct PlaceLauncher(Place);
        impl Launcher for PlaceLauncher {
            fn launch(
                &self,
                _image: &BootImage,
                _settings: &EffectiveSettings,
                _vuc_traffic: Arc<Traffic>,
                _cancel: &Stop,
            ) -> Result<Box<dyn Machine>, MachineError> {
                Ok(Box::new(PlaceMachine { endpoints: test_endpoints(), place: self.0 }))
            }
        }

        let munich = Place::new(48.1351, 11.5820, 519.0).unwrap();
        let berlin = Place::new(52.5200, 13.4050, 34.0).unwrap();
        let root =
            std::env::temp_dir().join(format!("nactwin-app-weather-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ctx = Context::default();
        let session = Session::new(
            Arc::new(TestFirmware),
            Arc::new(PlaceLauncher(munich)),
            root.join("cache"),
            Record::new(root.join("machine")),
            IdentityStore::new(&root),
            || {},
        );
        let mut settings = UserSettings::default();
        settings.set_place(Some(munich), None);
        let config = Config {
            files: vec![PathBuf::from("fw.tar")],
            attach: None,
            attach_console: None,
            attach_touch: None,
            attach_vuc: None,
            enlarge_console: false,
            telematics_box: false,
            cluster_guidance: crate::dashboard::DEFAULT_CLUSTER_GUIDANCE,
            start: true,
            screenshot: None,
            data_dir: root.join("data"),
            machine_dir: root.join("machine"),
            settings,
        };
        let mut app = NactwinApp::new(&ctx, session, config);
        let mut now = Instant::now();
        // Wait for test launcher to reach Running so session.place() is Some(munich).
        for _ in 0..50 {
            app.session.poll();
            if app.session.is_running() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.session.is_running());
        assert_eq!(app.weather_place(), Some(munich));

        // FreeDriving command updates weather place away from the machine's boot place.
        app.apply_route_command(RouteCommand::FreeDriving(berlin), now);
        assert_eq!(app.weather_place(), Some(berlin));

        // Route command updates weather place to the route's start and keeps it there while driving.
        let route = Arc::new(
            Route::from_points(&[
                RoutePoint {
                    position: Position::new(53.5400, 9.9500),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(false),
                },
                RoutePoint {
                    position: Position::new(53.5600, 9.9500),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(false),
                },
            ])
            .unwrap(),
        );
        let expected_start = Place::new(53.5400, 9.9500, 0.0).unwrap();
        app.apply_route_command(RouteCommand::Route(route), now);
        assert_eq!(app.weather_place(), Some(expected_start));

        // Drive away from the start: weather place stays at the route's start, not live position.
        app.drive_vehicle(now, |v| v.brake_and_shift(GearSelector::Drive));
        for _ in 0..80 {
            now += Duration::from_millis(100);
            app.drive_vehicle(now, |v| v.tick(now));
        }
        assert!(app.vehicle().dynamics().pose().position.latitude > 53.5405);
        assert_eq!(app.weather_place(), Some(expected_start));
        let _ = std::fs::remove_dir_all(&root);
    }
}
