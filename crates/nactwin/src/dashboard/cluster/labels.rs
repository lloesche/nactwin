//! English cluster labels. The original German paths are the reference for their placement.

use eframe::egui::{Align, Color32, Painter, Vec2};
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
    cruise: [&'static str; 2],
    service: [&'static str; 3],
    pub trip: &'static str,
    pub engine_temp: &'static str,
}

/// Best effort, to be checked against a real English cluster.
const ENGLISH: Labels = Labels {
    brake: "Press brake pedal + START",
    modes: ["Dials", "Minimal", "Personal", "Navigation", "Driving aids"],
    cruise: ["Cruise control paused", "Near"],
    service: ["Oil level correct", "Service in 14300 km", "or 6 weeks"],
    trip: "Current information",
    engine_temp: "Engine temp.",
};

/// Keep the original German artwork pixel for pixel. Other languages use English for now.
pub(in crate::dashboard) fn labels(language: Language) -> Option<&'static Labels> {
    (language != Language::German).then_some(&ENGLISH)
}

/// Each line replaces one outline at the end of its artwork layer, in order.
pub(in crate::dashboard) struct Lettering {
    pub lines: &'static [&'static str],
    align: Align,
    size: f32,
    color: Color32,
}

impl Labels {
    /// Matches the ink and alignment of the original labels in scene units.
    pub(in crate::dashboard) fn lettering(&'static self, id: &str) -> Option<Lettering> {
        let ink = Color32::from_rgb(0xef, 0xfa, 0xff);
        let (lines, align, size, color) = match id {
            "pre-message" => {
                (std::slice::from_ref(&self.brake), Align::Center, 32.0, Color32::WHITE)
            }
            "service" => (&self.service[..], Align::Min, 29.0, ink),
            "split-road" => (&self.cruise[..], Align::Center, 29.0, ink),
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
