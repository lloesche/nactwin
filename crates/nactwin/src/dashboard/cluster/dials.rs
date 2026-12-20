//! Pure-vector renderer for the 12-inch cluster's `"Anzeigen"` (dials) view and `"Personal"`
//! dual-widget slots.
//!
//! In `"Anzeigen"`, draws over `pane-night` (`[1700..2500, 132..612]`):
//! - a 6×10 themed mosaic checkerboard built from `ClusterPalette::bricks`;
//! - the centre `Sofortinformationen` trip-computer block (range, instant consumption, Stop &
//!   Start timer) across columns `0..5`;
//! - the far-right vertical `tr/minx100` rev tape (`20/15/10/5/0`) in column `5` with a
//!   theme-invariant red horizontal pointer bar.
//!
//! In `"Personal"`, the two slots share a fixed themed backdrop.
//!
//! Because `nac_vuc::can::Vehicle` does not yet model fuel range, consumption, Stop & Start
//! duration, or engine RPM, all fixed readings live in [`STATIC_DIALS`] as artwork matched to the
//! parked idling car (both rev needles drop to `0` when ignition is off).

use eframe::egui::{
    Align, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2,
};
use nac_cluster::PersonalWidget;
use nac_vuc::can::Vehicle as CarState;

use super::ICE;
use super::labels::labels;
use crate::dashboard::SpriteKey;
use crate::dashboard::art::Artwork;
use crate::dashboard::cluster_fonts::{ClusterText, FaceKey, TextAlign};
use crate::dashboard::fit::Fit;
use crate::dashboard::motion::timing::{DRAWER_ROWS, MOSAIC_COLS};
use crate::dashboard::raster::Sprites;
use crate::dashboard::theme::ClusterPalette;
use crate::dashboard::upper::UpperContext;

/// Metric entry for the three-column `Sofortinformationen` trip-computer card.
#[derive(Clone, Copy)]
enum TripMetricKind {
    Range,
    Consumption,
    EcoTimer,
}

#[derive(Clone, Copy)]
struct TripMetric {
    kind: TripMetricKind,
    value: &'static str,
    unit: &'static str,
}

/// Single home for the fixed artwork readings shown in `"Anzeigen"` and `"Personal"` when no
/// live vehicle telemetry is modelled for those signals.
struct StaticDialsArt {
    heading: &'static str,
    metrics: [TripMetric; 3],
    idle_rpm: f32,
    /// Below 50 °C both gauges are empty. No temperature signals are modelled yet.
    coolant: f32,
    oil: f32,
}

const STATIC_DIALS: StaticDialsArt = StaticDialsArt {
    heading: "Sofortinformationen",
    metrics: [
        TripMetric { kind: TripMetricKind::Range, value: "440", unit: "km" },
        TripMetric { kind: TripMetricKind::Consumption, value: "---", unit: "L/100" },
        TripMetric { kind: TripMetricKind::EcoTimer, value: "00:00", unit: "min:s" },
    ],
    // The photographed idle needle is horizontal, 30° along the 240° sweep.
    idle_rpm: 875.0,
    coolant: 0.0,
    oil: 0.0,
};

/// Theme-invariant red pointer bar colour matched to the cluster's speed/rev tape pointers.
const POINTER_RED: Color32 = Color32::from_rgb(0xff, 0x35, 0x3e);
const POINTER_CORE: Color32 = Color32::from_rgb(0xff, 0xc2, 0xc6);
const POINTER_GLOW: Color32 = Color32::from_rgba_premultiplied(90, 19, 22, 90);
/// Translucent frosted badge fill behind the three `Sofortinformationen` icons.
const BADGE_FILL: Color32 = Color32::from_rgba_premultiplied(52, 56, 60, 66);
const BADGE_RIM: Color32 = Color32::from_rgba_premultiplied(87, 91, 96, 96);
/// Dark translucent channel behind the vertical rev-tape graduations.
const REV_CHANNEL_FILL: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 148);
/// Vertical seam separating the left instruments pane from the right pane.
const PANE_SEAM: Color32 = Color32::from_rgba_premultiplied(44, 48, 52, 52);
/// Opacity applied to `palette.bricks` cells so `pane-night`'s vertical gradient shows through.
const CHECKER_ALPHA: f32 = 0.62;

/// Vertical rev-tape scale (`0..2000 RPM` in `500 RPM` steps, labelled `0..20 × 100`).
const REV_LABELS: [&str; 5] = ["0", "5", "10", "15", "20"];
const REV_STEP_RPM: f32 = 500.0;
const REV_TOP_RPM: f32 = (REV_LABELS.len() - 1) as f32 * REV_STEP_RPM;
const REV_UNIT_LABEL: &str = "tr/minx100";
/// Vertical offsets (scene units from `tape_rect.min.y`) for the rev channel and graduation band.
const REV_CHANNEL_TOP: f32 = 68.0;
const REV_CHANNEL_BOTTOM: f32 = 332.0;
const REV_TOP_TICK_Y: f32 = 100.0;
const REV_BOTTOM_TICK_Y: f32 = 292.0;
const REV_UNIT_BOTTOM_INSET: f32 = 76.0;
/// Full-scale icon badge radius in scene units for the `Sofortinformationen` metric columns.
const BADGE_RADIUS: f32 = 34.0;

/// Displayed engine speed in RPM: `0` when ignition is off, otherwise the fixed idle artwork
/// (`875 RPM`) because `Vehicle` does not model engine RPM yet.
fn displayed_rpm(vehicle: &CarState) -> f32 {
    if vehicle.ignition.is_on() { STATIC_DIALS.idle_rpm } else { 0.0 }
}

/// Draws the complete `"Anzeigen"` right pane inside `pane` (`[1700..2500, 132..612]`):
/// themed 6×10 checkerboard, `Sofortinformationen` across columns `0..5`, and vertical
/// `tr/minx100` rev tape in column `5`.
pub(in crate::dashboard) fn draw_anzeigen(
    painter: &Painter,
    fit: &Fit,
    pane: Rect,
    vehicle: &CarState,
    palette: &ClusterPalette,
) {
    draw_checkerboard(painter, fit, pane, palette);

    painter.line_segment(
        [fit.pos(pane.left_top()), fit.pos(pane.left_bottom())],
        Stroke::new(1.5 * fit.scale(), PANE_SEAM),
    );

    let col_w = pane.width() / MOSAIC_COLS as f32;
    let split_x = pane.max.x - col_w;
    let trip_rect = Rect::from_min_max(pane.min, pos2(split_x, pane.max.y));
    let rev_rect = Rect::from_min_max(pos2(split_x, pane.min.y), pane.max);

    draw_trip_computer(painter, fit, trip_rect, vehicle);
    draw_rev_tape(painter, fit, rev_rect, displayed_rpm(vehicle));
}

/// The dense mosaic is specific to Anzeigen.
fn draw_checkerboard(painter: &Painter, fit: &Fit, area: Rect, palette: &ClusterPalette) {
    let cell_w = area.width() / MOSAIC_COLS as f32;
    let cell_h = area.height() / DRAWER_ROWS as f32;
    for r in 0..DRAWER_ROWS {
        let y = area.min.y + cell_h * r as f32;
        // Subtle vertical gradient: darker bricks near the top header, lifting cleanly toward the
        // bottom strip just like the filmed `Anzeigen` and `Personal` checkerboards.
        let base_shade = match r {
            0..=1 => 0,
            2..=4 => 1,
            5..=7 => 2,
            _ => 3,
        };
        for c in 0..MOSAIC_COLS {
            let parity = (r + c) % 2;
            let shade = base_shade + parity * 2;
            let rect =
                Rect::from_min_size(pos2(area.min.x + cell_w * c as f32, y), vec2(cell_w, cell_h));
            let color = palette.bricks[shade].gamma_multiply(CHECKER_ALPHA);
            painter.rect_filled(fit.snap_rect(rect), 0.0, color);
        }
    }
}

/// The full-width Anzeigen trip computer occupies the first five mosaic columns.
fn draw_trip_computer(painter: &Painter, fit: &Fit, area: Rect, vehicle: &CarState) {
    let text = ClusterText::new(painter, fit);
    let h = area.height();

    let heading_y = area.min.y + h * 0.19;
    text.draw_unboxed(
        FaceKey::Labels,
        pos2(area.center().x, heading_y),
        Align::Center,
        27.0,
        ICE,
        labels(vehicle.language).map_or(STATIC_DIALS.heading, |l| l.trip),
    );

    let col_span = 158.0;
    let badge_y = area.min.y + h * 0.385;
    let value_y = area.min.y + h * 0.565;
    let unit_y = area.min.y + h * 0.655;

    for (idx, metric) in STATIC_DIALS.metrics.into_iter().enumerate() {
        let cx = area.center().x + (idx as f32 - 1.0) * col_span;
        draw_metric_badge(painter, &text, fit, pos2(cx, badge_y), metric.kind);
        text.draw_unboxed(
            FaceKey::Figures,
            pos2(cx, value_y),
            Align::Center,
            33.0,
            Color32::WHITE,
            metric.value,
        );
        text.draw_unboxed(FaceKey::Labels, pos2(cx, unit_y), Align::Center, 19.0, ICE, metric.unit);
    }
}

fn draw_metric_badge(
    painter: &Painter,
    text: &ClusterText<'_>,
    fit: &Fit,
    center: Pos2,
    kind: TripMetricKind,
) {
    let s = fit.scale();
    let c = fit.pos(center);
    let r = BADGE_RADIUS * s;
    painter.circle_filled(c, r, BADGE_FILL);
    painter.circle_stroke(c, r, Stroke::new(1.5 * s, BADGE_RIM));

    let icon_stroke = Stroke::new(2.4 * s, Color32::WHITE);
    let pt = |dx: f32, dy: f32| pos2(c.x + dx * r, c.y + dy * r);

    match kind {
        TripMetricKind::Range => {
            // Left horizontal arrow pointing into a compact fuel pump.
            painter.line_segment([pt(-0.56, 0.0), pt(-0.22, 0.0)], icon_stroke);
            painter.line_segment([pt(-0.34, -0.14), pt(-0.20, 0.0)], icon_stroke);
            painter.line_segment([pt(-0.34, 0.14), pt(-0.20, 0.0)], icon_stroke);

            let body = Rect::from_min_max(pt(-0.08, -0.34), pt(0.32, 0.36));
            painter.rect_stroke(
                body,
                CornerRadius::same((2.0 * s).round() as u8),
                icon_stroke,
                StrokeKind::Middle,
            );
            let window = Rect::from_min_max(pt(0.0, -0.24), pt(0.24, -0.04));
            painter.rect_filled(window, 0.0, Color32::WHITE);
            // Pump base bar and right nozzle hose.
            painter.line_segment([pt(-0.15, 0.36), pt(0.39, 0.36)], icon_stroke);
            painter.line_segment([pt(0.32, -0.16), pt(0.47, -0.02)], icon_stroke);
            painter.line_segment([pt(0.47, -0.02), pt(0.47, 0.24)], icon_stroke);
            painter.line_segment([pt(0.47, 0.24), pt(0.35, 0.24)], icon_stroke);
        }
        TripMetricKind::Consumption => {
            // Petrol jerrycan silhouette with angled top-left corner, handle and inner X rib.
            let corners = [
                pt(-0.14, -0.36),
                pt(0.34, -0.36),
                pt(0.34, 0.38),
                pt(-0.34, 0.38),
                pt(-0.34, -0.14),
            ];
            for i in 0..corners.len() {
                painter.line_segment([corners[i], corners[(i + 1) % corners.len()]], icon_stroke);
            }
            painter.line_segment([pt(-0.04, -0.22), pt(0.22, -0.22)], icon_stroke);
            painter.line_segment([pt(-0.20, -0.04), pt(0.20, 0.26)], icon_stroke);
            painter.line_segment([pt(0.20, -0.04), pt(-0.20, 0.26)], icon_stroke);
        }
        TripMetricKind::EcoTimer => {
            // Stopwatch ring with top crown, side pusher and Stop & Start 'A' glyph.
            let dial_c = pt(0.0, 0.06);
            painter.circle_stroke(dial_c, 0.42 * r, icon_stroke);
            painter.line_segment([pt(-0.14, -0.46), pt(0.14, -0.46)], icon_stroke);
            painter.line_segment([pt(0.0, -0.46), pt(0.0, -0.36)], icon_stroke);
            painter.line_segment([pt(0.28, -0.26), pt(0.39, -0.37)], icon_stroke);
            text.draw_unboxed(
                FaceKey::Labels,
                pos2(center.x, center.y + 0.07 * BADGE_RADIUS),
                Align::Center,
                BADGE_RADIUS * 0.66,
                Color32::WHITE,
                "A",
            );
        }
    }
}

/// Computes the vertical Y coordinate in scene units for `rpm` along `tape_rect`'s `0..2000 RPM`
/// channel (`20/15/10/5/0 × 100`).
fn rev_pointer_y(tape_rect: Rect, rpm: f32) -> f32 {
    let top_y = tape_rect.min.y + REV_TOP_TICK_Y;
    let bottom_y = tape_rect.min.y + REV_BOTTOM_TICK_Y;
    let frac = rpm.clamp(0.0, REV_TOP_RPM) / REV_TOP_RPM;
    bottom_y - frac * (bottom_y - top_y)
}

fn draw_rev_tape(painter: &Painter, fit: &Fit, tape_rect: Rect, rpm: f32) {
    let s = fit.scale();
    let channel = Rect::from_min_max(
        pos2(tape_rect.min.x, tape_rect.min.y + REV_CHANNEL_TOP),
        pos2(tape_rect.max.x, tape_rect.min.y + REV_CHANNEL_BOTTOM),
    );
    painter.rect_filled(fit.snap_rect(channel), 0.0, REV_CHANNEL_FILL);

    // Red pointer bar behind the numerals so `0` stays crisp when ignition is off.
    let py = rev_pointer_y(tape_rect, rpm);
    let bar = Rect::from_min_max(
        pos2(tape_rect.min.x + 10.0, py - 3.0),
        pos2(tape_rect.max.x - 10.0, py + 3.0),
    );
    let glow = bar.expand2(vec2(3.0, 2.5));
    painter.rect_filled(fit.rect(glow), CornerRadius::same((3.0 * s).round() as u8), POINTER_GLOW);
    painter.rect_filled(fit.rect(bar), CornerRadius::same((2.0 * s).round() as u8), POINTER_RED);
    let core = Rect::from_min_max(pos2(bar.min.x + 4.0, py - 1.0), pos2(bar.max.x - 4.0, py + 1.0));
    painter.rect_filled(fit.rect(core), 0.0, POINTER_CORE);

    let text = ClusterText::new(painter, fit);
    let label_right_x = tape_rect.max.x - 36.0;
    let tick_left_x = tape_rect.max.x - 26.0;
    let tick_right_x = tape_rect.max.x - 12.0;

    for (i, label) in REV_LABELS.into_iter().enumerate() {
        let y = rev_pointer_y(tape_rect, i as f32 * REV_STEP_RPM);
        text.draw_unboxed(
            FaceKey::Figures,
            pos2(label_right_x, y),
            Align::Max,
            21.0,
            Color32::WHITE,
            label,
        );
        painter.line_segment(
            [fit.pos(pos2(tick_left_x, y)), fit.pos(pos2(tick_right_x, y))],
            Stroke::new(3.0 * s, Color32::WHITE),
        );
    }

    text.draw_unboxed(
        FaceKey::Labels,
        pos2(tape_rect.center().x, tape_rect.max.y - REV_UNIT_BOTTOM_INSET),
        Align::Center,
        17.5,
        ICE,
        REV_UNIT_LABEL,
    );
}

/// A 122-unit trip column with a three-unit gutter per side and the sample range digit height.
const TRIP_READING_SIZE: eframe::egui::Vec2 = vec2(116.0, 31.0);

/// Common cap height in scene units, leaving room for descenders in the 26–27 unit boxes.
const TRANSLATED_HEADING_HEIGHT: f32 = 22.0;

fn trip_reading(id: &str) -> Option<&'static str> {
    match id {
        "trip-range" => Some(STATIC_DIALS.metrics[0].value),
        "trip-consumption" => Some(STATIC_DIALS.metrics[1].value),
        "trip-timer" => Some(STATIC_DIALS.metrics[2].value),
        _ => None,
    }
}

/// Checks the slot-local text boxes once before a display list can reference them.
pub(in crate::dashboard) fn check_widget_fields(art: &Artwork) -> Result<(), String> {
    let widgets = &art.widgets;
    let slot = art.personal.slot_rects()[0];
    for id in [&widgets.trip, &widgets.temperature, &widgets.assistance, &widgets.rpm]
        .into_iter()
        .flatten()
    {
        if trip_reading(id).is_none() && super::labels::ENGLISH.widget(id).is_none() {
            continue;
        }
        let Some(field) = art.widget_fields.get(id) else {
            return Err(format!("personal-widgets.json: missing text box for {id}"));
        };
        let [x, y, w, h] = field.ink_box;
        if x < 0.0
            || y < 0.0
            || w <= 0.0
            || h <= 0.0
            || x + w > slot.width()
            || y + h > slot.height()
        {
            return Err(format!("personal-widgets.json: invalid text box for {id}"));
        }
    }
    Ok(())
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
        let paths = ctx.art.layer(id);

        let reading = trip_reading(id);
        // Preserve the supplied numeric outlines while the readings match their samples.
        if let Some(value) = reading
            .filter(|v| *v != ctx.art.widget_fields[id].text)
            .or_else(|| localized.and_then(|l| l.widget(id)))
        {
            let field = &ctx.art.widget_fields[id];
            let [x, y, w, h] = field.ink_box;
            let mut bounds = Rect::from_min_size(rect.min + vec2(x, y), vec2(w, h));
            if id.ends_with("-heading") {
                bounds =
                    Rect::from_center_size(bounds.center(), vec2(w, TRANSLATED_HEADING_HEIGHT));
            } else if reading.is_some() {
                // A dash sample is only three units tall. Live digits use the full row.
                bounds = Rect::from_center_size(bounds.center(), TRIP_READING_SIZE);
            }
            text.draw_in_box(bounds, field.face, TextAlign::Center, ICE, value);
            continue;
        }
        let clipped;
        let target = match id {
            "rpm-needle" if ctx.vehicle.ignition.is_on() => {
                sprites.draw_offset(painter, fit, SpriteKey::IdleNeedle, offset, || {
                    let rotation = ctx.art.personal.needle_rotation(STATIC_DIALS.idle_rpm);
                    paths
                        .iter()
                        .map(|shape| {
                            let mut needle = shape.clone();
                            needle.path = shape.path.transformed(&rotation);
                            needle
                        })
                        .collect()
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
        sprites.draw_offset(target, fit, SpriteKey::Layer(id), offset, || paths.iter().collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nac_vuc::can::Ignition;

    #[test]
    fn displayed_rpm_tracks_ignition_and_uses_single_static_idle_artwork() {
        let mut car = CarState { ignition: Ignition::Off, ..Default::default() };
        assert_eq!(displayed_rpm(&car), 0.0);

        car.ignition = Ignition::On;
        assert_eq!(displayed_rpm(&car), STATIC_DIALS.idle_rpm);
        assert_eq!(STATIC_DIALS.idle_rpm, 875.0);
    }

    #[test]
    fn rev_pointer_y_maps_zero_idle_and_top_monotonically_within_channel() {
        let tape = Rect::from_min_size(pos2(2366.67, 132.0), vec2(133.33, 480.0));
        let y0 = rev_pointer_y(tape, 0.0);
        let idle = rev_pointer_y(tape, STATIC_DIALS.idle_rpm);
        let y2000 = rev_pointer_y(tape, 2000.0);
        assert_eq!(y0, tape.min.y + REV_BOTTOM_TICK_Y);
        assert_eq!(y2000, tape.min.y + REV_TOP_TICK_Y);
        assert!((idle - (y0 - 0.4375 * (y0 - y2000))).abs() < 1e-4, "idle={idle}");
        // Out-of-range RPM clamps cleanly to the 0..2000 channel endpoints.
        assert_eq!(rev_pointer_y(tape, -100.0), y0);
        assert_eq!(rev_pointer_y(tape, 6000.0), y2000);
    }

    #[test]
    fn needle_pivot_stays_fixed_and_half_scale_points_up() {
        let art = crate::dashboard::art::artwork();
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
        let geometry = &crate::dashboard::art::artwork().personal;
        assert_eq!(geometry.fill_top(STATIC_DIALS.coolant), geometry.fills.bottom);
        assert_eq!(geometry.fill_top(STATIC_DIALS.oil), geometry.fills.bottom);
        assert_eq!(geometry.fill_top(0.5), (geometry.fills.top + geometry.fills.bottom) / 2.0);
        assert_eq!(geometry.fill_top(1.0), geometry.fills.top);
    }
}
