//! Shared UI palette and small status widgets used by both the window status bar (`app`) and
//! the `sidebar`.

use eframe::egui::{self, Color32, CornerRadius, RichText, Shape, Stroke, Ui, vec2};

use crate::firmware::{FileKind, MediaFile, MediaSet};
use crate::installed;

/// Colours of the app's own text (the cockpit's come from its artwork).
pub(crate) const GOOD: Color32 = Color32::from_rgb(70, 200, 90);
pub(crate) const ALERT: Color32 = Color32::from_rgb(232, 52, 44);
pub(crate) const ERROR_TEXT: Color32 = Color32::from_rgb(240, 120, 100);
pub(crate) const MUTED: Color32 = Color32::from_gray(120);
pub(crate) const BUSY: Color32 = Color32::from_rgb(244, 160, 40);

/// Title and busy state when the controller overrides the running display status.
pub(crate) fn vuc_phase(mode: Option<nac_vuc::sys::AppMode>) -> Option<(&'static str, bool)> {
    use nac_vuc::sys::AppMode;
    match mode {
        Some(AppMode::Shutdown) => Some(("Switching off", true)),
        Some(AppMode::VisualOff) => Some(("Standby", false)),
        _ => None,
    }
}

/// Small status disc used in sidebar status lines and attached USB entries.
#[derive(Clone, Copy)]
pub(crate) enum Mark {
    Done,
    Missing,
    Info,
    Error,
}

impl Mark {
    /// A small disc: filled for done and errors, a ring for what is missing, a dot for notes.
    pub(crate) fn show(self, ui: &mut Ui) {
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

/// Where a file of one kind stands on the head unit.
pub(crate) enum ChipState<'a> {
    Absent,
    Installed(&'a MediaFile),
    /// Dropped, and not what is installed: installed at the next start.
    Pending(&'a MediaFile),
    /// A key: given for preparing packages, never installed.
    Given,
}

pub(crate) fn chip_state<'a>(
    installed: &'a MediaSet,
    dropped: &'a MediaSet,
    kind: FileKind,
) -> ChipState<'a> {
    match (dropped.get(kind), installed.get(kind)) {
        (Some(_), _) if kind == FileKind::Key => ChipState::Given,
        (Some(file), _) if installed::is_update(installed, file) => ChipState::Pending(file),
        (_, Some(file)) => ChipState::Installed(file),
        _ => ChipState::Absent,
    }
}

/// Enlarges the laptop's serial console over the cockpit, and back; `available` while there is
/// a console. Without one it isn't shown as enlarged, even if it will be (`--console`).
pub(crate) fn console_toggle(ui: &mut Ui, enlarged: &mut bool, available: bool, label: &str) {
    let toggle = ui.add_enabled(available, egui::Button::selectable(available && *enlarged, label));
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

/// High-visibility status-bar pill shown while the guest captures from this PC's microphone.
pub(crate) fn mic_live_pill(ui: &mut Ui) {
    let chip = egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(ALERT.r(), ALERT.g(), ALERT.b(), 36))
        .stroke(Stroke::new(1.0, ERROR_TEXT))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(7, 1));
    chip.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let (rect, _) = ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 3.8, ALERT);
            ui.label(RichText::new("Mic active").small().color(ERROR_TEXT));
        });
    })
    .response
    .on_hover_text("The head unit is currently capturing audio from this PC's microphone.");
}

/// Draws a row that comes and goes: `add` shows `row`, if there is one.
///
/// egui numbers the widgets of a [`Ui`] in order and knows them by that number. Were a row simply
/// left out, the widgets below it would be renumbered: a click in progress would go to a
/// neighbour and a text field would lose the focus. This takes up one number either way, and no
/// space without a row.
pub(crate) fn optional_row<T, R>(
    ui: &mut Ui,
    row: Option<T>,
    add: impl FnOnce(&mut Ui, T) -> R,
) -> Option<R> {
    if let Some(row) = row {
        Some(ui.scope(|ui| add(ui, row)).inner)
    } else {
        ui.skip_ahead_auto_ids(1);
        None
    }
}

/// Runs a headless egui frame. There is no renderer to consume the texture updates.
#[cfg(test)]
pub(crate) fn test_frame(
    ctx: &egui::Context,
    input: egui::RawInput,
    draw: impl FnMut(&mut Ui),
) -> egui::FullOutput {
    let mut output = ctx.run_ui(input, draw);
    ctx.fonts_mut(|fonts| {
        for clipped in &output.shapes {
            check_glyphs(fonts, &clipped.shape);
        }
    });
    output.textures_delta.clear();
    output
}

/// The number egui gives the widget that follows what `draw` draws.
#[cfg(test)]
pub(crate) fn next_id_after(draw: impl Fn(&mut Ui)) -> egui::Id {
    let mut next = None;
    let _ = test_frame(&egui::Context::default(), Default::default(), |ui| {
        draw(ui);
        next = Some(ui.next_auto_id());
    });
    next.unwrap()
}

/// A label can match a test by text while the renderer draws a missing-glyph box.
#[cfg(test)]
fn check_glyphs(fonts: &mut egui::epaint::text::FontsView<'_>, shape: &Shape) {
    match shape {
        Shape::Vec(group) => {
            for child in group {
                check_glyphs(fonts, child);
            }
        }
        Shape::Text(text) => {
            let job = &text.galley.job;
            for section in &job.sections {
                let range = &section.byte_range;
                let label = &job.text[range.start.0..range.end.0];
                for ch in label.chars().filter(|ch| !ch.is_control()) {
                    assert!(
                        fonts.has_glyph(&section.format.font_id, ch),
                        "missing {ch:?} in {label:?}"
                    );
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_optional_row_keeps_the_numbering_and_takes_no_space_when_absent() {
        let draw = |ui: &mut Ui, row: Option<&str>| {
            let top = ui.next_widget_position();
            optional_row(ui, row, |ui, text| {
                ui.label(text);
                ui.label(text);
            });
            let height = ui.next_widget_position().y - top.y;
            assert_eq!(height > 0.0, row.is_some());
        };
        let absent = next_id_after(|ui| draw(ui, None));
        assert_eq!(next_id_after(|ui| draw(ui, Some("row"))), absent);
    }

    #[test]
    fn the_console_toggle_is_lit_only_while_there_is_a_console() {
        let ctx = egui::Context::default();
        let fills = |mut enlarged: bool, available: bool| {
            let frame = test_frame(&ctx, Default::default(), |ui| {
                console_toggle(ui, &mut enlarged, available, "Serial console");
            });
            let fill = |s: &egui::epaint::ClippedShape| match &s.shape {
                Shape::Rect(rect) => Some(rect.fill),
                _ => None,
            };
            frame.shapes.iter().filter_map(fill).collect::<Vec<_>>()
        };
        assert_ne!(fills(true, true), fills(false, true));
        assert_eq!(fills(true, false), fills(false, false));
    }
}
