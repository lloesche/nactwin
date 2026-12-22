//! Presentation of the unit's vehicle coding editor in the sidebar.
//!
//! Edits apply on the next boot; pending hex text stays local until explicitly applied.
//! Editing and override storage semantics live in `nac_image::factory::coding`; this module
//! handles topic grouping, localized names, lazy hover descriptions, and value widgets.

use std::collections::BTreeMap;
use std::fmt::Write;

use eframe::egui::{self, RichText, Ui};
use nac_image::factory::{
    Catalogue, Coding, CodingEntry, CodingGroup, CodingKeyInfo, ValueKind, catalog,
};
use nac_vuc::can::Language;

/// Maximum hex digits shown inline for Car / Factory comparisons (10 bytes).
const INLINE_HEX_DIGITS: usize = 20;

/// One row in a cached topic group, borrowing cataloged keys statically.
enum CachedRow {
    Cataloged(&'static CodingKeyInfo),
    Uncataloged(String),
}

impl CachedRow {
    fn key(&self) -> &str {
        match self {
            Self::Cataloged(info) => info.erg_name,
            Self::Uncataloged(key) => key,
        }
    }

    fn info(&self) -> Option<&'static CodingKeyInfo> {
        match self {
            Self::Cataloged(info) => Some(info),
            Self::Uncataloged(_) => None,
        }
    }
}

/// One topic group in the cached coding view.
struct CachedGroup {
    group: CodingGroup,
    rows: Vec<CachedRow>,
}

/// Cached grouping and sorting of the active coding catalogue, rebuilt only when inputs change.
struct CachedView {
    catalogue_len: usize,
    revision: u64,
    language: Language,
    query: String,
    groups: Vec<CachedGroup>,
}

#[derive(Default)]
pub(super) struct Editor {
    revision: u64,
    search: String,
    drag: Option<(String, u8)>,
    confirm: Option<Reset>,
    applied: Option<Reset>,
    hex: Option<(String, String)>,
    cache: Option<CachedView>,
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

fn display_name<'a>(
    key: &'a str,
    info: Option<&'static CodingKeyInfo>,
    language: Language,
) -> &'a str {
    if let Some(info) = info.filter(|item| item.is_identified()) {
        info.name(language)
    } else {
        key
    }
}

fn group_for(info: Option<&'static CodingKeyInfo>) -> CodingGroup {
    info.map_or(CodingGroup::Unidentified, |item| item.group)
}

fn matches_query(
    query_lower: &str,
    key: &str,
    info: Option<&'static CodingKeyInfo>,
    group: CodingGroup,
) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let contains = |text: &str| text.to_lowercase().contains(query_lower);
    if contains(key) || contains(group.label_en()) || contains(group.label_de()) {
        return true;
    }
    let Some(info) = info else {
        return false;
    };
    if contains(info.psa_code) || contains(info.summary) {
        return true;
    }
    if info.is_identified() && (contains(info.name_en) || contains(info.name_de)) {
        return true;
    }
    let hex = format!("{:04x}", info.id);
    hex.contains(query_lower) || format!("0x{hex}").contains(query_lower)
}

fn badge_text(info: &CodingKeyInfo) -> String {
    if info.psa_code.is_empty() {
        format!("0x{:04X}", info.id)
    } else {
        format!("{} (0x{:04X})", info.psa_code, info.id)
    }
}

fn hover_text(
    key: &str,
    entry: &CodingEntry,
    info: Option<&CodingKeyInfo>,
    current: &str,
) -> String {
    let mut lines = Vec::new();
    if let Some(info) = info {
        lines.push(info.summary.to_owned());
    }
    let mut id_line = format!("Key: {key}");
    if let Some(info) = info {
        if !info.psa_code.is_empty() {
            let _ = write!(id_line, " [{}]", info.psa_code);
        }
        let _ = write!(id_line, " (0x{:04X})", info.id);
    }
    lines.push(id_line);
    if !info.is_some_and(|item| item.scope.in_car_coding()) {
        if entry.car == entry.factory {
            lines.push("Not set in the car's coding (firmware default).".to_owned());
        } else {
            lines.push(
                "Not in the car's secured coding container (set from vehicle hardware \
                 configuration)."
                    .to_owned(),
            );
        }
    }
    if let Some(info) = info.filter(|item| item.is_identified()) {
        if entry.accepts(current)
            && let Some(decoded) = info.describe_value(current)
        {
            lines.push(format!("Current: {decoded} ({current})"));
        }
        lines.push(info.values.describe());
    }
    if entry.car.len() > INLINE_HEX_DIGITS {
        lines.push(format!("Length: {} bytes", entry.car.len() / 2));
    }
    lines.join("\n")
}

fn firmware_changes(catalogue: &Catalogue) -> Coding {
    catalogue
        .iter()
        .filter(|(_, entry)| entry.factory != entry.car)
        .map(|(key, entry)| (key.clone(), entry.factory.clone()))
        .collect()
}

fn build_groups(catalogue: &Catalogue, query_lower: &str, language: Language) -> Vec<CachedGroup> {
    let mut grouped = BTreeMap::<CodingGroup, Vec<CachedRow>>::new();
    for key in catalogue.keys() {
        let info = catalog::lookup(key);
        let group = group_for(info);
        if matches_query(query_lower, key, info, group) {
            let row =
                info.map_or_else(|| CachedRow::Uncataloged(key.clone()), CachedRow::Cataloged);
            grouped.entry(group).or_default().push(row);
        }
    }
    grouped
        .into_iter()
        .map(|(group, mut rows)| {
            rows.sort_by(|a, b| {
                display_name(a.key(), a.info(), language)
                    .cmp(display_name(b.key(), b.info(), language))
                    .then_with(|| a.key().cmp(b.key()))
            });
            CachedGroup { group, rows }
        })
        .collect()
}

impl Editor {
    /// Discard confirmations, drafts, and cached groupings made against a previous firmware package.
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
        language: Language,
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
                self.drag = None;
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
        let query = self.search.trim().to_lowercase();
        let needs_rebuild = !matches!(
            &self.cache,
            Some(cached)
                if cached.catalogue_len == catalogue.len()
                    && cached.revision == self.revision
                    && cached.language == language
                    && cached.query == query
        );
        if needs_rebuild {
            self.cache = Some(CachedView {
                catalogue_len: catalogue.len(),
                revision: self.revision,
                language,
                query: query.clone(),
                groups: build_groups(catalogue, &query, language),
            });
        }
        let groups = self.cache.take().expect("cache populated above");
        if groups.groups.is_empty() {
            ui.weak("No matching keys");
        }
        let mut changed = None;
        egui::ScrollArea::vertical().id_salt("coding").max_height(280.0).show(ui, |ui| {
            for section in &groups.groups {
                let title = format!("{} ({})", section.group.label(language), section.rows.len());
                egui::CollapsingHeader::new(title)
                    .id_salt(section.group)
                    .open((!query.is_empty()).then_some(true))
                    .show(ui, |ui| {
                        for row in &section.rows {
                            let key = row.key();
                            let Some(entry) = catalogue.get(key) else {
                                continue;
                            };
                            ui.push_id(key, |ui| {
                                if let Some(next) =
                                    self.row(ui, key, entry, row.info(), saved, language)
                                {
                                    changed = Some(next);
                                }
                                ui.separator();
                            });
                        }
                    });
            }
        });
        self.cache = Some(groups);
        changed
    }

    fn row(
        &mut self,
        ui: &mut Ui,
        key: &str,
        entry: &CodingEntry,
        info: Option<&'static CodingKeyInfo>,
        saved: &Coding,
        language: Language,
    ) -> Option<Coding> {
        let current = saved.get(key).map_or(entry.car.as_str(), String::as_str);
        let name = display_name(key, info, language);
        let overridden = saved.contains_key(key);

        ui.horizontal_wrapped(|ui| {
            let title = if name == key { RichText::new(name).small() } else { RichText::new(name) };
            let title = if overridden { title.strong() } else { title };
            ui.add(egui::Label::new(title).wrap()).on_hover_ui(|ui| {
                ui.label(hover_text(key, entry, info, current));
            });
            if let Some(info) = info {
                ui.label(RichText::new(badge_text(info)).small().weak()).on_hover_ui(|ui| {
                    ui.label(hover_text(key, entry, Some(info), current));
                });
            }
        });

        if entry.car.len() <= INLINE_HEX_DIGITS {
            ui.weak(format!("Car {} / Factory {} (hex)", entry.car, entry.factory));
        }

        let value = self.input(ui, key, entry, info, current)?;
        self.applied = None;
        let mut next = saved.clone();
        if value == entry.car {
            next.remove(key);
        } else {
            next.insert(key.to_owned(), value);
        }
        Some(next)
    }

    fn clear_drag_for(&mut self, key: &str) {
        if self.drag.as_ref().is_some_and(|(name, _)| name == key) {
            self.drag = None;
        }
    }

    fn byte_drag(&mut self, ui: &mut Ui, key: &str, current: &str, suffix: &str) -> Option<String> {
        let mut byte = match &self.drag {
            Some((name, byte)) if name == key => *byte,
            _ => u8::from_str_radix(current, 16).ok()?,
        };
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::DragValue::new(&mut byte)
                    .hexadecimal(2, false, true)
                    .update_while_editing(false),
            );
            if !suffix.is_empty() {
                ui.label(suffix);
            }
            if response.dragged() {
                self.drag = Some((key.to_owned(), byte));
                return None;
            }
            self.clear_drag_for(key);
            (response.drag_stopped() || response.changed()).then(|| format!("{byte:02X}"))
        })
        .inner
    }

    fn input(
        &mut self,
        ui: &mut Ui,
        key: &str,
        entry: &CodingEntry,
        info: Option<&'static CodingKeyInfo>,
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
        let identified = info.filter(|item| item.is_identified());
        if entry.car.len() == 2 {
            if let Some(info) = identified {
                match info.values {
                    ValueKind::Bool => {
                        return self.bool_with_hex_input(ui, key, current);
                    }
                    ValueKind::Enum(variants) if !variants.is_empty() => {
                        return self.enum_input(ui, key, variants, current);
                    }
                    _ => {}
                }
            }
            let decoded = identified.and_then(|item| item.describe_value(current));
            let suffix = decoded.as_deref().unwrap_or("Value (hex)");
            return self.byte_drag(ui, key, current, suffix);
        }
        if let Some(decoded) = identified.and_then(|item| item.describe_value(current)) {
            ui.weak(decoded);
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

    /// Checkbox paired with a raw hex byte fallback for non-`entry.flag` boolean keys so
    /// arbitrary raw bytes (including factory sentinels like `FF`) remain reachable.
    fn bool_with_hex_input(&mut self, ui: &mut Ui, key: &str, current: &str) -> Option<String> {
        let mut enabled = current == "01";
        let non_binary = !matches!(current, "00" | "01");
        let label = if non_binary { "Raw" } else { "Enabled" };
        ui.horizontal_wrapped(|ui| {
            let toggled = ui
                .add(egui::Checkbox::new(&mut enabled, label).indeterminate(non_binary))
                .changed();
            let raw_change = self.byte_drag(ui, key, current, "hex");
            if toggled {
                self.clear_drag_for(key);
                Some(if enabled { "01" } else { "00" }.to_owned())
            } else {
                raw_change
            }
        })
        .inner
    }

    /// Named dropdown paired with a raw hex byte fallback so any byte `00`..`FF` remains editable.
    fn enum_input(
        &mut self,
        ui: &mut Ui,
        key: &str,
        variants: &[(u8, &'static str)],
        current: &str,
    ) -> Option<String> {
        let byte = u8::from_str_radix(current, 16).ok()?;
        let selected_text = variants
            .iter()
            .find_map(|&(code, label)| (code == byte).then(|| format!("{code:02X} - {label}")))
            .unwrap_or_else(|| format!("{byte:02X} (raw)"));
        let mut chosen = byte;
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("enum").selected_text(selected_text).show_ui(ui, |ui| {
                for &(code, label) in variants {
                    ui.selectable_value(&mut chosen, code, format!("{code:02X} - {label}"));
                }
            });
            let raw_change = self.byte_drag(ui, key, current, "hex");
            if chosen != byte {
                self.clear_drag_for(key);
                Some(format!("{chosen:02X}"))
            } else {
                raw_change
            }
        })
        .inner
    }
}

/// Extracts rear-axle wheel geometry from the active coding catalogue and saved overrides.
pub(crate) fn wheel_geometry(
    catalogue: &Catalogue,
    overrides: &Coding,
) -> crate::bsi::WheelGeometry {
    let hex = |key: &str| {
        overrides
            .get(key)
            .map(String::as_str)
            .or_else(|| catalogue.get(key).map(|entry| entry.car.as_str()))
    };
    crate::bsi::WheelGeometry::from_coding(
        hex("ERG_OVIP_ATT_DG_WHEEL_DIAMETER").and_then(|s| u16::from_str_radix(s, 16).ok()),
        hex("ERG_OVIP_ATT_DG_TICKS_REVOLUTION").and_then(|s| u8::from_str_radix(s, 16).ok()),
        hex("ERG_OVIP_ATT_DG_VHL_WIDTH").and_then(|s| u16::from_str_radix(s, 16).ok()),
    )
}

#[cfg(test)]
mod tests {
    use nac_image::factory::{EvidenceSource, KeyScope};

    use super::*;

    #[test]
    fn language_keys_are_identified_in_catalog_with_en_and_de_names() {
        let info = catalog::lookup("ERG_OVIP_DAT_DG_DANE").unwrap();
        assert!(info.is_identified());
        assert!(display_name(info.erg_name, Some(info), Language::English).contains("Danish"));
        assert!(display_name(info.erg_name, Some(info), Language::German).contains("Dänisch"));
        assert_eq!(display_name("unknown", None, Language::English), "unknown");
    }

    #[test]
    fn catalog_names_follow_unit_language_and_unknown_keys_fall_under_unidentified() {
        let brand = catalog::lookup("ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000").unwrap();
        assert_eq!(display_name(brand.erg_name, Some(brand), Language::English), brand.name_en);
        assert_eq!(display_name(brand.erg_name, Some(brand), Language::German), brand.name_de);
        assert_ne!(brand.name_en, brand.name_de);
        assert_eq!(group_for(None), CodingGroup::Unidentified);
    }

    #[test]
    fn hover_text_marks_sidebar_only_keys_and_skips_invalid_values() {
        let entry = CodingEntry {
            car: "00".into(),
            factory: "00".into(),
            group: "Telecoding",
            flag: false,
        };
        let in_car = CodingKeyInfo {
            id: 0x88B2,
            psa_code: "E3W",
            erg_name: "ERG_OVIP_E3W_BTEL_DAT_DG_CARLINE_002",
            name_en: "Vehicle model",
            name_de: "Fahrzeugmodell",
            summary: "Selects vehicle graphics.",
            values: ValueKind::Enum(&[(0x07, "Grand C4 Picasso")]),
            group: CodingGroup::VehicleIdentity,
            source: EvidenceSource::Tested,
            scope: KeyScope::CarAndSidebar,
        };
        let sidebar_only = CodingKeyInfo { scope: KeyScope::SidebarOnly, ..in_car };

        let car_hover = hover_text(in_car.erg_name, &entry, Some(&in_car), "07");
        assert!(car_hover.contains("Selects vehicle graphics."));
        assert!(car_hover.contains("Grand C4 Picasso"));
        assert!(!car_hover.contains("Not set in the car's coding"));

        let fw_hover = hover_text(sidebar_only.erg_name, &entry, Some(&sidebar_only), "00");
        assert!(fw_hover.contains("Not set in the car's coding (firmware default)."));

        let hw_entry = CodingEntry {
            car: "00000200000000000000".into(),
            factory: "00000000000000000000".into(),
            group: "Display",
            flag: false,
        };
        let hw_hover = hover_text("HWCONFIG", &hw_entry, Some(&sidebar_only), &hw_entry.car);
        assert!(hw_hover.contains("Not in the car's secured coding container"));

        // Corrupt saved value must not be decoded in tooltip.
        let bad_hover = hover_text(in_car.erg_name, &entry, Some(&in_car), "0007");
        assert!(!bad_hover.contains("Current:"));
    }

    #[test]
    fn search_matches_unicode_german_names_psa_code_hex_id_and_raw_key() {
        let info = catalog::lookup("ERG_OVIP_E3W_BTEL_DAT_DG_CARLINE_002").unwrap();
        let group = group_for(Some(info));
        for query in [
            "e3w",
            "88b2",
            "0x88b2",
            "carline",
            &info.name_en.to_lowercase(),
            &info.name_de.to_lowercase(),
            "fahrzeugidentität",
        ] {
            assert!(
                matches_query(query, info.erg_name, Some(info), group),
                "expected query {query:?} to match {}",
                info.erg_name
            );
        }
        // German umlaut case-folding: uppercase query matches lowercase umlaut and vice versa.
        let cam = catalog::lookup("ERG_OVIP_SSW_TELECODING_FCT_AVR").unwrap();
        assert!(matches_query(
            &"RÜCKFAHRKAMERA".to_lowercase(),
            cam.erg_name,
            Some(cam),
            cam.group
        ));
        assert!(!matches_query("zzzzzz", info.erg_name, Some(info), group));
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
                change = editor.input(ui, "demo", &entry, None, &entry.car);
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
    fn non_flag_bool_and_enum_widgets_render_known_and_raw_sentinel_values_cleanly() {
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        let entry =
            CodingEntry { car: "FF".into(), factory: "FF".into(), group: "Demo", flag: false };
        let bool_info = catalog::lookup("ERG_OVIP_DG5_BTEL_CLIM_ACTIVATION_000").unwrap();
        let enum_info = catalog::lookup("ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000").unwrap();
        for (info, raw) in [
            (bool_info, "00"),
            (bool_info, "01"),
            (bool_info, "FF"),
            (enum_info, "01"),
            (enum_info, "FE"),
        ] {
            crate::ui::test_frame(&ctx, egui::RawInput::default(), |ui| {
                let change = editor.input(ui, info.erg_name, &entry, Some(info), raw);
                assert_eq!(change, None);
            });
        }
    }

    #[test]
    fn show_renders_collapsible_groups_in_en_and_de_and_auto_expands_on_search() {
        let ctx = egui::Context::default();
        let mut catalogue = Catalogue::new();
        catalogue.insert(
            "ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000".into(),
            CodingEntry {
                car: "01".into(),
                factory: "00".into(),
                group: "Telecoding",
                flag: false,
            },
        );
        catalogue.insert(
            "ERG_OVIP_DG5_BTEL_CLIM_ACTIVATION_000".into(),
            CodingEntry { car: "01".into(), factory: "00".into(), group: "Climate", flag: true },
        );
        catalogue.insert(
            "ERG_UNCATEGORIZED_DEMO".into(),
            CodingEntry {
                car: "00".into(),
                factory: "00".into(),
                group: "Telecoding",
                flag: false,
            },
        );
        let saved = Coding::new();
        let groups = build_groups(&catalogue, "", Language::English);
        let brand_row = groups
            .iter()
            .flat_map(|g| &g.rows)
            .find(|row| row.key() == "ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000")
            .unwrap();
        assert!(matches!(brand_row, CachedRow::Cataloged(_)));
        let uncataloged_row = groups
            .iter()
            .flat_map(|g| &g.rows)
            .find(|row| row.key() == "ERG_UNCATEGORIZED_DEMO")
            .unwrap();
        assert!(matches!(uncataloged_row, CachedRow::Uncataloged(_)));
        for (language, search) in
            [(Language::English, ""), (Language::German, ""), (Language::German, "dme")]
        {
            let mut editor = Editor { search: search.into(), ..Editor::default() };
            crate::ui::test_frame(&ctx, egui::RawInput::default(), |ui| {
                assert_eq!(editor.show(ui, Some(&catalogue), &saved, language), None);
            });
        }
    }

    #[test]
    fn new_firmware_cancels_pending_resets_drag_and_text_edits() {
        let mut editor = Editor {
            search: "car".into(),
            drag: Some(("demo".into(), 0x42)),
            confirm: Some(Reset::Firmware),
            applied: Some(Reset::Car),
            hex: Some(("demo".into(), "ff".into())),
            ..Editor::default()
        };
        editor.set_revision(0);
        assert_eq!(editor.search, "car");
        editor.set_revision(1);
        assert!(
            editor.confirm.is_none()
                && editor.hex.is_none()
                && editor.drag.is_none()
                && editor.applied.is_none()
        );
    }

    #[test]
    fn every_catalog_string_has_valid_glyphs_in_egui_default_fonts() {
        let ctx = egui::Context::default();
        crate::ui::test_frame(&ctx, egui::RawInput::default(), |ui| {
            ui.label("init");
        });
        let font_id = egui::FontId::default();
        ctx.fonts_mut(|fonts| {
            let mut check = |context: &str, text: &str| {
                for ch in text.chars().filter(|ch| !ch.is_control()) {
                    assert!(
                        fonts.has_glyph(&font_id, ch),
                        "missing glyph {ch:?} (U+{:04X}) in {context}: {text:?}",
                        ch as u32
                    );
                }
            };
            for &group in CodingGroup::ALL {
                check("group.label_en", group.label_en());
                check("group.label_de", group.label_de());
            }
            for item in catalog::all() {
                check(item.erg_name, item.psa_code);
                check(item.erg_name, item.name_en);
                check(item.erg_name, item.name_de);
                check(item.erg_name, item.summary);
                match item.values {
                    ValueKind::Enum(variants) => {
                        for &(_, label) in variants {
                            check(item.erg_name, label);
                        }
                    }
                    ValueKind::Unsigned(unit) => check(item.erg_name, unit),
                    ValueKind::Bool | ValueKind::Raw | ValueKind::Ascii | ValueKind::Blob => {}
                }
            }
        });
    }
}
