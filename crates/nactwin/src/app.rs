//! The window: the cockpit in the middle, a status bar below, a sidebar with everything the app
//! has to say (the head unit's state, settings, logs, input, files). The cockpit shows only what
//! the car would, plus a laptop on the head unit's serial console; START/STOP powers the head
//! unit. Ties the session (files → boot image → machine), the display and console connections
//! and the dashboard together.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use nac_lvds::host::TouchLink;
use nac_lvds::panel::Finger;

use eframe::egui::{
    self, Align, Color32, ColorImage, Context, CornerRadius, Layout, Panel, RichText, Stroke,
    TextureHandle, TextureOptions, Ui, vec2,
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
    /// Opt-in: show CAN turn-by-turn guidance in the cluster map pane when LVDS2 is absent.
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
}

/// The connection to the machine's display and the textures made from it.
struct Display {
    client: VncClient,
    /// The outputs' pictures, while the guest has them switched on.
    touchscreen: Option<TextureHandle>,
    cluster: Option<TextureHandle>,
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
        if self.display.as_ref().map(|d| d.client.addr()) != target {
            self.display = target.map(|addr| {
                let ctx = ctx.clone();
                Display::new(VncClient::spawn(addr, move || ctx.request_repaint()))
            });
        }
        if let Some(display) = &mut self.display {
            display.refresh(ctx);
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
        if self.controls.as_ref().map(|v| v.link().addr()) != target {
            // Counting into the unit's VUC traffic, which its switch-off adds to.
            let traffic = self.session.vuc_traffic().cloned().unwrap_or_default();
            self.controls = target.map(|addr| {
                let ctx = ctx.clone();
                VucSession::spawn(addr, traffic, move || ctx.request_repaint())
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
            }
        } else if let Some(at) = vehicle.power_cut_at() {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        }
    }

    fn handle_input(&mut self, ctx: &Context) {
        let now = Instant::now();
        let events: Vec<_> = self.input_rx.drain().collect();
        for event in events {
            self.log.push(event);
            if event.owner() == Unit::Vehicle {
                self.dashboard.vehicle.apply(&event, now);
                // The ignition switched off frees the VUC link before the switch-off needs it.
                self.update_controls(ctx);
                // The ignition powers the head unit, unless it runs elsewhere (attached to).
                if self.attach.is_none() {
                    self.session.set_power(self.dashboard.vehicle.ignition());
                }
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
                    InputEvent::Touch(_) => {}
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
        let outputs = self.display.as_ref();
        Displays {
            touchscreen: outputs.and_then(|d| d.touchscreen.as_ref()).map(video),
            cluster_map: outputs.and_then(|d| d.cluster.as_ref()).map(video),
        }
    }

    fn display_info(&self) -> Option<DisplayInfo> {
        self.display.as_ref().map(|d| DisplayInfo {
            addr: d.client.addr(),
            status: d.client.status(),
            has_picture: d.touchscreen.is_some(),
        })
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let (dot, text) =
                phase_summary(self.session.phase(), self.session.system(), self.attach.is_some());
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

    /// Runs one frame of the app UI (used by [`eframe::App::ui`] and headless UI tests).
    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        if !dropped.is_empty() {
            self.session.add_files(dropped);
        }
        self.session.poll();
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
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let rect = ui.max_rect();
            self.dashboard.show(
                ui,
                rect,
                &displays,
                cluster.as_ref(),
                &self.input,
                self.console.as_ref(),
            );
            drop_overlay(ui);
        });
        self.handle_input(&ctx);
        self.watch_power_cut(&ctx);

        if let Some(screenshot) = &mut self.screenshot {
            screenshot.update(&ctx);
        }
        // Spinners, the clock and machine state need an occasional frame even when idle.
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
}

impl eframe::App for NactwinApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}

impl Display {
    fn new(client: VncClient) -> Self {
        Display { client, touchscreen: None, cluster: None }
    }

    /// Uploads the outputs whose part of the framebuffer changed.
    fn refresh(&mut self, ctx: &Context) {
        let mut fb = self.client.framebuffer();
        let Some(damage) = fb.take_damage() else { return };
        let Some(areas) = OutputAreas::for_size(fb.width(), fb.height()) else {
            self.touchscreen = None;
            self.cluster = None;
            return;
        };
        for (slot, name, area) in [
            (&mut self.touchscreen, "touchscreen", areas.touchscreen),
            (&mut self.cluster, "cluster", areas.cluster),
        ] {
            if area.intersects(&damage) {
                let (area, rgba) = fb.region(area);
                upload(ctx, slot, name, area, &rgba);
            }
        }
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
