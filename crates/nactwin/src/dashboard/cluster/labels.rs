//! Cluster labels and localized notices. Original German artwork paths anchor replaced layers;
//! notices without artwork outlines are drawn in Questrial in every language.

use eframe::egui::{Align, Color32, Painter, Rect, Vec2, pos2};
use nac_vuc::can::Language;

use crate::dashboard::cluster_fonts::{ClusterText, FaceKey};
use crate::dashboard::fit::Fit;
use crate::dashboard::motion::AccDistance;
use crate::dashboard::motion::compose::ITEM_LAYERS;
use crate::dashboard::motion::timing::VIEW_COUNT;

/// Wording for the local cluster. The head unit supplies its own media and navigation text.
pub(in crate::dashboard) struct Labels {
    brake: &'static str,
    start: &'static str,
    modes: [&'static str; VIEW_COUNT],
    nav_waiting: &'static [&'static str],
    service: [&'static str; 3],
    pub trip: &'static str,
    stopwatch: &'static str,
    trip_units: [&'static str; 3],
    temperature_unit: &'static str,
    distance_control: &'static str,
    /// Ordered near, normal and far (`AccDistance::index()`).
    distance: [&'static str; 3],
    rpm: [&'static str; 2],
    rev_unit: &'static str,
    engine_temp: &'static str,
}

/// Best effort, to be checked against a real English cluster.
pub(super) const ENGLISH: Labels = Labels {
    brake: "Press brake pedal + START",
    start: "START",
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
    rev_unit: "rpmx100",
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

/// Replaces a standalone single-line German text layer in place (pure white `#ffffff`).
pub(in crate::dashboard) struct Lettering {
    pub text: &'static str,
    align: Align,
    size: f32,
}

impl Labels {
    /// Localized ACC following-distance heading (`"Abstandsregelung"` in German).
    pub(in crate::dashboard) fn acc_title(language: Language) -> &'static str {
        labels(language).map_or("Abstandsregelung", |l| l.distance_control)
    }

    /// Localized ACC following-distance level (`"Nah"`/`"Normal"`/`"Weit"` in German).
    pub(in crate::dashboard) fn acc_distance(
        language: Language,
        distance: AccDistance,
    ) -> &'static str {
        labels(language).map_or_else(|| distance.german_label(), |l| l.distance[distance.index()])
    }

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
            "rpm-unit" => self.rpm[0],
            "rpm-factor" => self.rpm[1],
            _ => return None,
        })
    }

    /// Replaces language-dependent `recipes.anzeigen` outlines. Scale digits keep the artwork.
    pub(in crate::dashboard) fn anzeigen(&self, layer: &str) -> Option<&'static str> {
        Some(match layer {
            "anzeigen-title" => self.trip,
            "anzeigen-a" => self.stopwatch,
            "anzeigen-range-unit" => self.trip_units[0],
            "anzeigen-usage-unit" => self.trip_units[1],
            "anzeigen-timer-unit" => self.trip_units[2],
            "anzeigen-unit" => self.rev_unit,
            _ => return None,
        })
    }

    /// Matches the ink and alignment of the original standalone text layers in scene units.
    pub(in crate::dashboard) fn lettering(&'static self, id: &str) -> Option<Lettering> {
        let (text, align, size) = match id {
            "pre-message" => (self.brake, Align::Center, 32.0),
            "pre-start-text" => (self.start, Align::Center, 20.0),
            "service-oil" => (self.service[0], Align::Min, 29.0),
            "service-distance" => (self.service[1], Align::Min, 29.0),
            "service-weeks" => (self.service[2], Align::Min, 29.0),
            "assist-title" => (self.distance_control, Align::Center, 29.0),
            "assist-gap" => (self.distance[1], Align::Center, 40.0),
            _ => {
                let row = ITEM_LAYERS.iter().position(|&item| item == id)?;
                (self.modes[row], Align::Max, 33.0)
            }
        };
        Some(Lettering { text, align, size })
    }
}

impl Lettering {
    /// Constructs a centered pure-white label in `FaceKey::Labels` at `size` scene units.
    pub(in crate::dashboard) const fn centered(text: &'static str, size: f32) -> Self {
        Self { text, align: Align::Center, size }
    }

    /// Anchors the translated string to the original German outline's scene bounds.
    pub(in crate::dashboard) fn draw(
        &self,
        painter: &Painter,
        fit: &Fit,
        bounds: Rect,
        offset: Vec2,
    ) {
        let text = ClusterText::new(painter, fit);
        let bounds = bounds.translate(offset);
        let anchor = match self.align {
            Align::Min => bounds.left_center(),
            Align::Center => bounds.center(),
            Align::Max => bounds.right_center(),
        };
        text.draw_unboxed(
            FaceKey::Labels,
            anchor,
            self.align,
            self.size,
            Color32::WHITE,
            self.text,
        );
    }
}
