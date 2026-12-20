//! Edits for the next start. Pending hex text stays local until explicitly applied.
use std::collections::BTreeMap;

use eframe::egui::{self, RichText, Ui};
use nac_image::factory::{Catalogue, Coding, CodingEntry};
use nac_vuc::can::Language;

#[derive(Default)]
pub(super) struct Editor {
    revision: u64,
    search: String,
    drag: Option<(String, u8)>,
    confirm: Option<Reset>,
    applied: Option<Reset>,
    hex: Option<(String, String)>,
}

#[derive(Clone, Copy)]
enum Reset {
    Car,
    Firmware,
}

impl Reset {
    fn label(self) -> &'static str {
        match self {
            Self::Car => "Reset to my car",
            Self::Firmware => "Firmware factory defaults",
        }
    }
}

fn display_name(key: &str, entry: &CodingEntry) -> &'static str {
    if entry.group != "Languages" {
        return entry.group;
    }
    Language::SWITCHES
        .iter()
        .zip(Language::ALL)
        .find_map(|(&switch, language)| (switch == key).then(|| language.label()))
        .unwrap_or(entry.group)
}

fn firmware_changes(catalogue: &Catalogue) -> Coding {
    catalogue
        .iter()
        .filter(|(_, entry)| entry.factory != entry.car)
        .map(|(key, entry)| (key.clone(), entry.factory.clone()))
        .collect()
}

impl Editor {
    /// Discard confirmations and drafts made against a previous firmware package.
    pub(super) fn set_revision(&mut self, revision: u64) {
        if self.revision != revision {
            *self = Self { revision, ..Self::default() };
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        catalogue: Option<&Catalogue>,
        saved: &Coding,
    ) -> Option<Coding> {
        ui.weak(format!("Coding overrides: {}", saved.len()));
        match self.applied {
            Some(Reset::Car) => ui.label("My car selected for the next start."),
            Some(Reset::Firmware) => {
                ui.label("Firmware factory defaults selected for the next start.")
            }
            None => ui.weak("Applies at next start."),
        };
        if let Some(reset) = self.confirm {
            ui.label(format!(
                "{}? This replaces all coding changes. Unit data and profiles are kept.",
                reset.label()
            ));
            if ui.button("Confirm reset").clicked() {
                self.confirm = None;
                self.hex = None;
                self.applied = Some(reset);
                return match reset {
                    Reset::Car => Some(Coding::new()),
                    Reset::Firmware => catalogue.map(firmware_changes),
                };
            }
            if ui.button("Cancel").clicked() {
                self.confirm = None;
            }
            return None;
        }
        if ui.button(RichText::new(Reset::Car.label()).strong()).clicked() {
            self.confirm = Some(Reset::Car);
        }
        let Some(catalogue) = catalogue else {
            ui.label("Start a local unit to read its coding options.");
            return None;
        };
        if ui.small_button(Reset::Firmware.label()).clicked() {
            self.confirm = Some(Reset::Firmware);
        }
        ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search coding keys"));
        let query = self.search.trim().to_ascii_uppercase();
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for (key, entry) in catalogue {
            if key.contains(&query)
                || entry.group.to_ascii_uppercase().contains(&query)
                || display_name(key, entry).to_ascii_uppercase().contains(&query)
            {
                groups.entry(entry.group).or_default().push((key, entry));
            }
        }
        if groups.is_empty() {
            ui.weak("No matching keys");
        }
        let mut changed = None;
        egui::ScrollArea::vertical().id_salt("coding").max_height(280.0).show(ui, |ui| {
            for (group, rows) in groups {
                let title = format!("{group} ({})", rows.len());
                egui::CollapsingHeader::new(title)
                    .id_salt(group)
                    .open((!query.is_empty()).then_some(true))
                    .show(ui, |ui| {
                        for (key, entry) in rows {
                            ui.push_id(key, |ui| {
                                if let Some(next) = self.row(ui, key, entry, saved) {
                                    changed = Some(next);
                                }
                                ui.separator();
                            });
                        }
                    });
            }
        });
        changed
    }

    fn row(
        &mut self,
        ui: &mut Ui,
        key: &str,
        entry: &CodingEntry,
        saved: &Coding,
    ) -> Option<Coding> {
        let name = display_name(key, entry);
        if name != entry.group || !self.search.trim().is_empty() {
            ui.label(name);
        }
        let title = RichText::new(key).small();
        let title = if saved.contains_key(key) { title.strong() } else { title };
        ui.add(egui::Label::new(title).wrap());
        // Keep long binary calibration fields out of the list.
        // Ten bytes is the longest inline display setting in the emulated car.
        const INLINE_HEX_DIGITS: usize = 20;
        if entry.car.len() <= INLINE_HEX_DIGITS {
            ui.weak(format!("Car {} / Factory {} (hex)", entry.car, entry.factory));
        }
        let current = saved.get(key).unwrap_or(&entry.car);
        let value = self.input(ui, key, entry, current)?;
        self.applied = None;
        let mut next = saved.clone();
        if value == entry.car {
            next.remove(key);
        } else {
            next.insert(key.to_owned(), value);
        }
        Some(next)
    }

    fn input(
        &mut self,
        ui: &mut Ui,
        key: &str,
        entry: &CodingEntry,
        current: &str,
    ) -> Option<String> {
        if !entry.accepts(current) {
            ui.label("Invalid saved coding");
            return ui.button("Restore this key").clicked().then(|| entry.car.clone());
        }
        if entry.flag {
            let mut enabled = current == "01";
            let sentinel = !matches!(current, "00" | "01");
            let label = if sentinel { "Firmware default" } else { "Enabled" };
            return ui
                .add(egui::Checkbox::new(&mut enabled, label).indeterminate(sentinel))
                .changed()
                .then(|| if enabled { "01" } else { "00" }.to_owned());
        }
        if entry.car.len() == 2 {
            let mut byte = match &self.drag {
                Some((name, byte)) if name == key => *byte,
                _ => u8::from_str_radix(current, 16).ok()?,
            };
            return ui
                .horizontal(|ui| {
                    let response = ui.add(
                        egui::DragValue::new(&mut byte)
                            .hexadecimal(2, false, true)
                            .update_while_editing(false),
                    );
                    ui.label("Value (hex)");
                    if response.dragged() {
                        self.drag = Some((key.to_owned(), byte));
                        return None;
                    }
                    if response.drag_stopped() {
                        self.drag = None;
                    }
                    (response.drag_stopped() || response.changed()).then(|| format!("{byte:02X}"))
                })
                .inner;
        }
        if let Some((name, text)) = &mut self.hex
            && name == key
        {
            ui.add(egui::TextEdit::singleline(text).char_limit(entry.car.len()));
            let valid = entry.accepts(text);
            ui.weak(format!("{} hex digits", entry.car.len()));
            if ui.add_enabled(valid, egui::Button::new("Apply")).clicked() {
                let data = text.to_ascii_uppercase();
                self.hex = None;
                return Some(data);
            }
            if ui.button("Cancel").clicked() {
                self.hex = None;
            }
        } else if ui.button(format!("Edit hex ({} bytes)", entry.car.len() / 2)).clicked() {
            self.hex = Some((key.to_owned(), current.to_owned()));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_keys_use_the_name_in_the_language_menu() {
        let entry =
            CodingEntry { car: "01".into(), factory: "00".into(), group: "Languages", flag: true };
        assert_eq!(display_name("ERG_OVIP_DAT_DG_DANE", &entry), "Danish");
        assert_eq!(display_name("unknown", &entry), "Languages");
    }

    #[test]
    fn firmware_reset_saves_only_differences_from_the_car() {
        let mut catalogue = Catalogue::new();
        for (key, car) in [("same", "00"), ("different", "01")] {
            catalogue.insert(
                key.into(),
                CodingEntry { factory: "00".into(), car: car.into(), group: "Demo", flag: true },
            );
        }
        let reset = firmware_changes(&catalogue);
        assert_eq!(reset, Coding::from([("different".into(), "00".into())]));
    }

    #[test]
    fn dragging_a_byte_returns_one_change_on_release() {
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        let entry =
            CodingEntry { car: "00".into(), factory: "00".into(), group: "Demo", flag: false };
        let mut frame = |events| {
            let input = egui::RawInput { events, ..Default::default() };
            let mut change = None;
            crate::ui::test_frame(&ctx, input, |ui| {
                change = editor.input(ui, "demo", &entry, &entry.car);
            });
            change
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        let start = egui::pos2(16.0, 12.0);
        let end = start + egui::vec2(40.0, 0.0);
        frame(vec![]);
        frame(vec![egui::Event::PointerMoved(start), button(start, true)]);
        assert_eq!(frame(vec![egui::Event::PointerMoved(start.lerp(end, 0.5))]), None);
        assert_eq!(frame(vec![egui::Event::PointerMoved(end)]), None);
        let value = frame(vec![button(end, false)]).unwrap();
        assert_ne!(value, entry.car);
        assert_eq!(frame(vec![]), None);
    }

    #[test]
    fn new_firmware_cancels_pending_resets_and_text_edits() {
        let mut editor = Editor {
            search: "car".into(),
            confirm: Some(Reset::Firmware),
            applied: Some(Reset::Car),
            hex: Some(("demo".into(), "ff".into())),
            ..Editor::default()
        };
        editor.set_revision(0);
        assert_eq!(editor.search, "car");
        editor.set_revision(1);
        assert!(editor.confirm.is_none() && editor.hex.is_none() && editor.applied.is_none());
    }
}
