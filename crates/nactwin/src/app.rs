//! The window: the cockpit in the middle, a status bar below, a sidebar with everything the app
//! has to say (the head unit's state, files, input). The cockpit shows only what the car would,
//! plus a laptop on the head unit's serial console; START/STOP powers the head unit. Ties the
//! session (files → boot image → machine), the display and console connections and the
//! dashboard together.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use nac_lvds::host::TouchLink;
use nac_lvds::panel::Finger;
use nac_vuc::config::Watchdog;

use eframe::egui::{
    self, Align, Color32, ColorImage, Context, CornerRadius, Layout, Panel, RichText, Shape,
    Stroke, TextureHandle, TextureOptions, Ui, vec2,
};

use crate::activity::{self, Board, Monitor, Sources};
use crate::console::SerialLink;
use crate::dashboard::{Dashboard, Displays, Video};
use crate::events::{
    self, EventLog, InputEvent, InputReceiver, InputSender, Key, KeyAction, Touch, TouchPhase, Unit,
};
use crate::firmware::{FileKind, MediaFile, MediaSet};
use crate::installed::{self, Plan};
use crate::net::Status;
use crate::screenshot::Screenshot;
use crate::session::{Phase, Session};
use crate::vnc::{self, Area, OutputAreas, VncClient};
use crate::vuc::VucSession;
use nac_image::update::System;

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
}

pub struct NactwinApp {
    session: Session,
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
        session.add_files(config.files);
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
            show_sidebar: true,
            screenshot: config.screenshot.map(|s| Screenshot::new(s.path, s.after_secs)),
        }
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

    /// The head unit's state in words, for the sidebar.
    fn unit_status(&self) -> UnitStatus {
        let powered = self.session.is_powered();
        let restart = || line("Press START/STOP twice to start it again".into(), Mark::Info);
        let mut status = UnitStatus::default();
        match self.session.phase() {
            _ if self.session.is_inspecting() => {
                status.title = "Reading files…".into();
                status.busy = true;
            }
            Phase::Collecting if self.attach.is_some() => self.display_status(&mut status),
            Phase::Collecting => {
                status.title = match (self.session.plan(), powered) {
                    (Plan::NoFirmware, true) => {
                        "On, waiting for a firmware update: drop it onto the window"
                    }
                    (Plan::NoFirmware, false) => "Off: drop a firmware update onto the window",
                    (Plan::PackagesNeeded(_), _) => {
                        "The prepared firmware is gone: drop its update package again"
                    }
                    (Plan::Boot { .. }, true) => "On",
                    (Plan::Boot { .. }, false) => "Off: press START to power it on",
                }
                .into();
                status.lines = self.media_lines();
            }
            Phase::Preparing(progress) => {
                status.title = progress.stage.clone();
                status.progress = Some(progress.fraction);
                status.lines = self.media_lines();
            }
            Phase::Launching => {
                status.title = "Starting the head unit".into();
                status.busy = true;
            }
            Phase::Running { .. } => self.display_status(&mut status),
            Phase::SwitchingOff { .. } => {
                status.title = "Switching off: the head unit shuts down".into();
                status.busy = true;
            }
            Phase::Stopped { reason } => {
                status.title = if powered { "Shut down" } else { "Off" }.into();
                status.lines = vec![line(format!("Last run: {reason}"), Mark::Info)];
                status.lines.extend(powered.then(restart));
                status.lines.extend(self.media_lines());
            }
            Phase::Failed { error } => {
                status.title = "Could not start the head unit".into();
                status.lines = vec![line(error.clone(), Mark::Error)];
                status.lines.extend(powered.then(restart));
                status.lines.extend(self.media_lines());
            }
        }
        if let Some(notice) = self.session.notices().last().filter(|n| n.is_error) {
            status.lines.push(line(notice.text.clone(), Mark::Error));
        }
        status
    }

    /// What is installed on the head unit and what was dropped onto it, and the packages the
    /// next boot needs again.
    fn media_lines(&self) -> Vec<StatusLine> {
        let (installed, dropped) = (self.session.installed(), self.session.media());
        let mut lines = Vec::new();
        if let Plan::PackagesNeeded(needed) = self.session.plan() {
            lines.extend(needed.iter().map(|file| {
                let text = format!("{file}: drop it again (it was {})", file.path.display());
                line(text, Mark::Missing)
            }));
        }
        for (kind, absent) in
            [(FileKind::Firmware, "needed"), (FileKind::Maps, "optional, for navigation")]
        {
            if let Some(current) = installed.get(kind) {
                lines.push(line(format!("Installed: {current}"), Mark::Done));
            }
            match chip_state(installed, dropped, kind) {
                ChipState::Pending(file) => {
                    lines.push(line(format!("{file}: installed at the next start"), Mark::Info));
                }
                ChipState::Absent => lines.push(line(format!("{kind}: {absent}"), Mark::Missing)),
                ChipState::Installed(_) | ChipState::Given(_) => {}
            }
        }
        if installed.firmware.is_none() || dropped.key.is_some() {
            lines.push(match &dropped.key {
                Some(_) => line(FileKind::Key.to_string(), Mark::Done),
                None => line("key: fetched for the firmware's version".into(), Mark::Info),
            });
        }
        let license = "encrypted for the real head unit, not needed here";
        match chip_state(installed, dropped, FileKind::License) {
            ChipState::Installed(_) => {
                lines.push(line(format!("Unit license kept: {license}"), Mark::Done));
            }
            ChipState::Pending(_) => lines.push(line(
                format!("Unit license: kept at the next start ({license})"),
                Mark::Info,
            )),
            ChipState::Absent | ChipState::Given(_) => {}
        }
        lines
    }

    /// A running head unit, as its display connection shows it.
    fn display_status(&self, status: &mut UnitStatus) {
        let Some(display) = &self.display else {
            status.title = "Waiting for the head unit's display".into();
            status.busy = true;
            return;
        };
        match display.client.status() {
            Status::Connected if display.touchscreen.is_some() => status.title = "On".into(),
            Status::Connected => {
                status.title = "On; its screens stay dark until the firmware draws".into();
            }
            Status::Connecting { attempt, last_error } => {
                status.title = "Waiting for the head unit's display".into();
                status.busy = true;
                let addr = display.client.addr();
                status.lines.push(line(format!("Display at {addr}"), Mark::Info));
                if let Some(error) = last_error {
                    status.lines.push(line(format!("Attempt {attempt}: {error}"), Mark::Missing));
                }
            }
            Status::Closed => status.title = "The display connection closed".into(),
        }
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

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.heading("Head unit");
        self.unit_status().show(ui);
        let mut resets = self.session.watchdog() == Watchdog::Reset;
        let toggle = ui.checkbox(&mut resets, "Watchdog resets the unit").on_hover_text(
            "On, as in the car: when the unit's lifesign stops, its vehicle controller resets it. \
             Off, it only reports it. Applies from the next start.",
        );
        if toggle.changed() {
            self.session.set_watchdog(if resets { Watchdog::Reset } else { Watchdog::Log });
        }

        ui.separator();
        ui.heading("Input");
        ui.label(RichText::new("Every control of the cockpit, with the unit that owns it.").weak());
        ui.add_space(4.0);
        egui::ScrollArea::vertical().id_salt("input").max_height(ui.available_height() * 0.6).show(
            ui,
            |ui| {
                if self.log.is_empty() {
                    ui.label(RichText::new("Press a key, turn a wheel, touch the screen.").weak());
                }
                for (time, event) in self.log.recent() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{:7.2}", time.as_secs_f32())).monospace().weak(),
                        );
                        let owner = event.owner();
                        ui.label(RichText::new(owner.label()).small().color(unit_color(owner)));
                        ui.label(event.to_string());
                    });
                }
            },
        );

        ui.separator();
        ui.heading("Files");
        egui::ScrollArea::vertical().id_salt("files").show(ui, |ui| {
            if self.session.notices().is_empty() {
                ui.label(RichText::new("Drop firmware, maps or a key onto the window.").weak());
            }
            for notice in self.session.notices().iter().rev() {
                let text = RichText::new(&notice.text);
                ui.label(if notice.is_error { text.color(ERROR_TEXT) } else { text });
            }
            if let Phase::Running { endpoints, version }
            | Phase::SwitchingOff { endpoints, version } = self.session.phase()
            {
                ui.separator();
                ui.heading("Machine");
                if let Some(version) = version {
                    ui.label(format!("firmware {version}"));
                }
                ui.label(format!("display {}", endpoints.vnc));
                if let Some(qmp) = endpoints.qmp {
                    ui.label(format!("QMP {qmp}"));
                }
                if let Some(shell) = endpoints.shell {
                    ui.label(format!("shell {shell}"));
                }
                if let Some(serial) = endpoints.serial {
                    ui.horizontal(|ui| {
                        ui.label(format!("serial console {serial}"));
                        console_toggle(
                            ui,
                            &mut self.dashboard.console_enlarged,
                            self.console.is_some(),
                        );
                    });
                }
                if let Some(log) = &endpoints.serial_log {
                    ui.label(format!("console log {}", log.display()));
                }
                if let Some(vuc) = endpoints.vuc {
                    ui.label(format!("VUC link {vuc}"));
                }
                if let Some(touch) = endpoints.touch {
                    ui.label(format!("touch link {touch}"));
                }
            }
        });
    }
}

impl eframe::App for NactwinApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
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
        self.update_activity(&ctx);

        let bar = egui::Frame::new()
            .fill(Color32::from_rgb(16, 17, 20))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .stroke(Stroke::new(1.0, Color32::from_rgb(34, 36, 40)));
        Panel::bottom("status").frame(bar).show(ui, |ui| self.status_bar(ui));
        if self.show_sidebar {
            let side = egui::Frame::new().fill(Color32::from_rgb(14, 15, 18)).inner_margin(10);
            Panel::right("sidebar")
                .frame(side)
                .resizable(true)
                .default_size(300.0)
                .show(ui, |ui| self.sidebar(ui));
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

/// Colours of the app's own text (the cockpit's come from its artwork).
pub(crate) const GOOD: Color32 = Color32::from_rgb(70, 200, 90);
const ERROR_TEXT: Color32 = Color32::from_rgb(240, 120, 100);
const MUTED: Color32 = Color32::from_gray(120);

/// The head unit's state in words: a title, details, and progress.
#[derive(Default)]
struct UnitStatus {
    title: String,
    lines: Vec<StatusLine>,
    progress: Option<f32>,
    /// Work of unknown length is going on.
    busy: bool,
}

struct StatusLine {
    text: String,
    mark: Mark,
}

#[derive(Clone, Copy)]
enum Mark {
    Done,
    Missing,
    Info,
    Error,
}

impl UnitStatus {
    fn show(&self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if self.busy {
                ui.spinner();
            }
            ui.label(RichText::new(&self.title).strong());
        });
        if let Some(fraction) = self.progress {
            ui.add(egui::ProgressBar::new(fraction).show_percentage());
        }
        for StatusLine { text, mark } in &self.lines {
            ui.horizontal_wrapped(|ui| {
                mark.show(ui);
                ui.label(text);
            });
        }
    }
}

impl Mark {
    /// A small disc: filled for done and errors, a ring for what is missing, a dot for notes.
    fn show(self, ui: &mut Ui) {
        let size = ui.text_style_height(&egui::TextStyle::Body);
        let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
        let (center, radius) = (rect.center(), size * 0.3);
        let shape = match self {
            Mark::Done => Shape::circle_filled(center, radius, GOOD),
            Mark::Error => Shape::circle_filled(center, radius, ERROR_TEXT),
            Mark::Missing => Shape::circle_stroke(center, radius, Stroke::new(1.5, MUTED)),
            Mark::Info => Shape::circle_filled(center, radius * 0.45, Color32::from_gray(170)),
        };
        ui.painter().add(shape);
    }
}

fn line(text: String, mark: Mark) -> StatusLine {
    StatusLine { text, mark }
}

/// Where a file of one kind stands on the head unit.
enum ChipState<'a> {
    Absent,
    Installed(&'a MediaFile),
    /// Dropped, and not what is installed: installed at the next start.
    Pending(&'a MediaFile),
    /// A key: given for preparing packages, never installed.
    Given(&'a MediaFile),
}

fn chip_state<'a>(installed: &'a MediaSet, dropped: &'a MediaSet, kind: FileKind) -> ChipState<'a> {
    match (dropped.get(kind), installed.get(kind)) {
        (Some(key), _) if kind == FileKind::Key => ChipState::Given(key),
        (Some(file), _) if installed::is_update(installed, file) => ChipState::Pending(file),
        (_, Some(file)) => ChipState::Installed(file),
        _ => ChipState::Absent,
    }
}

/// The sidebar's status line. While the unit runs its update system (see `nac_image::update`),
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

/// Enlarges the laptop's serial console over the cockpit, and back; `available` while there is
/// a console.
fn console_toggle(ui: &mut Ui, enlarged: &mut bool, available: bool) {
    let toggle = ui.add_enabled(available, egui::Button::selectable(*enlarged, "Serial console"));
    if toggle
        .on_hover_text(
            "The head unit's debug UART (ttymxc0), as over a serial cable: enlarge the laptop's \
             terminal over the cockpit",
        )
        .clicked()
    {
        *enlarged = !*enlarged;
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

fn unit_color(unit: Unit) -> Color32 {
    match unit {
        Unit::HeadUnit => Color32::from_rgb(64, 190, 210),
        Unit::Cluster => Color32::from_rgb(160, 140, 230),
        Unit::Engine => Color32::from_rgb(244, 160, 40),
        Unit::Vehicle => Color32::from_rgb(150, 200, 110),
        Unit::TelematicsBox => Color32::from_rgb(230, 90, 80),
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
