//! Cluster labels and localized notices. Original German artwork paths anchor replaced layers;
//! notices without artwork outlines are drawn in Questrial in every language.

use eframe::egui::{Align, Color32, Painter, Rect, Vec2, pos2};
use nac_vuc::can::Language;

use crate::dashboard::art::Shape;
use crate::dashboard::cluster_fonts::{ClusterText, FaceKey};
use crate::dashboard::fit::Fit;
use crate::dashboard::motion::compose::ITEM_LAYERS;
use crate::dashboard::motion::timing::VIEW_COUNT;

/// Wording for the local cluster. The head unit supplies its own media and navigation text.
pub(in crate::dashboard) struct Labels {
    brake: &'static str,
    modes: [&'static str; VIEW_COUNT],
    nav_waiting: &'static [&'static str],
    service: [&'static str; 3],
    pub trip: &'static str,
    stopwatch: &'static str,
    trip_units: [&'static str; 3],
    temperature_unit: &'static str,
    distance_control: &'static str,
    /// Ordered near, normal and far. The fixed setting uses the middle entry.
    distance: [&'static str; 3],
    rpm: [&'static str; 2],
    engine_temp: &'static str,
}

/// Best effort, to be checked against a real English cluster.
pub(super) const ENGLISH: Labels = Labels {
    brake: "Press brake pedal + START",
    modes: ["Dials", "Minimal", "Personal", "Navigation", "Driving aids"],
    nav_waiting: &["Unmapped", "area"],
    service: ["Oil level correct", "Service in 14300 km", "or 6 weeks"],
    trip: "Current information",
    engine_temp: "Engine temp.",
    stopwatch: "A",
    trip_units: ["km", "L/100", "min:s"],
    temperature_unit: "°C",
    distance_control: "Distance control",
    distance: ["Near", "Normal", "Far"],
    rpm: ["rpm", "x1000"],
};

/// Keep the original German artwork pixel for pixel. Other languages use English for now.
pub(in crate::dashboard) fn labels(language: Language) -> Option<&'static Labels> {
    const TRANSLATIONS: &[(Language, &Labels)] = &[(Language::English, &ENGLISH)];
    if language == Language::German {
        return None;
    }
    Some(
        TRANSLATIONS
            .iter()
            .find(|(lang, _)| *lang == language)
            .map_or(&ENGLISH, |(_, record)| *record),
    )
}

/// Bottom-right placement and typography (scene units) for the `Navigation` waiting notice.
const NAV_WAITING_GERMAN: [&str; 3] = ["Nicht", "kartographierter", "Bereich"];
const NAV_WAITING_RIGHT_INSET: f32 = 135.0;
const NAV_WAITING_BOTTOM_INSET: f32 = 24.0;
const NAV_WAITING_FONT_SIZE: f32 = 26.0;
const NAV_WAITING_LINE_PITCH: f32 = 29.0;

/// Draws the bottom-right unmapped-area notice in `pane` while `Navigation` waits for LVDS2 video.
pub(in crate::dashboard) fn draw_navigation_waiting(
    painter: &Painter,
    fit: &Fit,
    pane: Rect,
    language: Language,
) {
    let lines = labels(language).map_or(&NAV_WAITING_GERMAN[..], |l| l.nav_waiting);
    let text = ClusterText::new(painter, fit);
    let center_x = pane.max.x - NAV_WAITING_RIGHT_INSET;
    let top_y = pane.max.y
        - NAV_WAITING_BOTTOM_INSET
        - lines.len().saturating_sub(1) as f32 * NAV_WAITING_LINE_PITCH;
    for (idx, line) in lines.iter().enumerate() {
        let anchor = pos2(center_x, top_y + idx as f32 * NAV_WAITING_LINE_PITCH);
        text.draw_unboxed(
            FaceKey::Labels,
            anchor,
            Align::Center,
            NAV_WAITING_FONT_SIZE,
            Color32::WHITE,
            line,
        );
    }
}

/// Each line replaces one outline at the end of its artwork layer, in order.
pub(in crate::dashboard) struct Lettering {
    pub lines: &'static [&'static str],
    align: Align,
    size: f32,
    color: Color32,
}

impl Labels {
    /// Replaces language-dependent Personal outlines. Scale numbers keep the dial artwork.
    pub(in crate::dashboard) fn widget(&self, layer: &str) -> Option<&'static str> {
        Some(match layer {
            "trip-heading" => self.trip,
            "trip-stopwatch-a" => self.stopwatch,
            "trip-range-unit" => self.trip_units[0],
            "trip-consumption-unit" => self.trip_units[1],
            "trip-timer-unit" => self.trip_units[2],
            "temp-heading" => self.engine_temp,
            "temp-coolant-unit" | "temp-oil-unit" => self.temperature_unit,
            "assist-heading" => self.distance_control,
            "assist-setting" => self.distance[1],
            "rpm-unit" => self.rpm[0],
            "rpm-factor" => self.rpm[1],
            _ => return None,
        })
    }

    /// Matches the ink and alignment of the original labels in scene units.
    pub(in crate::dashboard) fn lettering(&'static self, id: &str) -> Option<Lettering> {
        let ink = Color32::from_rgb(0xef, 0xfa, 0xff);
        let (lines, align, size, color) = match id {
            "pre-message" => {
                (std::slice::from_ref(&self.brake), Align::Center, 32.0, Color32::WHITE)
            }
            "service" => (&self.service[..], Align::Min, 29.0, ink),
            _ => {
                let row = ITEM_LAYERS.iter().position(|&item| item == id)?;
                (std::slice::from_ref(&self.modes[row]), Align::Max, 33.0, ink)
            }
        };
        Some(Lettering { lines, align, size, color })
    }
}

impl Lettering {
    /// Uses each original outline as the anchor for its replacement.
    pub(in crate::dashboard) fn draw(
        &self,
        painter: &Painter,
        fit: &Fit,
        paths: &[Shape],
        offset: Vec2,
    ) {
        let text = ClusterText::new(painter, fit);
        for (path, line) in paths.iter().zip(self.lines) {
            let bounds = path.bounds().translate(offset);
            let anchor = match self.align {
                Align::Min => bounds.left_center(),
                Align::Center => bounds.center(),
                Align::Max => bounds.right_center(),
            };
            text.draw_unboxed(FaceKey::Labels, anchor, self.align, self.size, self.color, line);
        }
    }
}
