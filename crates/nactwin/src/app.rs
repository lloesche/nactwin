//! The window: the cockpit in the middle, a status bar below, a sidebar with everything the app
//! has to say (the head unit's state, settings, logs, input, files). The cockpit shows only what
//! the car would, plus a laptop on the head unit's serial console; START/STOP powers the head
//! unit. Ties the session (files → boot image → machine), the display and console connections
//! and the dashboard together.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nac_lvds::host::TouchLink;
use nac_lvds::panel::Finger;

use eframe::egui::{
    self, Align, Color32, ColorImage, Context, CornerRadius, Layout, Panel, RichText, Stroke,
    TextureHandle, TextureOptions, Ui, ViewportCommand, vec2,
};

use crate::activity::{self, Board, Monitor, Sources};
use crate::console::SerialLink;
use crate::dashboard::{Dashboard, Displays, Video};
use crate::events::{
    self, EventLog, InputEvent, InputReceiver, InputSender, Key, KeyAction, Touch, TouchPhase, Unit,
};
use crate::firmware::FileKind;
use crate::net::Status;
use crate::screenshot::Screenshot;
use crate::session::{Phase, Session};
use crate::settings::UserSettings;
use crate::sidebar::{DisplayInfo, Sidebar, SidebarView};
use crate::ui::{ChipState, GOOD, MUTED, chip_state, console_toggle};
use crate::usb::UsbPassthrough;
use crate::vnc::{self, Area, OutputAreas, VncClient};
use crate::vuc::VucSession;
use nac_image::update::System;
use nac_vuc::can::ClusterDisplayMode;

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
    attach: Option<SocketAddr>,
    attach_console: Option<SocketAddr>,
    attach_touch: Option<SocketAddr>,
    attach_vuc: Option<SocketAddr>,
    display: Option<Display>,
    /// The serial line to the machine's console, kept after the machine stops so its last
    /// words stay readable.
    console: Option<SerialLink>,
    dashboard: Dashboard,
    input: InputSender,
    input_rx: InputReceiver,
    log: EventLog,
    /// The touchscreen's link to the machine: touches on the cockpit's screen go to the unit.
    touchscreen: Option<TouchLink>,
    /// The live VUC session (keys, wheels, cluster CAN state and watchdog reports) while the
    /// ignition is on: the switch-off needs the VUC link to itself.
    controls: Option<VucSession>,
    /// The devices' activity: what reads it, and the lights it makes.
    activity: Monitor,
    lights: Board,
    /// Physical host USB devices bridged to the running machine.
    usb: UsbPassthrough,
    show_sidebar: bool,
    screenshot: Option<Screenshot>,
    /// Tracks window-close interception: first close runs the VUC fast shutdown, second forces kill.
    closing: Closing,
}

/// How a change to the vehicle's ignition affects the head unit's power.
#[derive(Clone, Copy)]
enum Power {
    On,
    SwitchOff,
    Cut,
}

/// How often the window repaints while waiting for the emulator worker to finish shutting down.
const CLOSE_POLL_INTERVAL: Duration = Duration::from_millis(100);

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

/// The textures made from the machine's dual-output framebuffer.
struct Outputs {
    /// The outputs' pictures, while the guest has them switched on.
    touchscreen: Option<TextureHandle>,
    cluster: Option<TextureHandle>,
    /// Last cluster display mode sent to the unit; leaving `FullScreen` drops `cluster` until the
    /// right half receives fresh damage in `FullScreen`.
    cluster_mode: ClusterDisplayMode,
}

/// The connection to the machine's display and the textures made from it.
struct Display {
    client: VncClient,
    outputs: Outputs,
}

impl NactwinApp {
    pub fn new(ctx: &Context, mut session: Session, config: Config) -> Self {
        style(ctx);
        session.set_settings(config.settings.effective());
        session.add_files(config.files);
        let sidebar = Sidebar::new(config.data_dir, config.machine_dir, config.settings);
        let mut dashboard = Dashboard::new(ctx, config.telematics_box);
        dashboard.cluster_guidance = config.cluster_guidance;
        // A unit attached to is running, so the car is on; the ignition powers only a unit
        // started here.
        dashboard.vehicle.set_ignition(config.start || config.attach.is_some());
        if config.attach.is_none() {
            session.set_power(config.start);
        }
        dashboard.console_enlarged = config.enlarge_console;
        let (input, input_rx) = events::channel();
        NactwinApp {
            session,
            sidebar,
            attach: config.attach,
            attach_console: config.attach_console,
            attach_touch: config.attach_touch,
            attach_vuc: config.attach_vuc,
            display: None,
            console: None,
            dashboard,
            input,
            input_rx,
            log: EventLog::new(200),
            touchscreen: None,
            controls: None,
            activity: {
                let ctx = ctx.clone();
                Monitor::spawn(move || ctx.request_repaint())
            },
            lights: Board::default(),
            usb: {
                let ctx = ctx.clone();
                UsbPassthrough::spawn(move || ctx.request_repaint())
            },
            show_sidebar: true,
            screenshot: config.screenshot.map(|s| Screenshot::new(s.path, s.after_secs)),
            closing: Closing::Open,
        }
    }

    /// Replaces the default file-manager opener (for headless tests).
    pub fn with_folder_opener(mut self, opener: FolderOpener) -> Self {
        self.sidebar.set_folder_opener(opener);
        self
    }

    /// The current user settings model (persisted settings and one-run CLI overrides).
    pub fn settings(&self) -> &UserSettings {
        self.sidebar.settings()
    }

    /// The display to show: the running machine's, or the one given to attach to.
    fn display_target(&self) -> Option<SocketAddr> {
        match self.session.phase().endpoints() {
            Some(endpoints) => Some(endpoints.vnc),
            None => self.attach,
        }
    }

    fn update_display(&mut self, ctx: &Context) {
        let target = self.display_target();
        let cluster_mode = self.dashboard.cluster_display_mode(self.car_awake());
        if self.display.as_ref().map(|d| d.client.addr()) != target {
            self.display = target.map(|addr| {
                let ctx = ctx.clone();
                Display::new(VncClient::spawn(addr, move || ctx.request_repaint()), cluster_mode)
            });
        }
        if let Some(display) = &mut self.display {
            display.refresh(ctx, cluster_mode);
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
    fn update_touchscreen(&mut self) {
        let target = self.touch_target();
        if self.touchscreen.as_ref().map(TouchLink::addr) != target {
            self.touchscreen = target.map(TouchLink::spawn);
        }
    }

    /// The VUC link to feed: the running machine's (not while switching off, which needs the link
    /// to itself), or the one given to attach to, while the ignition is on.
    fn controls_target(&self) -> Option<SocketAddr> {
        if !self.dashboard.vehicle.ignition() {
            return None;
        }
        match self.session.phase() {
            Phase::Running { endpoints, .. } => endpoints.vuc,
            Phase::SwitchingOff { .. } => None,
            _ => self.attach_vuc,
        }
    }

    /// Keeps the VUC session on the machine's VUC while it runs with the ignition on (not while
    /// it switches off: the switch-off needs the link).
    fn update_controls(&mut self, ctx: &Context) {
        let target = self.controls_target();
        let cluster_display = self.dashboard.cluster_display_mode(self.car_awake());
        if self.controls.as_ref().map(|v| v.link().addr()) != target {
            // Counting into the unit's VUC traffic, which its switch-off adds to.
            let traffic = self.session.vuc_traffic().cloned().unwrap_or_default();
            self.controls = target.map(|addr| {
                let ctx = ctx.clone();
                VucSession::spawn(
                    addr,
                    traffic,
                    self.settings().saved().language,
                    cluster_display,
                    move || ctx.request_repaint(),
                )
            });
        }
        let reports = self.controls.as_ref().map(VucSession::drain_watchdog_reports);
        for reset in reports.into_iter().flatten() {
            if reset {
                self.session.report_error(
                    "The unit's watchdog fired: its lifesign stopped, and the VUC reset it.",
                );
            } else {
                self.session.report_info(
                    "The unit's lifesign stopped: its watchdog would have reset it (reset is off).",
                );
            }
        }
    }

    /// Cuts the power once START/STOP has been held long enough after switching the ignition
    /// off (a unit attached to runs elsewhere and keeps its power), and wakes the frame loop
    /// when that is due.
    fn watch_power_cut(&mut self, ctx: &Context) {
        let vehicle = &mut self.dashboard.vehicle;
        let now = Instant::now();
        if vehicle.take_power_cut(now) {
            if self.attach.is_none() {
                self.session.cut_power();
                ctx.request_repaint();
            }
        } else if let Some(at) = vehicle.power_cut_at() {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        }
    }

    /// Sets the vehicle's ignition and the head unit's power, freeing the single-client VUC link
    /// before switching off or cutting power and keeping USB passthrough in sync.
    fn set_power(&mut self, ctx: &Context, power: Power) {
        let on = matches!(power, Power::On);
        self.dashboard.vehicle.set_ignition(on);
        // The ignition switched off frees the VUC link before the switch-off or supply failure
        // needs it.
        self.update_controls(ctx);
        // The ignition powers the head unit, unless it runs elsewhere (attached to).
        if self.attach.is_none() {
            match power {
                Power::On => self.session.set_power(true),
                Power::SwitchOff => self.session.set_power(false),
                Power::Cut => self.session.cut_power(),
            }
        }
        self.update_usb();
    }

    /// Whether the car is currently awake (attached to an external unit, or session active).
    fn car_awake(&self) -> bool {
        self.attach.is_some() || self.session.phase().unit_awake()
    }

    fn handle_input(&mut self, ctx: &Context) {
        let now = Instant::now();
        let events: Vec<_> = self.input_rx.drain().collect();
        for event in events {
            self.log.push(event);
            if event.owner() == Unit::Vehicle {
                self.dashboard.vehicle.apply(&event, now);
                let power =
                    if self.dashboard.vehicle.ignition() { Power::On } else { Power::SwitchOff };
                self.set_power(ctx, power);
                ctx.request_repaint();
            }
            let upper = self.dashboard.vehicle.upper_display(self.car_awake());
            if self.dashboard.apply_input(&event, upper, now) {
                ctx.request_repaint();
            }
            if let InputEvent::Key { key: Key::Roof(button), action: KeyAction::Press } = event {
                self.press_roof_button(button);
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
            if let Some(link) = self.controls.as_ref().map(VucSession::link) {
                match event {
                    InputEvent::Key { key, action } => {
                        if let Some(key) = key.vuc_key() {
                            link.key(key, action == KeyAction::Press);
                        }
                    }
                    InputEvent::Rotate { rotary, steps } => {
                        if let Some(rotary) = rotary.vuc_rotary() {
                            link.turn(rotary, steps);
                        }
                    }
                    InputEvent::LimitCruise(_) | InputEvent::Touch(_) => {}
                }
            }
        }
    }

    /// A roof button goes to the running machine's telematics box, which places the call.
    fn press_roof_button(&self, button: nac_atb::Button) {
        let Some(telematics_box) = self.session.telematics_box() else {
            log::info!("{} pressed: no telematics box is running", button.label());
            return;
        };
        telematics_box.press(button);
    }

    /// The telematics box's call, which lights its roof button.
    fn update_telematics_box(&mut self) {
        let call = self.session.telematics_box().and_then(|control| control.state().call);
        self.dashboard.roof_call = call;
    }

    /// The running machine's QMP endpoint for physical USB passthrough; cleared as soon as the
    /// unit switches off or stops so attached devices return to the host at once.
    fn usb_target(&self) -> Option<SocketAddr> {
        match self.session.phase() {
            Phase::Running { endpoints, .. } => endpoints.qmp,
            _ => None,
        }
    }

    fn update_usb(&mut self) {
        self.usb.set_sidebar_visible(self.show_sidebar);
        self.usb.set_target(self.usb_target());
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
                .or_else(|| self.controls.as_ref().map(|v| Arc::clone(v.link().traffic()))),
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
            cluster_map: outputs.and_then(|o| o.cluster.as_ref()).map(video),
        }
    }

    fn display_info(&self) -> Option<DisplayInfo> {
        self.display.as_ref().map(|d| DisplayInfo {
            addr: d.client.addr(),
            status: d.client.status(),
            has_picture: d.outputs.touchscreen.is_some(),
        })
    }

    /// Advances session state and intercepts window close requests. Runs once per tick from
    /// [`eframe::App::logic`] (covering both visible frames and minimized/occluded ticks) and
    /// from [`Self::show`] in headless tests.
    fn step_logic(&mut self, ctx: &Context) {
        self.session.poll();
        self.handle_close(ctx);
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
    /// no VUC switch-off and no force kill, or closes right away if nothing is running.
    fn finish_screenshot(&mut self, ctx: &Context) {
        if self.session.has_machine_work() {
            self.closing = Closing::ShuttingDown;
            self.set_power(ctx, Power::Cut);
            ctx.request_repaint_after(CLOSE_POLL_INTERVAL);
        } else {
            self.allow_close(ctx, false);
        }
    }

    /// Intercepts window close requests so the first close runs the VUC fast shutdown on the
    /// worker thread while keeping the window responsive, closing automatically once the machine
    /// has stopped. A second close request forces an immediate kill and lets the window close.
    fn handle_close(&mut self, ctx: &Context) {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        match self.closing {
            Closing::Open => {
                if !close_requested || !self.session.has_machine_work() {
                    return;
                }
                self.closing = Closing::ShuttingDown;
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.set_power(ctx, Power::SwitchOff);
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

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let (dot, text) = if self.closing == Closing::ShuttingDown {
                (Color32::from_rgb(244, 160, 40), "switching off (close again to force)".into())
            } else {
                phase_summary(self.session.phase(), self.session.system(), self.attach.is_some())
            };
            let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.5, dot);
            ui.label(text);
            if let Phase::Preparing(progress) = self.session.phase() {
                ui.add(
                    egui::ProgressBar::new(progress.fraction)
                        .desired_width(160.0)
                        .show_percentage(),
                );
            }
            if !self.lights.lights().is_empty() {
                ui.separator();
                activity::lights::show(ui, &self.lights, Instant::now());
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.toggle_value(&mut self.show_sidebar, "Sidebar");
                console_toggle(ui, &mut self.dashboard.console_enlarged, self.console.is_some());
                ui.separator();
                let (installed, dropped) = (self.session.installed(), self.session.media());
                for kind in [FileKind::License, FileKind::Key, FileKind::Maps, FileKind::Firmware] {
                    let state = chip_state(installed, dropped, kind);
                    // The license is shown only where there is one.
                    if kind != FileKind::License || !matches!(state, ChipState::Absent) {
                        media_chip(ui, kind, state);
                    }
                }
            });
        });
    }

    /// Runs one complete frame of logic and UI (for headless UI tests).
    pub fn show(&mut self, ui: &mut Ui) {
        self.step_logic(ui.ctx());
        self.show_ui(ui);
    }

    /// Renders one frame of the app UI after [`Self::step_logic`] has advanced the session.
    fn show_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        if self.closing == Closing::Open {
            let dropped: Vec<PathBuf> =
                ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
            if !dropped.is_empty() {
                self.session.add_files(dropped);
            }
        }
        self.update_display(&ctx);
        self.update_console(&ctx);
        self.update_touchscreen();
        self.update_telematics_box();
        self.update_controls(&ctx);
        self.update_usb();
        self.update_activity(&ctx);

        let bar = egui::Frame::new()
            .fill(Color32::from_rgb(16, 17, 20))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .stroke(Stroke::new(1.0, Color32::from_rgb(34, 36, 40)));
        Panel::bottom("status").frame(bar).show(ui, |ui| self.status_bar(ui));
        if self.show_sidebar {
            let side = egui::Frame::new().fill(Color32::from_rgb(14, 15, 18)).inner_margin(10);
            let display = self.display_info();
            let attached = self.attach.is_some();
            let console_available = self.console.is_some();
            let machine_running = self.usb_target().is_some();
            Panel::right("sidebar").frame(side).resizable(true).default_size(300.0).show(
                ui,
                |ui| {
                    self.sidebar.show(
                        ui,
                        SidebarView {
                            session: &mut self.session,
                            controls: self.controls.as_ref(),
                            attached,
                            display,
                            console_enlarged: &mut self.dashboard.console_enlarged,
                            console_available,
                            input_log: &self.log,
                            usb: &self.usb,
                            machine_running,
                        },
                    );
                },
            );
        }
        let displays = self.displays();
        let cluster = self.controls.as_ref().map(VucSession::cluster);
        let car_awake = self.car_awake();
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let rect = ui.max_rect();
            self.dashboard.show(
                ui,
                rect,
                &displays,
                cluster.as_ref(),
                car_awake,
                &self.input,
                self.console.as_ref(),
                Instant::now(),
            );
            if self.closing == Closing::Open {
                drop_overlay(ui);
            }
        });
        if self.closing == Closing::Open {
            self.handle_input(&ctx);
            self.watch_power_cut(&ctx);
            if let Some(screenshot) = &mut self.screenshot
                && screenshot.update(&ctx)
            {
                self.screenshot = None;
                self.finish_screenshot(&ctx);
            }
        }
        self.sync_cluster_display();
        // Spinners, the clock and machine state need an occasional frame even when idle.
        ctx.request_repaint_after(Duration::from_millis(500));
    }
    fn sync_cluster_display(&mut self) {
        let mode = self.dashboard.cluster_display_mode(self.car_awake());
        if let Some(controls) = &self.controls {
            controls.set_cluster_display(mode);
        }
        if let Some(display) = &mut self.display {
            display.outputs.set_cluster_mode(mode);
        }
    }
}

impl eframe::App for NactwinApp {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.step_logic(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show_ui(ui);
    }
}

impl Outputs {
    fn new(cluster_mode: ClusterDisplayMode) -> Self {
        Self { touchscreen: None, cluster: None, cluster_mode }
    }

    /// Tracks the cluster display mode requested over `0x2d7`; any mode transition drops the
    /// cluster texture until the right half receives fresh damage in `FullScreen`.
    fn set_cluster_mode(&mut self, mode: ClusterDisplayMode) {
        if self.cluster_mode != mode {
            self.cluster_mode = mode;
            self.cluster = None;
        }
    }

    fn apply_damage(&mut self, ctx: &Context, fb: &vnc::Framebuffer, damage: Area) {
        let Some(areas) = OutputAreas::for_size(fb.width(), fb.height()) else {
            self.touchscreen = None;
            self.cluster = None;
            return;
        };
        if areas.touchscreen.intersects(&damage) {
            let (area, rgba) = fb.region(areas.touchscreen);
            upload(ctx, &mut self.touchscreen, "touchscreen", area, &rgba);
        }
        if self.cluster_mode == ClusterDisplayMode::FullScreen && areas.cluster.intersects(&damage)
        {
            let (area, rgba) = fb.region(areas.cluster);
            upload(ctx, &mut self.cluster, "cluster", area, &rgba);
        }
    }
}

impl Display {
    fn new(client: VncClient, cluster_mode: ClusterDisplayMode) -> Self {
        Display { client, outputs: Outputs::new(cluster_mode) }
    }

    /// Uploads the outputs whose part of the framebuffer changed.
    fn refresh(&mut self, ctx: &Context, cluster_mode: ClusterDisplayMode) {
        self.outputs.set_cluster_mode(cluster_mode);
        let mut fb = self.client.framebuffer();
        let Some(damage) = fb.take_damage() else { return };
        self.outputs.apply_damage(ctx, &fb, damage);
    }
}

/// Puts pixels into a texture, creating it the first time.
fn upload(ctx: &Context, slot: &mut Option<TextureHandle>, name: &str, area: Area, rgba: &[u8]) {
    let image =
        ColorImage::from_rgba_unmultiplied([area.width as usize, area.height as usize], rgba);
    match slot {
        Some(texture) => texture.set(image, TextureOptions::LINEAR),
        None => *slot = Some(ctx.load_texture(name, image, TextureOptions::LINEAR)),
    }
}

/// The status bar's summary line. While the unit runs its update system (see `nac_image::update`),
/// for an update or the factory's initial loading, its screen is the update's, so the line says
/// so.
fn phase_summary(phase: &Phase, system: Option<System>, attached: bool) -> (Color32, String) {
    match phase {
        Phase::Running { .. } if system == Some(System::Update) => {
            (Color32::from_rgb(244, 160, 40), "installing the firmware update".into())
        }
        Phase::Running { .. } if system == Some(System::FactoryLoading) => {
            (Color32::from_rgb(244, 160, 40), "loading the new unit in the factory".into())
        }
        Phase::Collecting if attached => {
            (Color32::from_rgb(64, 190, 210), "attached to a running emulator".into())
        }
        Phase::Collecting => (MUTED, "off".into()),
        Phase::Preparing(p) => (Color32::from_rgb(244, 160, 40), format!("preparing: {}", p.stage)),
        Phase::Launching => (Color32::from_rgb(244, 160, 40), "starting the emulator".into()),
        Phase::Running { version, .. } => (
            GOOD,
            match version {
                Some(v) => format!("running firmware {v}"),
                None => "running".into(),
            },
        ),
        Phase::SwitchingOff { .. } => (Color32::from_rgb(244, 160, 40), "switching off".into()),
        Phase::Stopped { reason } => (MUTED, format!("stopped: {reason}")),
        Phase::Failed { error } => (Color32::from_rgb(232, 52, 44), format!("failed: {error}")),
    }
}

/// A file kind in the status bar: lit while installed, amber while an update waits for the
/// next start.
fn media_chip(ui: &mut Ui, kind: FileKind, state: ChipState) {
    let (color, hover) = match state {
        ChipState::Installed(file) => {
            let hover = format!("Installed: {file}\nfrom {}", file.path.display());
            (Color32::from_rgb(64, 190, 210), Some(hover))
        }
        ChipState::Given(key) => {
            (Color32::from_rgb(64, 190, 210), Some(key.path.display().to_string()))
        }
        ChipState::Pending(file) => {
            let hover = format!("{file}: installed at the next start\n{}", file.path.display());
            (Color32::from_rgb(244, 160, 40), Some(hover))
        }
        ChipState::Absent => (Color32::from_gray(90), None),
    };
    let text = kind.to_string();
    let chip = egui::Frame::new()
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(7, 1));
    let response = chip.show(ui, |ui| ui.label(RichText::new(text).small().color(color))).response;
    if let Some(hover) = hover {
        response.on_hover_text(hover);
    }
}

/// A hint over the window while files are dragged over it.
fn drop_overlay(ui: &Ui) {
    let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
    if !hovering {
        return;
    }
    let rect = ui.max_rect();
    let painter = ui
        .ctx()
        .layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
    painter.rect_filled(rect, 0.0, Color32::from_black_alpha(170));
    painter.rect_stroke(
        rect.shrink(24.0),
        CornerRadius::same(16),
        Stroke::new(2.0, Color32::from_rgb(64, 190, 210)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "Drop firmware, maps or a key",
        egui::FontId::proportional(28.0),
        Color32::WHITE,
    );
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

    use eframe::egui::{Pos2, RawInput, Rect, ViewportEvent, ViewportId, ViewportInfo, pos2};
    use nac_link::{Stop, Traffic};

    use super::*;
    use crate::dashboard::{UpperDisplay, Vehicle};
    use crate::firmware::{
        BootImage, CacheDirs, Firmware, FirmwareError, MediaFile, MediaSet, Progress,
    };
    use crate::installed::Record;
    use crate::machine::{Endpoints, Launcher, Machine, MachineError, MachineState};
    use crate::settings::{EffectiveSettings, UserSettings};

    struct TestFirmware;

    impl Firmware for TestFirmware {
        fn inspect(&self, path: &Path) -> Result<MediaFile, FirmwareError> {
            Ok(MediaFile { version: Some("fw".into()), ..MediaFile::new(path, FileKind::Firmware) })
        }

        fn unprepared(&self, _media: &MediaSet, _cache: &CacheDirs) -> Vec<FileKind> {
            Vec::new()
        }

        fn prepare(
            &self,
            _media: &MediaSet,
            cache: &CacheDirs,
            _progress: &mut dyn FnMut(Progress),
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
            })
        }
    }

    struct ControlledMachine {
        endpoints: Endpoints,
        stopped: Arc<AtomicBool>,
        switched_off: Arc<AtomicBool>,
        force_stopped: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
    }

    impl Machine for ControlledMachine {
        fn endpoints(&self) -> &Endpoints {
            &self.endpoints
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

        fn switch_off(&mut self) {
            self.switched_off.store(true, Ordering::SeqCst);
        }

        fn force_stop(&mut self) {
            self.force_stopped.store(true, Ordering::SeqCst);
            self.done.store(true, Ordering::SeqCst);
        }
    }

    fn test_endpoints() -> Endpoints {
        Endpoints {
            vnc: "127.0.0.1:5900".parse().unwrap(),
            qmp: None,
            shell: None,
            serial: None,
            serial_log: None,
            vuc: None,
            touch: None,
            position: None,
        }
    }

    struct ControlledLauncher {
        stopped: Arc<AtomicBool>,
        switched_off: Arc<AtomicBool>,
        force_stopped: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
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
                endpoints: test_endpoints(),
                stopped: Arc::clone(&self.stopped),
                switched_off: Arc::clone(&self.switched_off),
                force_stopped: Arc::clone(&self.force_stopped),
                done: Arc::clone(&self.done),
            }))
        }
    }

    struct TestApp {
        ctx: Context,
        app: NactwinApp,
        dir: PathBuf,
        stopped: Arc<AtomicBool>,
        switched_off: Arc<AtomicBool>,
        force_stopped: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
    }

    impl TestApp {
        fn new(name: &str, start_machine: bool) -> Self {
            let dir =
                std::env::temp_dir().join(format!("nactwin-app-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let stopped = Arc::new(AtomicBool::new(false));
            let switched_off = Arc::new(AtomicBool::new(false));
            let force_stopped = Arc::new(AtomicBool::new(false));
            let done = Arc::new(AtomicBool::new(false));
            let launcher = Arc::new(ControlledLauncher {
                stopped: Arc::clone(&stopped),
                switched_off: Arc::clone(&switched_off),
                force_stopped: Arc::clone(&force_stopped),
                done: Arc::clone(&done),
            });
            let ctx = Context::default();
            let session = Session::new(
                Arc::new(TestFirmware),
                launcher,
                dir.join("cache"),
                Record::new(&dir),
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
                settings: UserSettings::default(),
            };
            let mut test = Self {
                app: NactwinApp::new(&ctx, session, config),
                ctx,
                dir,
                stopped,
                switched_off,
                force_stopped,
                done,
            };
            if start_machine {
                let deadline = Instant::now() + Duration::from_secs(5);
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
            let mut output = self.ctx.run_ui(input, |ui| self.app.show(ui));
            output.textures_delta.clear();
            output.viewport_output.remove(&ViewportId::ROOT).map(|v| v.commands).unwrap_or_default()
        }
    }

    impl Drop for TestApp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn first_close_runs_vuc_shutdown_and_closes_when_done() {
        let mut t = TestApp::new("graceful-close", true);

        let commands = t.frame(true);
        assert!(commands.contains(&ViewportCommand::CancelClose));
        assert!(t.switched_off.load(Ordering::SeqCst));
        assert!(!t.force_stopped.load(Ordering::SeqCst));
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
    }

    #[test]
    fn second_close_while_switching_off_forces_kill() {
        let mut t = TestApp::new("force-close", true);

        let commands = t.frame(true);
        assert!(commands.contains(&ViewportCommand::CancelClose));
        assert!(t.switched_off.load(Ordering::SeqCst));

        let commands = t.frame(true);
        assert!(!commands.contains(&ViewportCommand::CancelClose));
        assert!(t.force_stopped.load(Ordering::SeqCst));
        assert!(!t.stopped.load(Ordering::SeqCst), "second close must not route through stop()");
    }

    #[test]
    fn closing_when_idle_passes_through_at_once() {
        let mut t = TestApp::new("idle-close", false);
        let commands = t.frame(true);
        assert!(!commands.contains(&ViewportCommand::CancelClose));
    }

    #[test]
    fn logic_only_close_supports_graceful_completion_and_second_close_force_kill() {
        let mut t = TestApp::new("logic-close", true);
        let run_logic = |t: &mut TestApp, close_requested: bool| {
            let mut info = ViewportInfo { minimized: Some(true), ..Default::default() };
            if close_requested {
                info.events.push(ViewportEvent::Close);
            }
            let mut input = RawInput::default();
            input.viewports.insert(ViewportId::ROOT, info);
            t.ctx.run_logic(&input, |ctx| t.app.step_logic(ctx))
        };

        let out = run_logic(&mut t, true);
        assert!(
            out.viewport_commands
                .get(&ViewportId::ROOT)
                .is_some_and(|c| c.contains(&ViewportCommand::CancelClose))
        );
        assert!(t.switched_off.load(Ordering::SeqCst));
        assert!(!t.force_stopped.load(Ordering::SeqCst));

        // Shutdown completes while still hidden: emits Close and requests a repaint immediately.
        t.done.store(true, Ordering::SeqCst);
        let out = run_logic(&mut t, false);
        assert!(
            out.viewport_commands
                .get(&ViewportId::ROOT)
                .is_some_and(|c| c.contains(&ViewportCommand::Close))
        );
        assert!(t.ctx.has_requested_repaint(), "must wake event loop to process Close");

        // Second close while still hidden force-kills without sending CancelClose.
        let mut t2 = TestApp::new("logic-force-close", true);
        let _ = run_logic(&mut t2, true);
        let out = run_logic(&mut t2, true);
        assert!(
            !out.viewport_commands
                .get(&ViewportId::ROOT)
                .is_some_and(|c| c.contains(&ViewportCommand::CancelClose))
        );
        assert!(t2.force_stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn screenshot_finishes_with_quick_stop_without_vuc_switch_off_or_force_kill() {
        let mut t = TestApp::new("screenshot-close", true);
        t.app.screenshot = Some(Screenshot::new(t.dir.join("shot.png"), 0.0));

        // Frame 1 asks egui for the screenshot; frame 2 hits PICTURE_TIMEOUT and finishes.
        let mut frame_at = |time: f64| {
            let mut input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_max(Pos2::ZERO, pos2(1280.0, 800.0))),
                ..Default::default()
            };
            input.viewports.insert(ViewportId::ROOT, ViewportInfo::default());
            let mut output = t.ctx.run_ui(input, |ui| t.app.show(ui));
            output.textures_delta.clear();
            output.viewport_output.remove(&ViewportId::ROOT).map(|v| v.commands).unwrap_or_default()
        };
        let _ = frame_at(0.0);
        let commands = frame_at(100.0);
        assert!(t.stopped.load(Ordering::SeqCst), "screenshot run must use plain stop()");
        assert!(!t.switched_off.load(Ordering::SeqCst), "must not run VUC switch-off");
        assert!(!t.force_stopped.load(Ordering::SeqCst), "must not force-kill");
        assert!(!commands.contains(&ViewportCommand::Close), "waits for quick stop to finish");

        // Once the quick stop finishes, the app closes cleanly.
        t.done.store(true, Ordering::SeqCst);
        let commands = t.frame(false);
        assert!(commands.contains(&ViewportCommand::Close));
        assert!(!t.force_stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn upper_display_follows_unit_power_state_and_ignition() {
        let awake = |phase: &Phase, attached: bool| attached || phase.unit_awake();
        let mut vehicle = Vehicle::default();
        // Before first start: Collecting + ignition off -> PreStart.
        assert_eq!(vehicle.upper_display(awake(&Phase::Collecting, false)), UpperDisplay::PreStart);

        // Ignition on -> Cluster regardless of session phase.
        vehicle.set_ignition(true);
        let running = Phase::Running { endpoints: test_endpoints(), version: None };
        assert_eq!(vehicle.upper_display(awake(&running, false)), UpperDisplay::Cluster);

        // START -> off while the unit is still running its graceful switch-off (SwitchingOff,
        // before POWER_CUT_HOLD elapses): stays PreStart, NOT Dark.
        vehicle.set_ignition(false);
        let switching_off = Phase::SwitchingOff { endpoints: test_endpoints(), version: None };
        assert_eq!(vehicle.upper_display(awake(&switching_off, false)), UpperDisplay::PreStart);
        let preparing = Phase::Preparing(Progress { stage: "Starting".into(), fraction: 0.0 });
        assert_eq!(vehicle.upper_display(awake(&preparing, false)), UpperDisplay::PreStart);
        assert_eq!(vehicle.upper_display(awake(&Phase::Launching, false)), UpperDisplay::PreStart);

        // Once the unit stops (graceful shutdown) or fails: Dark.
        let stopped = Phase::Stopped { reason: "switched off".into() };
        let failed = Phase::Failed { error: "boom".into() };
        assert_eq!(vehicle.upper_display(awake(&stopped, false)), UpperDisplay::Dark);
        assert_eq!(vehicle.upper_display(awake(&failed, false)), UpperDisplay::Dark);

        // cut_power() transitions Session to Phase::Stopped at once (while the machine is still
        // retiring through supply hold-up), so the upper panel goes Dark immediately.
        let mut t = TestApp::new("cut-power-dark", true);
        t.app.dashboard.vehicle.set_ignition(false);
        t.app.session.cut_power();
        assert!(matches!(t.app.session.phase(), Phase::Stopped { .. }));
        assert_eq!(
            t.app.dashboard.vehicle.upper_display(t.app.session.phase().unit_awake()),
            UpperDisplay::Dark
        );

        // Attached to an external running unit: stays awake when ignition is toggled off.
        assert_eq!(vehicle.upper_display(awake(&stopped, true)), UpperDisplay::PreStart);
    }

    #[test]
    fn wheel_blackout_key_toggles_cluster_dark_and_still_reaches_vuc() {
        use crate::events::WheelButton;
        use nac_vuc::protocol::{GuestMessage, HostMessage, VERSION};
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "hello 1");
            stream.write_all(GuestMessage::Hello { version: VERSION }.line().as_bytes()).unwrap();
            stream.flush().unwrap();
            // Receiving the initial language line proves ControlLink finished its handshake.
            assert_eq!(lines.next().unwrap().unwrap(), "language german");
            let _ = ready_tx.send(());
            for line in lines {
                let Ok(line) = line else { break };
                if matches!(
                    HostMessage::parse(&line),
                    Ok(Some(HostMessage::Key { key: nac_vuc::keys::Key::Dark, down: true }))
                ) {
                    return true;
                }
            }
            false
        });

        let mut t = TestApp::new("dark-key-vuc", false);
        t.app.attach_vuc = Some(addr);
        t.app.dashboard.vehicle.set_ignition(true);
        // Frame 1 connects VucSession and establishes Cluster as the baseline upper display.
        t.frame(false);
        ready_rx.recv_timeout(Duration::from_secs(3)).expect("VUC handshake must complete");
        assert!(!t.app.dashboard.is_cluster_blackout());

        // Frame 2 dispatches WheelButton::Display: toggles cluster Dark AND forwards `dark` to VUC.
        t.app.input.send(InputEvent::Key {
            key: Key::Wheel(WheelButton::Display),
            action: KeyAction::Press,
        });
        t.frame(false);
        assert!(t.app.dashboard.is_cluster_blackout());
        assert!(server.join().unwrap(), "WheelButton::Display must still forward `dark` to VUC");
        drop(t);
    }

    #[test]
    fn cluster_feed_tracks_display_mode_and_right_half_damage() {
        let ctx = Context::default();
        let fb = vnc::Framebuffer::new(1600, 480);
        let mut outputs = Outputs::new(ClusterDisplayMode::NoVideo);

        // Damage on both halves while NoVideo uploads only the touchscreen.
        let full = Area::new(0, 0, 1600, 480);
        outputs.apply_damage(&ctx, &fb, full);
        assert!(outputs.touchscreen.is_some());
        assert!(outputs.cluster.is_none());

        // Switching to FullScreen keeps cluster absent until fresh right-half damage arrives.
        outputs.set_cluster_mode(ClusterDisplayMode::FullScreen);
        assert!(outputs.cluster.is_none());
        // Touchscreen-only damage must not enable the cluster feed.
        outputs.apply_damage(&ctx, &fb, Area::new(0, 0, 800, 480));
        assert!(outputs.cluster.is_none());

        // Fresh right-half damage in FullScreen enables cluster even if the frame is all-black.
        outputs.apply_damage(&ctx, &fb, Area::new(800, 0, 800, 480));
        assert!(outputs.cluster.is_some());

        // Redundant FullScreen update preserves the active cluster texture.
        outputs.set_cluster_mode(ClusterDisplayMode::FullScreen);
        assert!(outputs.cluster.is_some());

        // Leaving FullScreen clears cluster immediately.
        outputs.set_cluster_mode(ClusterDisplayMode::NoVideo);
        assert!(outputs.cluster.is_none());
    }
}
