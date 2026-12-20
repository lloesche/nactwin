//! The lights drawn: two dots and a label per device, like a disk's LEDs — green for data from
//! the unit (read, or sent by it), amber for data to it (written, or sent to it) — and a tooltip
//! with the rates and totals.

use std::time::Instant;

use eframe::egui::{self, Color32, RichText, Sense, Ui, vec2};

use super::{Board, Direction, Light, Stream, bytes};

const FROM_UNIT: Color32 = crate::ui::GOOD;
const TO_UNIT: Color32 = Color32::from_rgb(244, 160, 40);
const DARK: Color32 = Color32::from_gray(52);
const LABEL: Color32 = Color32::from_gray(150);

/// How much detail fits beside the unit status.
#[derive(Clone, Copy)]
pub enum Style {
    Labeled,
    Dots,
}

/// Draws the board's lights in a row.
pub fn show(ui: &mut Ui, board: &Board, now: Instant, style: Style) {
    for light in board.lights() {
        let response = ui
            .scope(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let (rect, _) = ui.allocate_exact_size(vec2(19.0, 10.0), Sense::hover());
                for (direction, x) in [(Direction::FromUnit, 4.5), (Direction::ToUnit, 14.5)] {
                    let center = rect.left_center() + vec2(x, 0.0);
                    dot(ui.painter(), center, light.glow(direction, now), color(direction));
                }
                if matches!(style, Style::Labeled) {
                    ui.label(RichText::new(light.device.label()).small().color(LABEL));
                }
            })
            .response;
        response.on_hover_ui(|ui| tooltip(ui, light));
    }
}

fn color(direction: Direction) -> Color32 {
    match direction {
        Direction::FromUnit => FROM_UNIT,
        Direction::ToUnit => TO_UNIT,
    }
}

/// A dot glowing at `glow` (0 to 1): dark when idle, bright with a halo when lit.
fn dot(painter: &egui::Painter, center: egui::Pos2, glow: f32, lit: Color32) {
    if glow > 0.0 {
        painter.circle_filled(center, 5.0, lit.gamma_multiply(0.3 * glow));
    }
    painter.circle_filled(center, 3.2, DARK.lerp_to_gamma(lit, glow));
}

fn tooltip(ui: &mut Ui, light: &Light) {
    ui.label(RichText::new(light.device.description()).strong());
    egui::Grid::new("activity").num_columns(3).spacing(vec2(12.0, 2.0)).show(ui, |ui| {
        for stream in &light.streams {
            let way = stream.direction.words(light.device);
            let name = match stream.channel {
                Some(channel) => format!("{channel} {way}"),
                None => way.to_owned(),
            };
            ui.label(RichText::new(name).color(color(stream.direction)));
            ui.label(rate(stream));
            ui.label(RichText::new(total(stream)).weak());
            ui.end_row();
        }
    });
}

/// The stream's rate: `3.4 kB/s · 12 requests/s`.
fn rate(stream: &Stream) -> String {
    let per_second = format!("{}/s", bytes(stream.rate.bytes));
    match stream.unit {
        Some(unit) => format!("{per_second} · {:.0} {unit}/s", stream.rate.messages),
        None => per_second,
    }
}

/// The stream's total: `12 MB in 3401 requests`.
fn total(stream: &Stream) -> String {
    let total = bytes(stream.total.bytes as f64);
    match stream.unit {
        Some(unit) => format!("{total} in {} {unit}", stream.total.messages),
        None => format!("{total} in all"),
    }
}
