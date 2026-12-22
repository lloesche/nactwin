//! Artwork-driven renderer for the 12-inch cluster's `"Anzeigen"` right pane (`recipes.anzeigen`),
//! bottom-strip fuel gauge (`recipes.fuel`), and `"Personal"` dual-widget slots.
//!
//! Live fuel level, range, instant consumption, Stop & Start duration, and engine RPM come from
//! `nac_vuc::can::Vehicle::driving` once driving controls are active; untouched parked defaults
//! and unmodelled coolant/oil temperatures come from [`STATIC_DIALS`] (both rev scales drop to
//! `0` when ignition is off).

use std::borrow::Cow;

use eframe::egui::{Painter, Rect, pos2, vec2};
use nac_cluster::PersonalWidget;
use nac_vuc::can::Vehicle as CarState;

use super::acc::{ACC_INACTIVE_BAND_ALPHA, acc_band_index, acc_wedge_shift, shift_acc_wedges};
use super::labels::{Labels, labels};
use crate::dashboard::SpriteKey;
use crate::dashboard::art::{Artwork, MotionRecipe, Shape};
use crate::dashboard::cluster_fonts::{ClusterText, OutlinedLayer, TextAlign, anchored_growth_box};
use crate::dashboard::fit::Fit;
use crate::dashboard::hatch;
use crate::dashboard::motion::AccDistance;
use crate::dashboard::raster::Sprites;
use crate::dashboard::upper::UpperContext;

/// Single home for the parked artwork defaults shown in `"Anzeigen"`, the fuel bar, and
/// `"Personal"` before live driving telemetry is activated, plus unmodelled temperature bars.
struct StaticDialsArt {
    /// `[range, instant consumption, Stop & Start timer]` shared by `Anzeigen` and `Personal`.
    metrics: [&'static str; 3],
    /// Parked idle RPM (`875 RPM`, matching the photographed car).
    idle_rpm: f32,
    /// Normalized fuel tank level (`0.0..=1.0`); `0.70` matches the photographed car.
    fuel_level: f32,
    /// Below 50 °C both temperature bars are empty. No temperature signals are modelled yet.
    coolant: f32,
    oil: f32,
}

const STATIC_DIALS: StaticDialsArt = StaticDialsArt {
    metrics: ["440", "---", "00:00"],
    // The photographed idle needle is horizontal, 30° along the 240° sweep.
    idle_rpm: 875.0,
    fuel_level: 0.70,
    coolant: 0.0,
    oil: 0.0,
};

/// RPM interval between consecutive ticks on `anzeigen-ticks` (`0, 5, 10, 15, 20 × 100`).
const REV_STEP_RPM: f32 = 500.0;
/// Minimum horizontal padding inside the trip-computer title area and rev-unit channel.
const LABEL_PADDING: f32 = 12.0;
/// Horizontal gutter between adjacent `Sofortinformationen` metric columns in `Anzeigen`.
const ANZEIGEN_COL_GUTTER: f32 = 12.0;
/// A 122-unit Personal trip column with a three-unit gutter per side and the sample range height.
const PERSONAL_TRIP_READING_SIZE: eframe::egui::Vec2 = vec2(116.0, 31.0);
/// Common cap height in scene units for translated Personal widget headings.
const TRANSLATED_HEADING_HEIGHT: f32 = 22.0;

/// Scene-space `recipes.anzeigen` geometry derived directly from `cluster-motion.json`.
#[derive(Clone, Copy, Debug)]
pub(super) struct AnzeigenGeometry {
    channel: Rect,
    pointer_y: f32,
    zero_tick_y: f32,
    step_y: f32,
    max_rpm: f32,
    title_growth: Rect,
    col_width: f32,
    metric_digit_height: f32,
}

impl AnzeigenGeometry {
    /// Reads and validates the `Anzeigen` rev-tape and trip-card geometry from `art`.
    pub(super) fn from_artwork(art: &Artwork) -> Result<Self, String> {
        let recipe = art.recipe(MotionRecipe::Anzeigen);
        let channel = art.layer_bounds("anzeigen-channel");
        if !channel.is_positive() || !art.navigation.contains_rect(channel) {
            return Err(format!(
                "cluster-motion.json: invalid anzeigen-channel bounds {channel:?}"
            ));
        }
        let pointer_y = art.layer_bounds("anzeigen-pointer").center().y;
        if !(channel.min.y..=channel.max.y).contains(&pointer_y) {
            return Err(format!(
                "cluster-motion.json: anzeigen-pointer y={pointer_y} outside channel {:?}",
                channel.y_range()
            ));
        }
        if !recipe.iter().any(|id| id == "anzeigen-ticks") {
            return Err("cluster-motion.json: recipes.anzeigen missing anzeigen-ticks".into());
        }
        let ticks = art.layer("anzeigen-ticks");
        if ticks.len() < 2 {
            return Err("cluster-motion.json: anzeigen-ticks must contain at least 2 ticks".into());
        }
        let tick_ys: Vec<f32> = ticks.iter().map(|s| s.path.bounds().center().y).collect();
        let step_y = tick_ys[1] - tick_ys[0];
        if !(step_y.is_finite() && step_y > 0.0) {
            return Err(format!("cluster-motion.json: invalid anzeigen-ticks step {step_y}"));
        }
        for pair in tick_ys.windows(2) {
            let delta = pair[1] - pair[0];
            if (delta - step_y).abs() > 0.25 {
                return Err(format!(
                    "cluster-motion.json: non-uniform anzeigen-ticks spacing {delta} vs {step_y}"
                ));
            }
        }
        let zero_tick_y = *tick_ys.last().expect("checked len >= 2");
        let max_rpm = (ticks.len() - 1) as f32 * REV_STEP_RPM;

        let req_box = |id: &str| {
            art.motion_fields
                .get(id)
                .filter(|f| f.ink_box.is_positive())
                .map(|f| f.ink_box)
                .ok_or_else(|| format!("cluster-motion.json: missing text box for {id}"))
        };
        for layer in recipe {
            let id = layer.as_str();
            if InstantMetric::from_anzeigen(id).is_some()
                || super::labels::ENGLISH.anzeigen(id).is_some()
            {
                let _ = req_box(id)?;
            }
        }
        let title_box = req_box("anzeigen-title")?;
        let range_box = req_box("anzeigen-range")?;
        let usage_box = req_box("anzeigen-usage")?;
        let col_spacing = (usage_box.center().x - range_box.center().x).abs();
        let col_width = (col_spacing - ANZEIGEN_COL_GUTTER).max(range_box.width());
        let title_growth = Rect::from_min_max(
            pos2(art.navigation.min.x + LABEL_PADDING, title_box.min.y),
            pos2((channel.min.x - LABEL_PADDING).max(title_box.max.x), title_box.max.y),
        );

        Ok(Self {
            channel,
            pointer_y,
            zero_tick_y,
            step_y,
            max_rpm,
            title_growth,
            col_width,
            metric_digit_height: range_box.height(),
        })
    }

    /// Vertical translation in scene units that moves `rpm` on `anzeigen-ticks` under
    /// `anzeigen-pointer` (`y = 335`).
    pub(super) fn rev_scale_offset_y(&self, rpm: f32) -> f32 {
        let clamped = rpm.clamp(0.0, self.max_rpm);
        let sample_y = self.zero_tick_y - (clamped / REV_STEP_RPM) * self.step_y;
        self.pointer_y - sample_y
    }

    /// Anchored growth bounds in scene units for a text layer in `recipes.anzeigen`.
    fn text_bounds(&self, id: &str, ink_box: Rect) -> Rect {
        match id {
            "anzeigen-title" => anchored_growth_box(ink_box, TextAlign::Center, self.title_growth),
            "anzeigen-unit" => {
                let unit_growth = self.channel.shrink2(vec2(LABEL_PADDING * 0.5, 0.0));
                anchored_growth_box(ink_box, TextAlign::Center, unit_growth)
            }
            "anzeigen-range" | "anzeigen-usage" | "anzeigen-timer" => {
                // Preserve full digit height even when replacing a flat "---" dash sample.
                Rect::from_center_size(
                    ink_box.center(),
                    vec2(self.col_width.max(ink_box.width()), self.metric_digit_height),
                )
            }
            "anzeigen-range-unit" | "anzeigen-usage-unit" | "anzeigen-timer-unit" => {
                Rect::from_center_size(
                    ink_box.center(),
                    vec2(self.col_width.max(ink_box.width()), ink_box.height()),
                )
            }
            _ => ink_box,
        }
    }
}

/// Scene-space `recipes.fuel` fill geometry read directly from `fuel-fill`.
#[derive(Clone, Copy, Debug)]
pub(super) struct FuelGeometry {
    fill_bounds: Rect,
}

impl FuelGeometry {
    /// Reads and validates `recipes.fuel`'s `fuel-fill` bar span from `art`.
    pub(super) fn from_artwork(art: &Artwork) -> Result<Self, String> {
        let recipe = art.recipe(MotionRecipe::Fuel);
        if !recipe.iter().any(|id| id == "fuel-fill") {
            return Err("cluster-motion.json: recipes.fuel missing fuel-fill".into());
        }
        let fill_bounds = art.layer_bounds("fuel-fill");
        if !fill_bounds.is_positive() {
            return Err(format!("cluster-motion.json: invalid fuel-fill bounds {fill_bounds:?}"));
        }
        Ok(Self { fill_bounds })
    }

    /// Horizontal `[min_x, max_x]` clip span in scene units for normalized `level` (`0.0..=1.0`),
    /// returning `None` when the tank is empty (`level <= 0.0`).
    pub(super) fn fill_clip_x(&self, level: f32) -> Option<(f32, f32)> {
        let clamped = level.clamp(0.0, 1.0);
        if clamped <= 0.0 {
            return None;
        }
        Some((self.fill_bounds.min.x, self.fill_bounds.min.x + self.fill_bounds.width() * clamped))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstantMetric {
    Range,
    Consumption,
    SttTimer,
}

impl InstantMetric {
    fn from_anzeigen(id: &str) -> Option<Self> {
        match id {
            "anzeigen-range" => Some(Self::Range),
            "anzeigen-usage" => Some(Self::Consumption),
            "anzeigen-timer" => Some(Self::SttTimer),
            _ => None,
        }
    }

    fn from_personal(id: &str) -> Option<Self> {
        match id {
            "trip-range" => Some(Self::Range),
            "trip-consumption" => Some(Self::Consumption),
            "trip-timer" => Some(Self::SttTimer),
            _ => None,
        }
    }

    fn format(self, vehicle: &CarState) -> String {
        match (self, vehicle.driving) {
            (Self::Range, Some(d)) => d.range_km.to_string(),
            (Self::Consumption, Some(d)) => d
                .instant_consumption_tenths
                .map_or_else(|| "---".into(), |t| format!("{}.{}", t / 10, t % 10)),
            (Self::SttTimer, Some(d)) => {
                if d.stt_secs >= 3600 {
                    format!("{}:{:02}", d.stt_secs / 3600, (d.stt_secs / 60) % 60)
                } else {
                    format!("{:02}:{:02}", d.stt_secs / 60, d.stt_secs % 60)
                }
            }
            (Self::Range, None) => STATIC_DIALS.metrics[0].to_owned(),
            (Self::Consumption, None) => STATIC_DIALS.metrics[1].to_owned(),
            (Self::SttTimer, None) => STATIC_DIALS.metrics[2].to_owned(),
        }
    }
}

/// Displayed engine speed in RPM: `0` when ignition is off, otherwise live RPM (defaulting to
/// the parked idle artwork `875 RPM` when driving telemetry has not been activated).
fn displayed_rpm(vehicle: &CarState) -> f32 {
    if !vehicle.ignition.is_on() {
        return 0.0;
    }
    vehicle.driving.map_or(STATIC_DIALS.idle_rpm, |d| f32::from(d.rpm))
}

fn displayed_fuel_level(vehicle: &CarState) -> f32 {
    vehicle.driving.map_or(STATIC_DIALS.fuel_level, |d| f32::from(d.fuel_level_pct) / 100.0)
}

fn is_anzeigen_rev_label(id: &str) -> bool {
    id.starts_with("anzeigen-rev-")
}

/// Validates the `Anzeigen`, fuel-bar, and `Personal` widget artwork geometry at startup.
pub(in crate::dashboard) fn check_dials_artwork(art: &Artwork) -> Result<(), String> {
    let _ = AnzeigenGeometry::from_artwork(art)?;
    let _ = FuelGeometry::from_artwork(art)?;
    check_widget_fields(art)
}

/// Checks the slot-local Personal text boxes once before a display list can reference them.
fn check_widget_fields(art: &Artwork) -> Result<(), String> {
    let widgets = &art.widgets;
    let slot = art.personal.slot_rects()[0];
    for id in [&widgets.trip, &widgets.temperature, &widgets.assistance, &widgets.rpm]
        .into_iter()
        .flatten()
    {
        if InstantMetric::from_personal(id).is_none() && super::labels::ENGLISH.widget(id).is_none()
        {
            continue;
        }
        let Some(field) = art.widget_fields.get(id) else {
            return Err(format!("personal-widgets.json: missing text box for {id}"));
        };
        let box_rect = field.ink_box;
        if !box_rect.is_positive()
            || box_rect.min.x < 0.0
            || box_rect.min.y < 0.0
            || box_rect.max.x > slot.width()
            || box_rect.max.y > slot.height()
        {
            return Err(format!("personal-widgets.json: invalid text box for {id}"));
        }
    }
    Ok(())
}

/// Draws `recipes.anzeigen` over `pane-night`: themed `anzeigen-tiles` with `tile-hatch`,
/// trip-computer icons and localized/live text via the shared outlined-field helper, soft rev
/// channel, fixed red/white-core pointer, and moving rev ticks & labels clipped to the channel.
pub(in crate::dashboard) fn draw_anzeigen(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
) {
    let recipe = ctx.art.recipe(MotionRecipe::Anzeigen);
    let geom = &ctx.slots.anzeigen;
    let localized = labels(ctx.vehicle.language);
    let mut text = ClusterText::new(painter, fit);

    for layer in recipe {
        let id = layer.as_str();
        if id == "anzeigen-tiles" {
            sprites
                .draw(painter, fit, SpriteKey::AnzeigenBackdrop, || anzeigen_backdrop_shapes(ctx));
            continue;
        }
        if id == "anzeigen-ticks" {
            if ctx.vehicle.driving.is_some() {
                let strip = &ctx.art.motion_strips.rpm;
                let dy = strip.offset_y(displayed_rpm(ctx.vehicle));
                let clipped =
                    painter.with_clip_rect(painter.clip_rect().intersect(fit.rect(strip.clip)));
                sprites.draw_strip(&clipped, fit, SpriteKey::RevStrip, vec2(0.0, dy), || {
                    ctx.art
                        .recipe(strip.recipe)
                        .iter()
                        .flat_map(|layer_id| ctx.art.layer(layer_id).iter())
                        .collect()
                });
            } else {
                let dy = geom.rev_scale_offset_y(displayed_rpm(ctx.vehicle));
                let clipped =
                    painter.with_clip_rect(painter.clip_rect().intersect(fit.rect(geom.channel)));
                sprites.draw_offset(
                    &clipped,
                    fit,
                    SpriteKey::AnzeigenRevScale,
                    vec2(0.0, dy),
                    || {
                        recipe
                            .iter()
                            .filter(|layer_id| {
                                layer_id.as_str() == "anzeigen-ticks"
                                    || is_anzeigen_rev_label(layer_id)
                            })
                            .flat_map(|layer_id| ctx.art.layer(layer_id).iter())
                            .collect()
                    },
                );
            }
            continue;
        }
        if is_anzeigen_rev_label(id) {
            continue;
        }
        let metric = InstantMetric::from_anzeigen(id).map(|m| m.format(ctx.vehicle));
        let translated = localized.and_then(|l| l.anzeigen(id));
        if let Some(value) = metric.as_deref().or(translated) {
            text.draw_outlined(
                ctx.art,
                sprites,
                OutlinedLayer::Scene(id),
                TextAlign::Center,
                value,
                |ink_box| geom.text_bounds(id, ink_box),
            );
            continue;
        }
        sprites.draw(painter, fit, SpriteKey::Layer(id), || ctx.art.layer(id).iter().collect());
    }
}

/// Draws the live 0–210 km/h moving speed strip (`recipes.speed-strip`) clipped to
/// `strips.kmh.clip` after the fixed red `speed-pointer` has been drawn underneath.
pub(in crate::dashboard) fn draw_speed_strip(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
) {
    let strip = &ctx.art.motion_strips.kmh;
    let dy = strip.offset_y(f32::from(ctx.vehicle.speed) / 100.0);
    let clipped = painter.with_clip_rect(painter.clip_rect().intersect(fit.rect(strip.clip)));
    sprites.draw_strip(&clipped, fit, SpriteKey::SpeedStrip, vec2(0.0, dy), || {
        ctx.art
            .recipe(strip.recipe)
            .iter()
            .flat_map(|layer_id| ctx.art.layer(layer_id).iter())
            .collect()
    });
}

/// Builds the themed `anzeigen-tiles` layer followed by `tile-hatch` repeated once per tile
/// via [`hatch::static_layer_shapes`].
fn anzeigen_backdrop_shapes<'a>(ctx: &'a UpperContext<'_>) -> Vec<Cow<'a, Shape>> {
    let tiles = ctx.art.layer("anzeigen-tiles");
    let hatches = hatch::static_layer_shapes(ctx.art, ctx.palette, "anzeigen-tiles");
    let mut shapes = Vec::with_capacity(tiles.len() + hatches.len());
    for (idx, tile) in tiles.iter().enumerate() {
        shapes.push(ctx.palette.recolor_shape("anzeigen-tiles", idx, tile));
    }
    shapes.extend(hatches.into_iter().map(Cow::Owned));
    shapes
}

/// Draws `recipes.fuel` in JSON order, clipping `fuel-fill` horizontally to the vehicle's live
/// fuel level (or `0.70` when untouched) while keeping track, pump, reserve bar, ticks, and labels
/// fixed. Respects any outer clip (including the ignition scissor reveal) and opacity on `painter`.
pub(in crate::dashboard) fn draw_fuel(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
) {
    let recipe = ctx.art.recipe(MotionRecipe::Fuel);
    for layer in recipe {
        let id = layer.as_str();
        if id == "fuel-fill" {
            let Some((min_x, max_x)) =
                ctx.slots.fuel.fill_clip_x(displayed_fuel_level(ctx.vehicle))
            else {
                continue;
            };
            let win_clip = Rect::from_min_max(
                pos2(fit.pos(pos2(min_x, 0.0)).x, f32::NEG_INFINITY),
                pos2(fit.pos(pos2(max_x, 0.0)).x, f32::INFINITY),
            );
            let clipped = painter.with_clip_rect(painter.clip_rect().intersect(win_clip));
            sprites
                .draw(&clipped, fit, SpriteKey::Layer(id), || ctx.art.layer(id).iter().collect());
            continue;
        }
        sprites.draw(painter, fit, SpriteKey::Layer(id), || ctx.art.layer(id).iter().collect());
    }
}

/// Draws the ordered Personal layers at either slot origin without recolouring their paths.
pub(in crate::dashboard) fn draw_personal_widget(
    painter: &Painter,
    fit: &Fit,
    sprites: &mut Sprites<SpriteKey>,
    ctx: &UpperContext<'_>,
    widget: PersonalWidget,
    rect: Rect,
) {
    let widgets = &ctx.art.widgets;
    let recipe = match widget {
        PersonalWidget::DrivingAids => &widgets.assistance,
        PersonalWidget::EngineTemp => &widgets.temperature,
        PersonalWidget::TripComputer => &widgets.trip,
        PersonalWidget::Rpm => &widgets.rpm,
        PersonalWidget::Blank | PersonalWidget::Navigation => return,
    };
    let offset = rect.min - ctx.art.navigation.min;
    let localized = labels(ctx.vehicle.language);
    let mut text = ClusterText::new(painter, fit);
    for layer in recipe {
        let id = layer.as_str();
        let paths = ctx.art.personal_layer(id);

        let acc_setting = (id == "assist-setting"
            && (localized.is_some() || ctx.acc_distance != AccDistance::Normal))
            .then(|| Labels::acc_distance(ctx.vehicle.language, ctx.acc_distance));
        let reading = InstantMetric::from_personal(id).map(|m| m.format(ctx.vehicle));
        if let Some(value) =
            acc_setting.or(reading.as_deref()).or_else(|| localized.and_then(|l| l.widget(id)))
        {
            text.draw_outlined(
                ctx.art,
                sprites,
                OutlinedLayer::Personal { id, slot_min: rect.min },
                TextAlign::Center,
                value,
                |bounds| {
                    if id.ends_with("-heading") {
                        Rect::from_center_size(
                            bounds.center(),
                            vec2(bounds.width(), TRANSLATED_HEADING_HEIGHT),
                        )
                    } else if reading.is_some() {
                        // A dash sample is only three units tall. Live digits use the full row.
                        Rect::from_center_size(bounds.center(), PERSONAL_TRIP_READING_SIZE)
                    } else {
                        bounds
                    }
                },
            );
            continue;
        }
        if widget == PersonalWidget::DrivingAids {
            if let Some(band) = acc_band_index(id)
                && !ctx.acc_distance.band_active(band)
            {
                let mut dimmed = painter.clone();
                dimmed.multiply_opacity(ACC_INACTIVE_BAND_ALPHA);
                sprites.draw_offset(&dimmed, fit, SpriteKey::PersonalLayer(id), offset, || {
                    paths.iter().collect()
                });
                continue;
            }
            if id == "assist-markers" && ctx.acc_distance != AccDistance::Normal {
                sprites.draw_offset(
                    painter,
                    fit,
                    SpriteKey::PersonalAccMarkers(ctx.acc_distance),
                    offset,
                    || {
                        let band_bounds =
                            ["assist-band-1", "assist-band-2", "assist-band-3"].map(|b| {
                                ctx.art
                                    .personal_layer(b)
                                    .iter()
                                    .fold(Rect::NOTHING, |acc, s| acc.union(s.path.bounds()))
                            });
                        let (center_x, dx, dy) = acc_wedge_shift(band_bounds, ctx.acc_distance);
                        paths.iter().map(|s| shift_acc_wedges(s, center_x, dx, dy)).collect()
                    },
                );
                continue;
            }
        }
        let clipped;
        let target = match id {
            "rpm-needle" if ctx.vehicle.ignition.is_on() => {
                let rpm = displayed_rpm(ctx.vehicle).clamp(0.0, ctx.art.personal.rpm.max);
                let step = (rpm / 25.0).round() as u16;
                sprites.retain(|k| !matches!(k, SpriteKey::RpmNeedle(s) if *s != step));
                let quantized_rpm = f32::from(step) * 25.0;
                sprites.draw_offset(painter, fit, SpriteKey::RpmNeedle(step), offset, || {
                    let rotation = ctx.art.personal.needle_rotation(quantized_rpm);
                    paths.iter().map(|shape| shape.transformed(&rotation)).collect()
                });
                continue;
            }
            "temp-coolant-fill" | "temp-oil-fill" => {
                let fill =
                    if id == "temp-coolant-fill" { STATIC_DIALS.coolant } else { STATIC_DIALS.oil };
                if fill <= 0.0 {
                    continue;
                }
                let mut clip = rect;
                clip.min.y = ctx.art.personal.fill_top(fill);
                clip.max.y = ctx.art.personal.fills.bottom;
                clipped = painter.with_clip_rect(painter.clip_rect().intersect(fit.rect(clip)));
                &clipped
            }
            _ => painter,
        };
        sprites.draw_offset(target, fit, SpriteKey::PersonalLayer(id), offset, || {
            paths.iter().collect()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::artwork;
    use nac_vuc::can::Ignition;

    #[test]
    fn displayed_rpm_tracks_ignition_and_uses_single_static_idle_artwork() {
        let mut car = CarState { ignition: Ignition::Off, ..Default::default() };
        assert_eq!(displayed_rpm(&car), 0.0);

        car.ignition = Ignition::On;
        assert_eq!(displayed_rpm(&car), STATIC_DIALS.idle_rpm);
        assert_eq!(STATIC_DIALS.idle_rpm, 875.0);
        assert_eq!(STATIC_DIALS.fuel_level, 0.70);
    }

    #[test]
    fn anzeigen_geometry_reads_json_and_aligns_ticks_under_fixed_pointer() {
        let geom = AnzeigenGeometry::from_artwork(artwork()).expect("valid Anzeigen artwork");
        assert!((geom.pointer_y - 335.0).abs() < 0.01, "pointer_y={}", geom.pointer_y);
        assert!((geom.zero_tick_y - 415.0).abs() < 0.01, "zero_tick_y={}", geom.zero_tick_y);
        assert!((geom.step_y - 47.0).abs() < 0.01, "step_y={}", geom.step_y);
        assert_eq!(geom.max_rpm, 2000.0);

        // Moving the rev scale by rev_scale_offset_y places the matching tick dead on pointer_y.
        assert!((geom.zero_tick_y + geom.rev_scale_offset_y(0.0) - geom.pointer_y).abs() < 1e-4);
        assert!(
            ((geom.zero_tick_y - geom.step_y) + geom.rev_scale_offset_y(500.0) - geom.pointer_y)
                .abs()
                < 1e-4
        );
        assert!(
            ((geom.zero_tick_y - 2.0 * geom.step_y) + geom.rev_scale_offset_y(1000.0)
                - geom.pointer_y)
                .abs()
                < 1e-4
        );
        assert!(
            ((geom.zero_tick_y - 4.0 * geom.step_y) + geom.rev_scale_offset_y(2000.0)
                - geom.pointer_y)
                .abs()
                < 1e-4
        );
        // Idle (875 RPM) sits cleanly between 500 and 1000 RPM, slightly below the 10 mark.
        let idle_dy = geom.rev_scale_offset_y(STATIC_DIALS.idle_rpm);
        assert!((idle_dy - 2.25).abs() < 1e-3, "idle_dy={idle_dy}");
        // Out-of-range RPM clamps to 0..2000.
        assert_eq!(geom.rev_scale_offset_y(-100.0), geom.rev_scale_offset_y(0.0));
        assert_eq!(geom.rev_scale_offset_y(6000.0), geom.rev_scale_offset_y(2000.0));
    }

    #[test]
    fn fuel_geometry_clips_fill_proportionally_across_authored_bar_span() {
        let fuel = FuelGeometry::from_artwork(artwork()).expect("valid fuel artwork");
        assert!((fuel.fill_bounds.min.x - 1703.0).abs() < 0.01);
        assert!((fuel.fill_bounds.width() - 258.0).abs() < 0.01);
        assert_eq!(fuel.fill_clip_x(0.0), None);
        assert_eq!(fuel.fill_clip_x(-0.2), None);
        let (x0, x70) = fuel.fill_clip_x(STATIC_DIALS.fuel_level).unwrap();
        assert!((x0 - 1703.0).abs() < 0.01);
        assert!((x70 - (1703.0 + 258.0 * 0.70)).abs() < 0.01);
        let (_, x_full) = fuel.fill_clip_x(1.5).unwrap();
        assert!((x_full - (1703.0 + 258.0)).abs() < 0.01);
    }

    #[test]
    fn needle_pivot_stays_fixed_and_half_scale_points_up() {
        let art = artwork();
        let geometry = &art.personal;
        let [x, y] = geometry.rpm.pivot;
        let pivot = pos2(x, y);
        for rpm in [0.0, STATIC_DIALS.idle_rpm, 3500.0, 7000.0] {
            assert!(geometry.needle_rotation(rpm).apply(pivot).distance(pivot) < 0.001);
        }
        let tip = pos2(1790.0, 411.5);
        let idle = geometry.needle_rotation(STATIC_DIALS.idle_rpm).apply(tip);
        assert!(idle.x < pivot.x && (idle.y - pivot.y).abs() < 0.1);
        let noon = geometry.needle_rotation(3500.0).apply(tip);
        assert!(noon.y < pivot.y && (noon.x - pivot.x).abs() < 0.1);
    }

    #[test]
    fn temperature_clips_run_from_the_cold_baseline_to_the_top() {
        let geometry = &artwork().personal;
        assert_eq!(geometry.fill_top(STATIC_DIALS.coolant), geometry.fills.bottom);
        assert_eq!(geometry.fill_top(STATIC_DIALS.oil), geometry.fills.bottom);
        assert_eq!(geometry.fill_top(0.5), (geometry.fills.top + geometry.fills.bottom) / 2.0);
        assert_eq!(geometry.fill_top(1.0), geometry.fills.top);
    }

    #[test]
    fn extended_rpm_and_speed_strips_align_labels_under_fixed_pointers() {
        let art = artwork();
        let rpm = &art.motion_strips.rpm;
        let kmh = &art.motion_strips.kmh;

        // Exact offset formulas at 0, middle, and max.
        assert!((rpm.offset_y(0.0) - (-80.0)).abs() < 1e-4);
        assert!((rpm.offset_y(2500.0) - 155.0).abs() < 1e-4);
        assert!((rpm.offset_y(5000.0) - 390.0).abs() < 1e-4);
        assert!((kmh.offset_y(0.0) - 0.0).abs() < 1e-4);
        assert!((kmh.offset_y(90.0) - 445.5).abs() < 1e-4);
        assert!((kmh.offset_y(210.0) - 1039.5).abs() < 1e-4);

        // Actual authored strip label ink-boxes land centered on pointer_y after offset_y.
        let center_y = |id: &str| {
            art.layer(id)
                .iter()
                .fold(Rect::NOTHING, |acc, shape| acc.union(shape.path.bounds()))
                .center()
                .y
        };
        for (layer, value) in
            [("anzeigen-rev-0", 0.0), ("anzeigen-rev-25", 2500.0), ("anzeigen-rev-50", 5000.0)]
        {
            let y = center_y(layer) + rpm.offset_y(value);
            assert!(
                (y - rpm.pointer_y).abs() < 2.0,
                "{layer} at {value} rpm landed at y={y}, expected near {}",
                rpm.pointer_y
            );
        }
        for (layer, value) in
            [("speed-low", 0.0), ("speed-mark-90", 90.0), ("speed-mark-210", 210.0)]
        {
            let y = center_y(layer) + kmh.offset_y(value);
            assert!(
                (y - kmh.pointer_y).abs() < 2.0,
                "{layer} at {value} km/h landed at y={y}, expected near {}",
                kmh.pointer_y
            );
        }
    }
}
