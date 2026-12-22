//! Bottom status bar widgets (unit status dot and summary, activity lights, firmware/media chips,
//! console toggle, and weather credit) and the full-window file-drop overlay.

use std::time::Instant;

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, RichText, Stroke, Ui, vec2};

use crate::activity::{self, Board};
use crate::firmware::FileKind;
use crate::machine::Stage;
use crate::session::{Phase, Session};
use crate::sidebar::idle_title;
use crate::ui::{ALERT, BUSY, ChipState, GOOD, MUTED, chip_state, console_toggle, mic_live_pill};
use crate::vuc::VucStatus;

/// Borrowed state rendered in the bottom status bar for one frame.
pub(super) struct StatusBar<'a> {
    pub session: &'a Session,
    pub lights: &'a Board,
    pub vuc: VucStatus,
    pub shutting_down: bool,
    pub attached: bool,
    pub battery_connected: bool,
    pub ignition_on: bool,
    pub show_weather_credit: bool,
    pub console_enlarged: &'a mut bool,
    pub console_available: bool,
}

impl StatusBar<'_> {
    pub(super) fn show(self, ui: &mut Ui) {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if self.show_weather_credit {
                ui.label("Weather: Open-Meteo");
            }
            console_toggle(ui, self.console_enlarged, self.console_available, "Serial console");

            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                self.unit_status(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    show_if_fits(ui, |ui| media_chips(ui, self.session));
                });
            });
        });
    }

    fn unit_status(&self, ui: &mut Ui) {
        let (dot, text) = if self.shutting_down {
            (BUSY, "switching off (close again to force)".into())
        } else if !self.battery_connected && !matches!(self.session.phase(), Phase::Failed { .. }) {
            let dot = if self.session.has_machine_work() { BUSY } else { MUTED };
            (dot, "battery disconnected".into())
        } else {
            // The sidebar, which says so too, may be hidden.
            let idle = || match self.session.notices().last().filter(|notice| notice.is_error) {
                Some(notice) => (ALERT, notice.text.clone()),
                None => (MUTED, idle_title(self.session, self.ignition_on).into()),
            };
            phase_summary(
                self.session.phase(),
                self.session.startup(),
                self.attached,
                self.vuc.mode,
                idle,
            )
        };
        let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.5, dot);
        // Before the text, which may take all the room there is.
        if self.vuc.mic_capturing {
            mic_live_pill(ui);
        }
        if let Phase::Preparing(progress) = self.session.phase() {
            let available = (ui.available_width() - ui.spacing().item_spacing.x).max(0.0);
            let width = available.min(160.0);
            ui.scope(|ui| {
                ui.set_max_width(available - width);
                ui.add(egui::Label::new(text).truncate());
            });
            ui.add(
                egui::ProgressBar::new(progress.fraction).desired_width(width).show_percentage(),
            );
        } else {
            ui.add(egui::Label::new(text).truncate());
        }
        if !self.lights.lights().is_empty() {
            use activity::lights::Style;
            let now = Instant::now();
            let mut show = |style| {
                show_if_fits(ui, |ui| {
                    ui.separator();
                    activity::lights::show(ui, self.lights, now, style);
                })
            };
            let _ = show(Style::Labeled) || show(Style::Dots);
        }
    }
}

fn media_chips(ui: &mut Ui, session: &Session) {
    ui.separator();
    let (installed, dropped) = (session.installed(), session.media());
    for kind in [FileKind::License, FileKind::Key, FileKind::Maps, FileKind::Firmware] {
        let state = chip_state(installed, dropped, kind);
        // The license is shown only where there is one.
        if kind != FileKind::License || !matches!(state, ChipState::Absent) {
            media_chip(ui, kind, state);
        }
    }
}

/// The status bar's summary line. While the unit runs its update system (see `nac_image::update`),
/// for an update or the factory's initial loading, its screen is the update's, so the line says
/// so.
pub(super) fn phase_summary(
    phase: &Phase,
    startup: Option<Stage>,
    attached: bool,
    mode: Option<nac_vuc::sys::AppMode>,
    idle: impl FnOnce() -> (Color32, String),
) -> (Color32, String) {
    let controller = crate::ui::vuc_phase(mode)
        .map(|(title, busy)| (if busy { BUSY } else { GOOD }, title.to_ascii_lowercase()));
    match phase {
        Phase::Collecting if attached => controller.unwrap_or_else(|| {
            (Color32::from_rgb(64, 190, 210), "attached to a running emulator".into())
        }),
        Phase::Collecting => idle(),
        Phase::Preparing(p) => (BUSY, format!("preparing: {}", p.stage)),
        Phase::Launching => (BUSY, "starting the emulator".into()),
        Phase::Running { version, .. } => match startup {
            Some(stage) => (BUSY, stage.label().into()),
            None => controller.unwrap_or_else(|| {
                (
                    GOOD,
                    match version {
                        Some(v) => format!("running firmware {v}"),
                        None => "running".into(),
                    },
                )
            }),
        },
        Phase::SwitchingOff { .. } => (BUSY, "switching off".into()),
        Phase::Stopped { reason } => (MUTED, format!("stopped: {reason}")),
        Phase::Failed { error } => (ALERT, format!("failed: {error}")),
    }
}

/// Measure a whole indicator group before drawing it. Font scaling and the current set of
/// devices and files determine what fits between the two ends of the status bar.
pub(super) fn show_if_fits(ui: &mut Ui, group: impl Fn(&mut Ui)) -> bool {
    let mut measure = ui.new_child(egui::UiBuilder::new().sizing_pass().invisible());
    group(&mut measure);
    if measure.min_size().x > ui.available_width() {
        return false;
    }
    group(ui);
    true
}

/// A file kind in the status bar: lit while installed, amber while an update waits for the
/// next start.
pub(super) fn media_chip(ui: &mut Ui, kind: FileKind, state: ChipState) {
    let color = match state {
        ChipState::Installed(_) | ChipState::Given => Color32::from_rgb(64, 190, 210),
        ChipState::Pending(_) => BUSY,
        ChipState::Absent => Color32::from_gray(90),
    };
    let text = kind.to_string();
    let chip = egui::Frame::new()
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(7, 1));
    let response = chip.show(ui, |ui| ui.label(RichText::new(text).small().color(color))).response;
    if ui.is_sizing_pass() {
        return;
    }
    let hover = match state {
        ChipState::Installed(file) => format!("Installed: {file}\nfrom {}", file.path.display()),
        ChipState::Given => "Key provided for this run".to_owned(),
        ChipState::Pending(file) => {
            format!("Pending: {file}\n{}", file.path.display())
        }
        ChipState::Absent => return,
    };
    response.on_hover_text(hover);
}

/// A hint over the window while files are dragged over it.
pub(super) fn drop_overlay(ui: &Ui) {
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
