//! The window: the cockpit in the middle, a status bar below, the input log on the side, and the
//! serial console in a window of its own. Ties the session (files → boot image → machine), the
//! display and console connections and the dashboard together.

use std::net::SocketAddr;
use std::path::PathBuf;

use eframe::egui::{
    self, Align, Color32, ColorImage, Context, CornerRadius, Layout, Panel, RichText, Stroke,
    TextureHandle, TextureOptions, Ui, vec2,
};

use crate::console::{ConsoleWindow, SerialLink};
use crate::dashboard::{CardLine, Dashboard, Displays, Mark, ScreenContent, StatusCard, Video};
use crate::events::{self, EventLog, InputEvent, InputReceiver, InputSender, Unit};
use crate::firmware::{FileKind, MediaFile, MediaSet};
use crate::net::Status;
use crate::screenshot::Screenshot;
use crate::session::{Phase, Session};
use crate::vnc::{self, Area, OutputAreas, VncClient};

/// How the app was started.
pub struct Config {
    /// Files to load right away (e.g. dropped onto the executable).
    pub files: Vec<PathBuf>,
    /// Connect to this display right away, without booting anything.
    pub attach: Option<SocketAddr>,
    /// Connect to this serial console right away (with `attach`).
    pub attach_console: Option<SocketAddr>,
    /// Open the serial console's window at the start.
    pub open_console: bool,
    pub screenshot: Option<crate::cli::Screenshot>,
}

pub struct NactwinApp {
    session: Session,
    attach: Option<SocketAddr>,
    attach_console: Option<SocketAddr>,
    display: Option<Display>,
    /// The serial line to the machine's console, kept after the machine stops so its last
    /// words stay readable.
    console: Option<SerialLink>,
    console_window: ConsoleWindow,
    dashboard: Dashboard,
    input: InputSender,
    input_rx: InputReceiver,
    log: EventLog,
    /// Also send touches to the guest as VNC pointer events.
    forward_touch: bool,
    show_log: bool,
    screenshot: Option<Screenshot>,
}

/// The connection to the machine's display and the textures made from it.
struct Display {
    client: VncClient,
    touchscreen: Option<TextureHandle>,
    /// Size of the touchscreen picture in pixels (the whole framebuffer before the guest sets up
    /// its two outputs).
    touchscreen_size: egui::Vec2,
    cluster: Option<TextureHandle>,
}

impl NactwinApp {
    pub fn new(ctx: &Context, mut session: Session, config: Config) -> Self {
        style(ctx);
        session.add_files(config.files);
        let (input, input_rx) = events::channel();
        let mut console_window = ConsoleWindow::default();
        console_window.set_open(config.open_console);
        NactwinApp {
            session,
            attach: config.attach,
            attach_console: config.attach_console,
            display: None,
            console: None,
            console_window,
            dashboard: Dashboard::default(),
            input,
            input_rx,
            log: EventLog::new(200),
            forward_touch: false,
            show_log: true,
            screenshot: config.screenshot.map(|s| Screenshot::new(s.path, s.after_secs)),
        }
    }

    /// The display to show: the running machine's, or the one given to attach to.
    fn display_target(&self) -> Option<SocketAddr> {
        match self.session.phase() {
            Phase::Running { endpoints, .. } => Some(endpoints.vnc),
            _ => self.attach,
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
        match self.session.phase() {
            Phase::Running { endpoints, .. } => endpoints.serial,
            _ => self.attach_console,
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

    fn handle_input(&mut self) {
        for event in self.input_rx.drain() {
            self.log.push(event);
            if event.owner() == Unit::Vehicle {
                self.dashboard.vehicle.apply(&event);
            }
            if let (true, InputEvent::Touch(touch), Some(display)) =
                (self.forward_touch, event, &self.display)
            {
                let buttons = u8::from(touch.phase != events::TouchPhase::Up);
                display.client.send_pointer(buttons, touch.x, touch.y);
            }
        }
    }

    fn displays(&self) -> Displays {
        let live = self.display.as_ref().is_some_and(|d| d.client.status() == Status::Connected);
        let video = |texture: &TextureHandle, size| Video { texture: texture.id(), size, live };
        let touch =
            self.display.as_ref().and_then(|d| Some((d.touchscreen.as_ref()?, d.touchscreen_size)));
        let touchscreen = match touch {
            Some((texture, size)) => ScreenContent::Video(video(texture, size)),
            None => ScreenContent::Card(self.status_card()),
        };
        let cluster_map = self
            .display
            .as_ref()
            .and_then(|d| d.cluster.as_ref())
            .map(|t| video(t, vec2(vnc::OUTPUT_WIDTH as f32, vnc::OUTPUT_HEIGHT as f32)));
        Displays { touchscreen, cluster_map }
    }

    /// What the touchscreen says while there is no picture.
    fn status_card(&self) -> StatusCard {
        let media = self.session.media();
        let mut card = StatusCard::default();
        match self.session.phase() {
            _ if self.session.is_inspecting() => {
                card.title = "Reading files…".into();
                card.busy = true;
            }
            Phase::Collecting if self.attach.is_some() => self.waiting_for_display(&mut card),
            Phase::Collecting => {
                card.title = if media.is_bootable() {
                    "Ready — press Boot, or drop the maps".into()
                } else {
                    "Drop your update packages here".into()
                };
                card.lines = media_lines(media);
            }
            Phase::Preparing(progress) => {
                card.title = progress.stage.clone();
                card.progress = Some(progress.fraction);
                card.lines = media_lines(media);
            }
            Phase::Launching => {
                card.title = "Starting the head unit".into();
                card.busy = true;
            }
            Phase::Running { .. } => self.waiting_for_display(&mut card),
            Phase::Stopped { reason } => {
                card.title = "Head unit off".into();
                card.lines = vec![line(format!("Stopped: {reason}"), Mark::Info)];
                card.lines.extend(media_lines(media));
            }
            Phase::Failed { error } => {
                card.title = "Could not start the head unit".into();
                card.lines = vec![line(error.clone(), Mark::Error)];
                card.lines.extend(media_lines(media));
            }
        }
        if let Some(notice) = self.session.notices().last().filter(|n| n.is_error) {
            card.lines.push(line(notice.text.clone(), Mark::Error));
        }
        card
    }

    fn waiting_for_display(&self, card: &mut StatusCard) {
        card.title = "Waiting for the head unit's display".into();
        card.busy = true;
        if let Some(display) = &self.display {
            let addr = display.client.addr();
            card.lines.push(line(format!("Display at {addr}"), Mark::Info));
            if let Status::Connecting { attempt, last_error: Some(error) } = display.client.status()
            {
                card.lines.push(line(format!("Attempt {attempt}: {error}"), Mark::Missing));
            }
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let (dot, text) = phase_summary(self.session.phase(), self.attach.is_some());
            let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.5, dot);
            ui.label(text);
            if let Some(display) = &self.display {
                ui.separator();
                let addr = display.client.addr();
                ui.label(match display.client.status() {
                    Status::Connected => {
                        let fb = display.client.framebuffer();
                        format!("display {addr} · {}×{}", fb.width(), fb.height())
                    }
                    Status::Connecting { attempt, .. } => {
                        format!("display {addr} · connecting ({attempt})")
                    }
                    Status::Closed => format!("display {addr} · closed"),
                });
            }
            if let Phase::Preparing(progress) = self.session.phase() {
                ui.add(
                    egui::ProgressBar::new(progress.fraction)
                        .desired_width(160.0)
                        .show_percentage(),
                );
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.toggle_value(&mut self.show_log, "Input log");
                console_toggle(ui, &mut self.console_window, self.console.is_some());
                ui.checkbox(&mut self.forward_touch, "Forward touch")
                    .on_hover_text("Also send touches to the guest as VNC pointer events");
                ui.separator();
                if self.session.phase().is_busy() && ui.button("Stop").clicked() {
                    self.session.stop();
                }
                if self.session.can_boot() && ui.button("Boot").clicked() {
                    self.session.boot();
                }
                let media = self.session.media();
                if let Some(license) = &media.license {
                    media_chip(ui, FileKind::License, Some(license));
                }
                for (kind, file) in [
                    (FileKind::Key, &media.key),
                    (FileKind::Maps, &media.maps),
                    (FileKind::Firmware, &media.firmware),
                ] {
                    media_chip(ui, kind, file.as_ref());
                }
            });
        });
    }

    fn log_panel(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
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
                ui.label(if notice.is_error {
                    text.color(Color32::from_rgb(240, 120, 100))
                } else {
                    text
                });
            }
            if let Phase::Running { endpoints, version } = self.session.phase() {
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
                        console_toggle(ui, &mut self.console_window, self.console.is_some());
                    });
                }
                if let Some(log) = &endpoints.serial_log {
                    ui.label(format!("console log {}", log.display()));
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

        let bar = egui::Frame::new()
            .fill(Color32::from_rgb(16, 17, 20))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .stroke(Stroke::new(1.0, Color32::from_rgb(34, 36, 40)));
        Panel::bottom("status").frame(bar).show(ui, |ui| self.status_bar(ui));
        if self.show_log {
            let side = egui::Frame::new().fill(Color32::from_rgb(14, 15, 18)).inner_margin(10);
            Panel::right("log")
                .frame(side)
                .resizable(true)
                .default_size(300.0)
                .show(ui, |ui| self.log_panel(ui));
        }
        let displays = self.displays();
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let rect = ui.max_rect();
            self.dashboard.show(ui, rect, &displays, &self.input);
            drop_overlay(ui);
        });
        self.handle_input();

        if let Some(link) = &self.console {
            let screenshot = &mut self.screenshot;
            self.console_window.show(&ctx, link, |ctx| {
                if let Some(screenshot) = screenshot.as_mut() {
                    screenshot.update_window(ctx, "console");
                }
            });
        }
        if let Some(screenshot) = &mut self.screenshot {
            screenshot.update(&ctx);
        }
        // Spinners, the clock and machine state need an occasional frame even when idle.
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
}

impl Display {
    fn new(client: VncClient) -> Self {
        Display { client, touchscreen: None, touchscreen_size: egui::Vec2::ZERO, cluster: None }
    }

    /// Uploads the outputs whose part of the framebuffer changed.
    fn refresh(&mut self, ctx: &Context) {
        let mut fb = self.client.framebuffer();
        let Some(damage) = fb.take_damage() else { return };
        let areas = OutputAreas::for_size(fb.width(), fb.height());
        if areas.touchscreen.intersects(&damage) {
            let (area, rgba) = fb.region(areas.touchscreen);
            self.touchscreen_size = vec2(area.width as f32, area.height as f32);
            upload(ctx, &mut self.touchscreen, "touchscreen", area, &rgba);
        }
        match areas.cluster {
            Some(cluster) if cluster.intersects(&damage) => {
                let (area, rgba) = fb.region(cluster);
                upload(ctx, &mut self.cluster, "cluster", area, &rgba);
            }
            Some(_) => {}
            None => self.cluster = None,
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

fn line(text: String, mark: Mark) -> CardLine {
    CardLine { text, mark }
}

fn media_lines(media: &MediaSet) -> Vec<CardLine> {
    let entry = |file: &Option<MediaFile>, kind: FileKind, missing: &str, missing_mark| match file {
        Some(MediaFile { version: Some(version), .. }) => {
            line(format!("{kind} {version}"), Mark::Done)
        }
        Some(MediaFile { media_id: Some(id), .. }) => {
            line(format!("{kind}, media {id}"), Mark::Done)
        }
        Some(_) => line(format!("{kind}"), Mark::Done),
        None => line(format!("{kind}: {missing}"), missing_mark),
    };
    let mut lines = vec![
        entry(&media.firmware, FileKind::Firmware, "needed", Mark::Missing),
        entry(&media.maps, FileKind::Maps, "optional, for navigation", Mark::Missing),
        entry(&media.key, FileKind::Key, "fetched for the firmware's version", Mark::Info),
    ];
    if media.license.is_some() {
        lines.push(line(
            "unit license: encrypted for the real head unit, not needed here".into(),
            Mark::Info,
        ));
    }
    lines
}

fn phase_summary(phase: &Phase, attached: bool) -> (Color32, String) {
    let grey = Color32::from_gray(120);
    match phase {
        Phase::Collecting if attached => {
            (Color32::from_rgb(64, 190, 210), "attached to a running emulator".into())
        }
        Phase::Collecting => (grey, "waiting for files".into()),
        Phase::Preparing(p) => (Color32::from_rgb(244, 160, 40), format!("preparing: {}", p.stage)),
        Phase::Launching => (Color32::from_rgb(244, 160, 40), "starting the emulator".into()),
        Phase::Running { version, .. } => (
            Color32::from_rgb(70, 200, 90),
            match version {
                Some(v) => format!("running firmware {v}"),
                None => "running".into(),
            },
        ),
        Phase::Stopped { reason } => (grey, format!("stopped: {reason}")),
        Phase::Failed { error } => (Color32::from_rgb(232, 52, 44), format!("failed: {error}")),
    }
}

/// Opens and closes the serial console's window; `available` while there is a console.
fn console_toggle(ui: &mut Ui, window: &mut ConsoleWindow, available: bool) {
    let open = window.is_open();
    let toggle = ui.add_enabled(available, egui::Button::selectable(open, "Serial console"));
    if toggle
        .on_hover_text("The head unit's debug UART (ttymxc0), as over a serial cable")
        .clicked()
    {
        window.set_open(!open);
    }
}

fn media_chip(ui: &mut Ui, kind: FileKind, file: Option<&MediaFile>) {
    let color = match file {
        Some(_) => Color32::from_rgb(64, 190, 210),
        None => Color32::from_gray(90),
    };
    let text = kind.to_string();
    let chip = egui::Frame::new()
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(7, 1));
    let response = chip.show(ui, |ui| ui.label(RichText::new(text).small().color(color))).response;
    if let Some(file) = file {
        response.on_hover_text(file.path.display().to_string());
    }
}

fn unit_color(unit: Unit) -> Color32 {
    match unit {
        Unit::HeadUnit => Color32::from_rgb(64, 190, 210),
        Unit::Cluster => Color32::from_rgb(160, 140, 230),
        Unit::Engine => Color32::from_rgb(244, 160, 40),
        Unit::Vehicle => Color32::from_rgb(150, 200, 110),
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
