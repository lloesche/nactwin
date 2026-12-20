//! Bundled instrument cluster fonts and layout map (`assets/fonts/`).
//!
//! Embeds the two static SIL OFL 1.1 faces (`Cluster260-Regular.ttf` for figures/gear and
//! `Questrial-Regular.ttf` for station/source labels) together with `Cluster-layout.json` (see
//! `assets/fonts/README.md`), registers both faces on the `egui::Context` inside
//! `Dashboard::new` without overwriting existing fonts, and fits each run by exact visible ink
//! bounds:
//!
//! ```text
//! scale      = min(box.h / ref_ink.height(), box.w / run_ink.width())
//! origin_x   = box.max.x - scale * run_ink.right    // right aligned (grows left)
//! origin_x   = box.min.x - scale * run_ink.left     // left aligned  (grows right)
//! baseline_y = box.center.y - scale * (ref_ink.top + ref_ink.bottom) / 2
//! ```

#[cfg(test)]
use std::ops::Range;
use std::sync::{Arc, LazyLock};

use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, Align, Color32, FontData, FontFamily, FontId, Galley, Painter, Pos2, Rect, pos2,
};
use serde::Deserialize;

use super::SpriteKey;
use super::art::{Artwork, parse_hex_rgb};
use super::fit::Fit;
use super::raster::Sprites;

const LAYOUT_JSON: &str = include_str!("../../assets/fonts/Cluster-layout.json");
const FIGURES_TTF: &[u8] =
    include_bytes!("../../assets/fonts/ScienceGothic/Cluster260-Regular.ttf");
const LABELS_TTF: &[u8] = include_bytes!("../../assets/fonts/Questrial/Questrial-Regular.ttf");

/// Registered `egui` font family name for `Cluster260-Regular.ttf` (figures and gear).
const FIGURES_FAMILY: &str = "cluster-figures";
/// Registered `egui` font family name for `Questrial-Regular.ttf` (station/source labels).
const LABELS_FAMILY: &str = "cluster-labels";

/// Font size in points used to measure glyph ink bounds before computing the exact target size.
const MEASURE_FONT_SIZE: f32 = 64.0;
/// Minimum painted font size in points below which text is skipped as illegible.
pub(super) const MIN_PAINT_FONT_SIZE: f32 = 1.0;

/// Adds the bundled cluster font faces to `ctx`'s existing font definitions, preserving any fonts
/// already registered on `ctx` and appending the existing proportional fallback chain for unmapped
/// Unicode glyphs (e.g. Cyrillic track or street names). Idempotent before and after the first
/// frame.
pub(super) fn register_fonts(ctx: &egui::Context) {
    let mut defs = ctx.fonts(|f| f.definitions().clone());
    if defs.font_data.contains_key(FIGURES_FAMILY) && defs.font_data.contains_key(LABELS_FAMILY) {
        return;
    }
    defs.font_data.insert(FIGURES_FAMILY.to_owned(), Arc::new(FontData::from_static(FIGURES_TTF)));
    defs.font_data.insert(LABELS_FAMILY.to_owned(), Arc::new(FontData::from_static(LABELS_TTF)));

    let fallback = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut figures_chain = vec![FIGURES_FAMILY.to_owned()];
    figures_chain.extend(fallback.iter().cloned());
    let mut labels_chain = vec![LABELS_FAMILY.to_owned()];
    labels_chain.extend(fallback);

    defs.families.insert(FontFamily::Name(FIGURES_FAMILY.into()), figures_chain);
    defs.families.insert(FontFamily::Name(LABELS_FAMILY.into()), labels_chain);
    ctx.set_fonts(defs);
}

/// Returns a [`FontId`] selecting the bundled cluster labels face at `size` points.
pub(super) fn labels_font(size: f32) -> FontId {
    FontId::new(size, FaceKey::Labels.family())
}

/// Identifies one of the ten lettering fields defined in `Cluster-layout.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "camelCase")]
#[repr(usize)]
pub(super) enum FieldId {
    Temperature = 0,
    Radio = 1,
    Clock = 2,
    ScaleTop = 3,
    ScaleMiddle = 4,
    ScaleBottom = 5,
    Gear = 6,
    Speed = 7,
    Trip = 8,
    Odometer = 9,
}

impl FieldId {
    const COUNT: usize = 10;
    pub(super) const ALL: [FieldId; Self::COUNT] = [
        FieldId::Temperature,
        FieldId::Radio,
        FieldId::Clock,
        FieldId::ScaleTop,
        FieldId::ScaleMiddle,
        FieldId::ScaleBottom,
        FieldId::Gear,
        FieldId::Speed,
        FieldId::Trip,
        FieldId::Odometer,
    ];

    /// Matching `recipes.type` layer and `fields` entry in `cluster-motion.json`.
    pub(super) const fn motion_layer(self) -> &'static str {
        match self {
            FieldId::Temperature => "speed-temp",
            FieldId::Radio => "speed-radio",
            FieldId::Clock => "speed-time",
            FieldId::ScaleTop => "speed-top",
            FieldId::ScaleMiddle => "speed-mid",
            FieldId::ScaleBottom => "speed-low",
            FieldId::Gear => "speed-gear",
            FieldId::Speed => "speed-value",
            FieldId::Trip => "speed-trip",
            FieldId::Odometer => "speed-odo",
        }
    }
}

/// Source vector layer for an artwork-backed text field when its live string matches the sample.
#[derive(Clone, Copy, Debug)]
pub(super) enum OutlinedLayer {
    /// Scene-space layer in `Artwork::layer` (e.g. `recipes.type` and `recipes.anzeigen`).
    Scene(&'static str),
    /// Slot-local layer in `Artwork::personal_layer`, placed at `slot_min` in scene coordinates.
    Personal { id: &'static str, slot_min: Pos2 },
}

/// Logical font face key in `Cluster-layout.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum FaceKey {
    Figures,
    Labels,
}

impl FaceKey {
    fn family(self) -> FontFamily {
        match self {
            FaceKey::Figures => FontFamily::Name(FIGURES_FAMILY.into()),
            FaceKey::Labels => FontFamily::Name(LABELS_FAMILY.into()),
        }
    }
}

/// Horizontal growth alignment for a field box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum TextAlign {
    Left,
    Center,
    Right,
}

/// Runtime placement entry for one field from `Cluster-layout.json`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FieldLayout {
    #[cfg(test)]
    pub layer: String,
    #[cfg(test)]
    pub paths: Range<usize>,
    pub align: TextAlign,
    /// Horizontal growth bounds `[x, y, max_width, ref_height]` in 2688 × 1512 scene units.
    pub box_rect: Rect,
}

/// Parsed and validated `Cluster-layout.json` placement map covering all ten fields.
#[derive(Debug)]
pub(super) struct ClusterLayout {
    figures_reference: String,
    labels_reference: String,
    radio_icon_prefix: usize,
    fields: [FieldLayout; FieldId::COUNT],
}

/// Returns the embedded `Cluster-layout.json` placement map, parsed on first use.
pub(super) fn cluster_layout() -> &'static ClusterLayout {
    static LAYOUT: LazyLock<ClusterLayout> = LazyLock::new(|| {
        ClusterLayout::parse(LAYOUT_JSON).expect("the embedded cluster layout is valid (tested)")
    });
    &LAYOUT
}

impl ClusterLayout {
    fn parse(json: &str) -> Result<Self, String> {
        let raw: RawLayout = serde_json::from_str(json)
            .map_err(|err| format!("parse Cluster-layout.json: {err}"))?;
        if raw.fonts.figures.reference.trim().is_empty()
            || raw.fonts.labels.reference.trim().is_empty()
        {
            return Err("font reference glyph must be non-empty".to_owned());
        }
        let mut slots: [Option<FieldLayout>; FieldId::COUNT] = std::array::from_fn(|_| None);
        let mut radio_icon_prefix = 0;
        for entry in raw.fields {
            if entry.layer.trim().is_empty() {
                return Err(format!("empty layer name for {:?}", entry.id));
            }
            let [start, end] = entry.paths;
            if start >= end {
                return Err(format!("invalid path range [{start}, {end}) for {:?}", entry.id));
            }
            let [x, y, w, h] = entry.box_rect;
            if !(x.is_finite()
                && y.is_finite()
                && w.is_finite()
                && h.is_finite()
                && w > 0.0
                && h > 0.0)
            {
                return Err(format!("invalid box for {:?}", entry.id));
            }
            let _ = parse_hex_rgb(&entry.color)?;
            let _ = entry.font;
            let idx = entry.id as usize;
            if slots[idx].is_some() {
                return Err(format!("duplicate field {:?}", entry.id));
            }
            if entry.id == FieldId::Radio {
                radio_icon_prefix = start;
            }
            slots[idx] = Some(FieldLayout {
                #[cfg(test)]
                layer: entry.layer,
                #[cfg(test)]
                paths: start..end,
                align: entry.align,
                box_rect: Rect::from_min_size(pos2(x, y), egui::vec2(w, h)),
            });
        }
        let fields_vec: Vec<FieldLayout> = slots
            .into_iter()
            .zip(FieldId::ALL)
            .map(|(slot, id)| slot.ok_or_else(|| format!("missing layout field {id:?}")))
            .collect::<Result<_, _>>()?;
        let fields: [FieldLayout; FieldId::COUNT] = fields_vec
            .try_into()
            .map_err(|_| "unexpected cluster layout field count".to_owned())?;
        Ok(Self {
            figures_reference: raw.fonts.figures.reference,
            labels_reference: raw.fonts.labels.reference,
            radio_icon_prefix,
            fields,
        })
    }

    /// Returns the validated layout entry for `id` in O(1).
    pub(super) fn field(&self, id: FieldId) -> &FieldLayout {
        &self.fields[id as usize]
    }

    /// Number of leading icon paths (`antenna + FM`) preserved on `cl-radio` before text paths.
    pub(super) fn radio_icon_prefix(&self) -> usize {
        self.radio_icon_prefix
    }

    /// Returns the reference glyph string (`"0"` for figures, `"H"` for labels).
    pub(super) fn reference(&self, face: FaceKey) -> &str {
        match face {
            FaceKey::Figures => &self.figures_reference,
            FaceKey::Labels => &self.labels_reference,
        }
    }

    /// Returns all parsed field layouts indexed by [`FieldId`].
    #[cfg(test)]
    pub(super) fn fields(&self) -> &[FieldLayout; FieldId::COUNT] {
        &self.fields
    }
}

/// Anchors a sample outline's `ink_box` to its alignment edge and expands it horizontally within
/// `growth`'s span, preserving `ink_box`'s vertical placement and reference ink height.
pub(super) fn anchored_growth_box(ink_box: Rect, align: TextAlign, growth: Rect) -> Rect {
    let (min_x, max_x) = match align {
        TextAlign::Left => (ink_box.min.x, growth.max.x.max(ink_box.max.x)),
        TextAlign::Right => (growth.min.x.min(ink_box.min.x), ink_box.max.x),
        TextAlign::Center => {
            let cx = ink_box.center().x;
            let half = (cx - growth.min.x).min(growth.max.x - cx).max(ink_box.width() * 0.5);
            (cx - half, cx + half)
        }
    };
    Rect::from_min_max(pos2(min_x, ink_box.min.y), pos2(max_x, ink_box.max.y))
}

#[derive(Deserialize)]
struct RawLayout {
    fonts: RawFonts,
    fields: Vec<RawField>,
}

#[derive(Deserialize)]
struct RawFonts {
    figures: RawFace,
    labels: RawFace,
}

#[derive(Deserialize)]
struct RawFace {
    reference: String,
}

#[derive(Deserialize)]
struct RawField {
    id: FieldId,
    layer: String,
    paths: [usize; 2],
    font: FaceKey,
    align: TextAlign,
    #[serde(rename = "box")]
    box_rect: [f32; 4],
    color: String,
}

/// Signed visible ink bounds relative to the run's origin `(0, baseline_y)` with Y increasing
/// downwards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct InkBounds {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl InkBounds {
    /// Visible ink width (`right - left`).
    pub(super) fn width(self) -> f32 {
        self.right - self.left
    }

    /// Visible ink height (`bottom - top`).
    pub(super) fn height(self) -> f32 {
        self.bottom - self.top
    }
}

/// Fitted uniform scale and vertical baseline placement of a text run in scene coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FittedScale {
    /// Uniform scale from measurement units into scene units.
    pub scale: f32,
    /// Alphabetic baseline Y in scene units.
    pub baseline_y: f32,
}

/// Computes the uniform scale and vertical baseline that fit `run_ink` inside `box_rect`:
///
/// - Scales uniformly by `min(box.height / ref_ink.height, box.width / run_ink.width)`.
/// - Centres the reference glyph's vertical ink midpoint on `box.center().y`.
pub(super) fn fit_scale_and_baseline(
    box_rect: Rect,
    ref_ink: InkBounds,
    run_ink: InkBounds,
) -> Option<FittedScale> {
    let ref_h = ref_ink.height();
    let run_w = run_ink.width();
    if !(ref_h.is_finite()
        && run_w.is_finite()
        && ref_h > 0.0
        && run_w > 0.0
        && box_rect.width() > 0.0
        && box_rect.height() > 0.0)
    {
        return None;
    }
    let scale = (box_rect.height() / ref_h).min(box_rect.width() / run_w);
    Some(FittedScale { scale, baseline_y: baseline_for_scale(box_rect, ref_ink, scale) })
}

fn baseline_for_scale(box_rect: Rect, ref_ink: InkBounds, scale: f32) -> f32 {
    box_rect.center().y - scale * (ref_ink.top + ref_ink.bottom) / 2.0
}

/// Computes the horizontal run origin that aligns `ink_left` to `min_x` (`Left`) or `ink_right`
/// to `max_x` (`Right`).
pub(super) fn align_origin_x(
    min_x: f32,
    max_x: f32,
    align: TextAlign,
    ink_left: f32,
    ink_right: f32,
) -> f32 {
    match align {
        TextAlign::Left => min_x - ink_left,
        TextAlign::Center => (min_x + max_x - ink_left - ink_right) * 0.5,
        TextAlign::Right => max_x - ink_right,
    }
}

/// Frame-scoped painter for cluster lettering that caches each face's reference glyph ink bounds
/// once per frame instead of re-shaping `"0"` for every figure field.
pub(super) struct ClusterText<'a> {
    painter: &'a Painter,
    fit: &'a Fit,
    layout: &'static ClusterLayout,
    figures_ref: Option<InkBounds>,
    labels_ref: Option<InkBounds>,
}

impl<'a> ClusterText<'a> {
    /// Creates a frame-scoped cluster text painter backed by `painter` and `fit`.
    pub(super) fn new(painter: &'a Painter, fit: &'a Fit) -> Self {
        Self { painter, fit, layout: cluster_layout(), figures_ref: None, labels_ref: None }
    }

    /// Shared helper for every artwork-backed cluster text field (`recipes.type`,
    /// `recipes.anzeigen`, and `Personal` widgets): resolves the artwork field once, preserves the
    /// supplied vector outline sprite whenever `value` equals the sample string, and otherwise
    /// computes `live_bounds(scene_ink_box)` and renders `value` in the field's artwork colour
    /// (pure white `#ffffff` for `cluster-motion.json`).
    pub(super) fn draw_outlined(
        &mut self,
        art: &'static Artwork,
        sprites: &mut Sprites<SpriteKey>,
        layer: OutlinedLayer,
        align: TextAlign,
        value: &str,
        live_bounds: impl FnOnce(Rect) -> Rect,
    ) -> Option<Rect> {
        let (field, scene_ink_box) = match layer {
            OutlinedLayer::Scene(id) => {
                let field = &art.motion_fields[id];
                (field, field.ink_box)
            }
            OutlinedLayer::Personal { id, slot_min } => {
                let field = &art.widget_fields[id];
                (field, field.ink_box.translate(slot_min.to_vec2()))
            }
        };
        if value == field.text {
            match layer {
                OutlinedLayer::Scene(id) => {
                    sprites.draw(self.painter, self.fit, SpriteKey::Layer(id), || {
                        art.layer(id).iter().collect()
                    });
                }
                OutlinedLayer::Personal { id, slot_min } => {
                    let offset = slot_min - art.navigation.min;
                    sprites.draw_offset(
                        self.painter,
                        self.fit,
                        SpriteKey::PersonalLayer(id),
                        offset,
                        || art.personal_layer(id).iter().collect(),
                    );
                }
            }
            return Some(self.fit.rect(scene_ink_box));
        }
        self.draw_in_box(live_bounds(scene_ink_box), field.face, align, field.color, value)
    }

    /// Draws one of the ten `recipes.type` live fields via [`Self::draw_outlined`], anchoring live
    /// pure-white text to `motion_fields[layer].ink_box` expanded to `Cluster-layout.json`'s
    /// horizontal growth bounds.
    pub(super) fn draw_type_field(
        &mut self,
        art: &'static Artwork,
        sprites: &mut Sprites<SpriteKey>,
        id: FieldId,
        value: &str,
    ) -> Option<Rect> {
        let growth = self.layout.field(id);
        self.draw_outlined(
            art,
            sprites,
            OutlinedLayer::Scene(id.motion_layer()),
            growth.align,
            value,
            |ink_box| anchored_growth_box(ink_box, growth.align, growth.box_rect),
        )
    }

    /// Draws `text` vertically centred at `anchor` (scene coordinates) with horizontal alignment
    /// `align` using `face` at `font_size_scene` scene units.
    pub(super) fn draw_unboxed(
        &self,
        face: FaceKey,
        anchor: Pos2,
        align: Align,
        font_size_scene: f32,
        color: Color32,
        text: &str,
    ) {
        let size = font_size_scene * self.fit.scale();
        if text.trim().is_empty() || !(size.is_finite() && size >= MIN_PAINT_FONT_SIZE) {
            return;
        }
        let galley = layout_single_line(self.painter, face.family(), size, text, color);
        let mesh = galley.mesh_bounds;
        if !mesh.is_positive() {
            return;
        }
        let target = self.fit.pos(anchor);
        let x = match align {
            Align::Min => target.x - mesh.min.x,
            Align::Center => target.x - mesh.center().x,
            Align::Max => target.x - mesh.max.x,
        };
        let y = target.y - mesh.center().y;
        self.painter.galley(pos2(x, y), galley, color);
    }

    /// Fits a translated reading into the same box as its original outline.
    pub(super) fn draw_in_box(
        &mut self,
        box_rect: Rect,
        face: FaceKey,
        align: TextAlign,
        color: Color32,
        text: &str,
    ) -> Option<Rect> {
        if text.trim().is_empty() {
            return None;
        }
        let ref_ink = self.reference_ink(face)?;
        let family = face.family();
        let run_galley = layout_single_line(
            self.painter,
            family.clone(),
            MEASURE_FONT_SIZE,
            text,
            Color32::WHITE,
        );
        let (run_ink, _) = galley_ink_bounds(&run_galley)?;
        let fitted = fit_scale_and_baseline(box_rect, ref_ink, run_ink)?;

        let mut target_size = MEASURE_FONT_SIZE * fitted.scale * self.fit.scale();
        if !(target_size.is_finite() && target_size >= MIN_PAINT_FONT_SIZE) {
            return None;
        }

        let win_box = self.fit.rect(box_rect);
        let mut galley = layout_single_line(self.painter, family.clone(), target_size, text, color);
        let (mut final_ink, mut final_baseline) = galley_ink_bounds(&galley)?;
        let mut scale = fitted.scale;
        let mut baseline_y = fitted.baseline_y;
        // Re-fit up to twice so integer-pixel glyph rounding never pushes ink past `win_box`.
        for _ in 0..2 {
            if final_ink.width() <= win_box.width() {
                break;
            }
            let shrink = (win_box.width() / final_ink.width()) * 0.99;
            let adjusted = target_size * shrink;
            if !(adjusted.is_finite() && adjusted >= MIN_PAINT_FONT_SIZE) {
                return None;
            }
            target_size = adjusted;
            scale *= shrink;
            baseline_y = baseline_for_scale(box_rect, ref_ink, scale);
            galley = layout_single_line(self.painter, family.clone(), target_size, text, color);
            (final_ink, final_baseline) = galley_ink_bounds(&galley)?;
        }
        let pos_x =
            align_origin_x(win_box.min.x, win_box.max.x, align, final_ink.left, final_ink.right);
        let pos_y = self.fit.pos(pos2(0.0, baseline_y)).y - final_baseline;
        let painted_bounds = galley.mesh_bounds.translate(egui::vec2(pos_x, pos_y));
        // Clip horizontally to the field box while keeping vertical freedom for descenders.
        let clip = self.painter.clip_rect().intersect(Rect::from_min_max(
            pos2(win_box.min.x - 0.5, f32::NEG_INFINITY),
            pos2(win_box.max.x + 0.5, f32::INFINITY),
        ));
        self.painter.with_clip_rect(clip).galley(pos2(pos_x, pos_y), galley, color);
        Some(painted_bounds)
    }

    fn reference_ink(&mut self, face: FaceKey) -> Option<InkBounds> {
        let slot = match face {
            FaceKey::Figures => &mut self.figures_ref,
            FaceKey::Labels => &mut self.labels_ref,
        };
        if let Some(bounds) = *slot {
            return Some(bounds);
        }
        let galley = layout_single_line(
            self.painter,
            face.family(),
            MEASURE_FONT_SIZE,
            self.layout.reference(face),
            Color32::WHITE,
        );
        let (bounds, _) = galley_ink_bounds(&galley)?;
        *slot = Some(bounds);
        Some(bounds)
    }
}

fn layout_single_line(
    painter: &Painter,
    family: FontFamily,
    size: f32,
    text: &str,
    color: Color32,
) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat::simple(FontId::new(size, family), color),
    );
    job.wrap = TextWrapping::no_max_width();
    job.break_on_newline = false;
    job.round_output_to_gui = false;
    painter.layout_job(job)
}

/// Extracts tight visible ink bounds relative to `(0, baseline_y)` and the alphabetic baseline Y
/// within `galley`.
fn galley_ink_bounds(galley: &Galley) -> Option<(InkBounds, f32)> {
    let row = galley.rows.first()?;
    let baseline = row.pos.y + row.glyphs.first()?.pos.y;
    let mesh = galley.mesh_bounds;
    if !mesh.is_positive() {
        return None;
    }
    let ink = InkBounds {
        left: mesh.min.x,
        right: mesh.max.x,
        top: mesh.min.y - baseline,
        bottom: mesh.max.y - baseline,
    };
    Some((ink, baseline))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::artwork;
    use eframe::egui::{RawInput, vec2};

    #[derive(Deserialize)]
    struct RawTestLayout {
        fields: Vec<RawTestField>,
    }

    #[derive(Deserialize)]
    struct RawTestField {
        id: FieldId,
        sample: String,
        test: String,
    }

    fn layout_test_samples() -> Vec<RawTestField> {
        serde_json::from_str::<RawTestLayout>(LAYOUT_JSON)
            .expect("Cluster-layout.json sample/test strings are valid")
            .fields
    }

    #[test]
    fn embedded_layout_matches_cockpit_layers_and_path_ranges() {
        let layout = cluster_layout();
        let art = artwork();
        let samples = layout_test_samples();
        assert_eq!(layout.fields().len(), FieldId::COUNT);
        assert_eq!(samples.len(), FieldId::COUNT);
        assert_eq!(layout.reference(FaceKey::Figures), "0");
        assert_eq!(layout.reference(FaceKey::Labels), "H");

        for field in layout.fields() {
            let layer = art.layer(&field.layer);
            assert!(!layer.is_empty(), "layout layer {:?} missing from cockpit.json", field.layer);
            assert!(
                field.paths.start < field.paths.end && field.paths.end <= layer.len(),
                "path range {:?} out of bounds for {:?} (len {})",
                field.paths,
                field.layer,
                layer.len()
            );
        }
        for sample in &samples {
            assert!(!sample.sample.is_empty());
            assert!(!sample.test.is_empty());
        }

        for id in FieldId::ALL {
            let layer_id = id.motion_layer();
            assert!(!art.layer(layer_id).is_empty(), "recipes.type layer {layer_id} missing");
            let field = art
                .motion_fields
                .get(layer_id)
                .unwrap_or_else(|| panic!("motion_fields missing {layer_id}"));
            assert_eq!(field.color, Color32::WHITE, "{layer_id} must be pure white");
        }
        // `cl-radio[0..3]` icon prefix must stay clear of `speed-radio`.
        let radio_prefix = layout.radio_icon_prefix();
        assert_eq!(radio_prefix, 3);
        let icon_max_x = art.layer("cl-radio")[..radio_prefix]
            .iter()
            .fold(Rect::NOTHING, |acc, shape| acc.union(shape.bounds()))
            .max
            .x;
        assert!(icon_max_x < art.motion_fields["speed-radio"].ink_box.min.x);
    }

    #[test]
    fn anchored_growth_box_pins_alignment_edge_and_clamps_asymmetric_center_within_growth() {
        let ink = Rect::from_min_max(pos2(200.0, 10.0), pos2(260.0, 34.0));
        let growth = Rect::from_min_max(pos2(100.0, 0.0), pos2(300.0, 50.0));

        let left = anchored_growth_box(ink, TextAlign::Left, growth);
        assert_eq!(left, Rect::from_min_max(pos2(200.0, 10.0), pos2(300.0, 34.0)));

        let right = anchored_growth_box(ink, TextAlign::Right, growth);
        assert_eq!(right, Rect::from_min_max(pos2(100.0, 10.0), pos2(260.0, 34.0)));

        // ink center is 230: distance to growth.min.x (100) is 130, to growth.max.x (300) is 70,
        // so symmetric growth around 230 clamps to half-width 70 ([160..300]) and stays inside.
        let center = anchored_growth_box(ink, TextAlign::Center, growth);
        assert_eq!(center, Rect::from_min_max(pos2(160.0, 10.0), pos2(300.0, 34.0)));
        assert!(center.min.x >= growth.min.x && center.max.x <= growth.max.x);
    }

    #[test]
    fn layout_parser_rejects_malformed_inputs() {
        let missing =
            r#"{"fonts":{"figures":{"reference":"0"},"labels":{"reference":"H"}},"fields":[]}"#;
        let err = ClusterLayout::parse(missing).unwrap_err();
        assert!(err.contains("Temperature"), "{err}");

        let empty_layer = LAYOUT_JSON.replace(r#""layer":"cl-clock""#, r#""layer":"   ""#);
        assert!(ClusterLayout::parse(&empty_layer).is_err());

        let empty_ref = LAYOUT_JSON.replace(r#""reference":"0""#, r#""reference":" ""#);
        assert!(ClusterLayout::parse(&empty_ref).is_err());

        let reversed = LAYOUT_JSON.replace(r#""paths":[0,1]"#, r#""paths":[1,0]"#);
        assert!(ClusterLayout::parse(&reversed).is_err());

        let bad_color = LAYOUT_JSON.replace("#d4f8ff", "#+12345");
        assert!(ClusterLayout::parse(&bad_color).is_err());

        let dup = LAYOUT_JSON.replace(r#""id":"clock""#, r#""id":"radio""#);
        assert!(ClusterLayout::parse(&dup).is_err());
    }

    #[test]
    fn fit_scale_and_alignment_match_ink_bounds_formula() {
        let box_rect = Rect::from_min_size(pos2(100.0, 200.0), vec2(300.0, 60.0));
        let ref_ink = InkBounds { left: 2.0, right: 42.0, top: -50.0, bottom: 0.0 };

        // Height-limited run: ref_h = 50 => scale = 60/50 = 1.2.
        let short_run = InkBounds { left: 3.0, right: 103.0, top: -50.0, bottom: 0.0 };
        let fitted = fit_scale_and_baseline(box_rect, ref_ink, short_run).unwrap();
        assert!((fitted.scale - 1.2).abs() < 1e-5);
        // Reference midpoint (-25 * 1.2 = -30) lands at box.center().y = 230 => baseline = 260.
        assert!((fitted.baseline_y - 260.0).abs() < 1e-4);

        let right_x = align_origin_x(
            box_rect.min.x,
            box_rect.max.x,
            TextAlign::Right,
            fitted.scale * short_run.left,
            fitted.scale * short_run.right,
        );
        assert!((right_x + fitted.scale * short_run.right - 400.0).abs() < 1e-4);

        let left_x = align_origin_x(
            box_rect.min.x,
            box_rect.max.x,
            TextAlign::Left,
            fitted.scale * short_run.left,
            fitted.scale * short_run.right,
        );
        assert!((left_x + fitted.scale * short_run.left - 100.0).abs() < 1e-4);

        // Width-limited run: run_w = 500 => scale = min(1.2, 300/500) = 0.6.
        let wide_run = InkBounds { left: 5.0, right: 505.0, top: -48.0, bottom: 12.0 };
        let wide = fit_scale_and_baseline(box_rect, ref_ink, wide_run).unwrap();
        assert!((wide.scale - 0.6).abs() < 1e-5);
        let wide_x = align_origin_x(
            box_rect.min.x,
            box_rect.max.x,
            TextAlign::Left,
            wide.scale * wide_run.left,
            wide.scale * wide_run.right,
        );
        assert!((wide_x + wide.scale * wide_run.left - 100.0).abs() < 1e-4);
        assert!((wide_x + wide.scale * wide_run.right - 400.0).abs() < 1e-4);
        // Baseline uses reference glyph midpoint even when the run has descenders (+12).
        assert!((wide.baseline_y - (230.0 - 0.6 * -25.0)).abs() < 1e-4);

        // Degenerate zero-size inputs are rejected.
        let empty = InkBounds { left: 0.0, right: 0.0, top: 0.0, bottom: 0.0 };
        assert!(fit_scale_and_baseline(box_rect, empty, short_run).is_none());
        assert!(fit_scale_and_baseline(box_rect, ref_ink, empty).is_none());
    }

    #[test]
    fn draw_type_field_uses_outlines_for_samples_and_pure_white_text_for_live_values() {
        let ctx = egui::Context::default();
        register_fonts(&ctx);
        let art = artwork();
        let layout = cluster_layout();
        let samples = layout_test_samples();

        for size in [vec2(1600.0, 900.0), vec2(960.0, 540.0)] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
            let fit = Fit::cockpit(screen, 1.0);
            let mut sprites = Sprites::default();
            for use_test in [false, true] {
                let mut painted: std::collections::HashMap<FieldId, Rect> =
                    std::collections::HashMap::new();
                let out = crate::ui::test_frame(
                    &ctx,
                    RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        sprites.begin(&ctx, &fit);
                        let mut text_painter = ClusterText::new(ui.painter(), &fit);
                        for entry in &samples {
                            let layer = entry.id.motion_layer();
                            let motion_field = &art.motion_fields[layer];
                            let text = if use_test {
                                entry.test.as_str()
                            } else {
                                motion_field.text.as_str()
                            };
                            let growth = layout.field(entry.id);
                            let expected_box = anchored_growth_box(
                                motion_field.ink_box,
                                growth.align,
                                growth.box_rect,
                            );
                            let bounds = text_painter
                                .draw_type_field(art, &mut sprites, entry.id, text)
                                .expect("non-empty field must paint");
                            let win_box = fit.rect(expected_box);
                            assert!(
                                bounds.min.x >= win_box.min.x - 0.5
                                    && bounds.max.x <= win_box.max.x + 0.5,
                                "{:?} ({text:?}) at {size:?} overflowed {win_box:?}: {bounds:?}",
                                entry.id
                            );
                            painted.insert(entry.id, bounds);
                        }
                    },
                );

                // Sample run preserves every artwork outline sprite (zero font Shape::Text);
                // live test run renders pure white (#ffffff) text for every differing field.
                let mut text_colors = Vec::new();
                for clipped in &out.shapes {
                    if let egui::Shape::Text(t) = &clipped.shape {
                        for section in &t.galley.job.sections {
                            text_colors.push(section.format.color);
                        }
                    }
                }
                if !use_test {
                    assert!(
                        text_colors.is_empty(),
                        "samples must use outlines, got {text_colors:?}"
                    );
                    for id in FieldId::ALL {
                        assert!(
                            sprites.keys().any(|k| *k == SpriteKey::Layer(id.motion_layer())),
                            "missing outline sprite for {:?}",
                            id
                        );
                    }
                } else {
                    assert_eq!(text_colors.len(), FieldId::COUNT);
                    assert!(text_colors.iter().all(|&c| c == Color32::WHITE));
                }

                // Speed must stay clear of all three scale numbers; station clear of clock.
                let speed_left = painted[&FieldId::Speed].min.x;
                for scale_id in [FieldId::ScaleTop, FieldId::ScaleMiddle, FieldId::ScaleBottom] {
                    assert!(
                        painted[&scale_id].max.x < speed_left,
                        "scale {scale_id:?} collided with speed at {size:?}"
                    );
                }
                assert!(
                    painted[&FieldId::Radio].max.x < painted[&FieldId::Clock].min.x,
                    "station name collided with clock at {size:?}"
                );
            }
        }
    }

    #[test]
    fn register_fonts_is_idempotent_preserves_custom_fonts_and_supports_fallback_and_long_runs() {
        let ctx = egui::Context::default();
        // Register twice before the first frame: must not duplicate entries in families.
        register_fonts(&ctx);
        register_fonts(&ctx);
        ctx.fonts(|f| {
            let defs = f.definitions();
            for name in [FIGURES_FAMILY, LABELS_FAMILY] {
                let chain = &defs.families[&FontFamily::Name(name.into())];
                assert_eq!(chain.iter().filter(|entry| entry.as_str() == name).count(), 1);
                assert!(chain.len() > 1, "{name} should retain proportional fallback fonts");
            }
        });

        let art = artwork();
        let layout = cluster_layout();
        let wide_90 = "W".repeat(90);
        for size in [vec2(800.0, 480.0), vec2(240.0, 135.0)] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
            let fit = Fit::cockpit(screen, 1.0);
            let mut sprites = Sprites::default();
            crate::ui::test_frame(
                &ctx,
                RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    sprites.begin(&ctx, &fit);
                    let mut text = ClusterText::new(ui.painter(), &fit);
                    // Non-Latin Cyrillic text renders via proportional fallback without panicking.
                    let cyrillic =
                        text.draw_type_field(art, &mut sprites, FieldId::Radio, "Дорога FM");
                    assert!(cyrillic.is_some());

                    // 90-character wide string either skips below MIN_PAINT_FONT_SIZE or stays
                    // inside the radio box and clear of the clock.
                    let clock = text.draw_type_field(art, &mut sprites, FieldId::Clock, "23:58");
                    if let Some(radio) =
                        text.draw_type_field(art, &mut sprites, FieldId::Radio, &wide_90)
                    {
                        let growth = layout.field(FieldId::Radio);
                        let expected = anchored_growth_box(
                            art.motion_fields["speed-radio"].ink_box,
                            growth.align,
                            growth.box_rect,
                        );
                        let win_box = fit.rect(expected);
                        assert!(
                            radio.min.x >= win_box.min.x - 0.5
                                && radio.max.x <= win_box.max.x + 0.5,
                            "90-char radio overflowed at {size:?}: {radio:?} vs {win_box:?}"
                        );
                        if let Some(clock) = clock {
                            assert!(radio.max.x < clock.min.x);
                        }
                    }
                },
            );
        }
    }
}
