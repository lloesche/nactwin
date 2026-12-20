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
//! In `"Personal"`, draws each `400 × 480` half-pane widget (`Drehzahlmesser` circular `0..7`
//! tachometer, `Bordcomputer` trip-computer card, `Leer` blank checkerboard, or the
//! `Motortemperat.` placeholder label — not yet drawn, no reference).
//!
//! Because `nac_vuc::can::Vehicle` does not yet model fuel range, consumption, Stop & Start
//! duration, or engine RPM, all fixed readings live in [`STATIC_DIALS`] as artwork matched to the
//! parked idling car (both rev needles drop to `0` when ignition is off).

use std::f32::consts::PI;

use eframe::egui::{
    Align, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2,
};
use nac_vuc::can::Vehicle as CarState;

use super::ICE;
use super::labels::labels;
use crate::dashboard::cluster_fonts::{ClusterText, FaceKey};
use crate::dashboard::fit::Fit;
use crate::dashboard::motion::timing::{DRAWER_ROWS, MOSAIC_COLS};
use crate::dashboard::motion::{PERSONAL_SLOT_COLS, PersonalSlot, PersonalTile};
use crate::dashboard::theme::ClusterPalette;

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
    /// Placeholder label for `PersonalWidget::EngineTemp` (not yet drawn, no reference).
    engine_temp_label: &'static str,
}

const STATIC_DIALS: StaticDialsArt = StaticDialsArt {
    heading: "Sofortinformationen",
    metrics: [
        TripMetric { kind: TripMetricKind::Range, value: "440", unit: "km" },
        TripMetric { kind: TripMetricKind::Consumption, value: "---", unit: "L/100" },
        TripMetric { kind: TripMetricKind::EcoTimer, value: "00:00", unit: "min:s" },
    ],
    idle_rpm: 800.0,
    engine_temp_label: "Motortemperat.",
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
/// Reference size of the 5-column `"Anzeigen"` trip-computer card (`5/6 × 800`, height `480`).
const TRIP_REF_WIDTH: f32 = 800.0 * 5.0 / 6.0;
const TRIP_REF_HEIGHT: f32 = 480.0;
/// Full-scale icon badge radius in scene units for the `Sofortinformationen` metric columns.
const BADGE_RADIUS: f32 = 34.0;

/// Circular `Drehzahlmesser` tachometer face fill and subtle outer rim.
const DIAL_FACE_FILL: Color32 = Color32::from_rgba_premultiplied(26, 28, 32, 198);
const DIAL_FACE_RIM: Color32 = Color32::from_rgba_premultiplied(74, 78, 84, 110);
/// Circular `Drehzahlmesser` geometry (`0..=7 × 1000 RPM`, `3.5` at 12 o'clock, `33°` per 1000).
const TACH_RADIUS: f32 = 138.0;
const TACH_MAX_RPM: f32 = 7000.0;
const TACH_ZERO_DEG: f32 = 205.5;
const TACH_DEG_PER_KRPM: f32 = 33.0;
const TACH_REDLINE_KRPM: f32 = 5.5;
const TACH_LABELS: [&str; 8] = ["0", "1", "2", "3", "4", "5", "6", "7"];

/// Displayed engine speed in RPM: `0` when ignition is off, otherwise the fixed idle artwork
/// (`800 RPM`) because `Vehicle` does not model engine RPM yet.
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
    draw_checkerboard(painter, fit, pane, 0, MOSAIC_COLS, palette);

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

/// Draws one `400 × 480` `"Personal"` slot (`Left` or `Right`) with its aligned 3-column themed
/// checkerboard and pure-vector tile content.
pub(in crate::dashboard) fn draw_personal_widget(
    painter: &Painter,
    fit: &Fit,
    rect: Rect,
    slot: PersonalSlot,
    tile: PersonalTile,
    vehicle: &CarState,
    palette: &ClusterPalette,
) {
    let col_offset = (slot as usize) * PERSONAL_SLOT_COLS;
    draw_checkerboard(painter, fit, rect, col_offset, PERSONAL_SLOT_COLS, palette);
    if slot == PersonalSlot::Left {
        painter.line_segment(
            [fit.pos(rect.left_top()), fit.pos(rect.left_bottom())],
            Stroke::new(1.5 * fit.scale(), PANE_SEAM),
        );
    }
    match tile {
        PersonalTile::Blank => {}
        PersonalTile::Rpm => draw_tachometer(painter, fit, rect, displayed_rpm(vehicle)),
        PersonalTile::TripComputer => draw_trip_computer(painter, fit, rect, vehicle),
        PersonalTile::EngineTemp => {
            // Not yet drawn (no real-car reference): render an empty slot with a short label.
            ClusterText::new(painter, fit).draw_unboxed(
                FaceKey::Labels,
                rect.center(),
                Align::Center,
                22.0,
                ICE,
                labels(vehicle.language).map_or(STATIC_DIALS.engine_temp_label, |l| l.engine_temp),
            );
        }
    }
}

/// Draws a `cols × DRAWER_ROWS` themed checkerboard grid across `area`, shading each brick from
/// `palette.bricks` with subtle top-to-bottom progression so it harmonises with `pane-night` and
/// `cl-fixed-instruments` across every OKLCH colour theme.
fn draw_checkerboard(
    painter: &Painter,
    fit: &Fit,
    area: Rect,
    col_offset: usize,
    cols: usize,
    palette: &ClusterPalette,
) {
    let cell_w = area.width() / cols as f32;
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
        for c in 0..cols {
            let parity = (r + c + col_offset) % 2;
            let shade = base_shade + parity * 2;
            let rect =
                Rect::from_min_size(pos2(area.min.x + cell_w * c as f32, y), vec2(cell_w, cell_h));
            let color = palette.bricks[shade].gamma_multiply(CHECKER_ALPHA);
            painter.rect_filled(fit.snap_rect(rect), 0.0, color);
        }
    }
}

/// Draws the `Sofortinformationen` trip-computer card (heading + 3 icon/value/unit columns)
/// scaled uniformly to fit `area`.
fn draw_trip_computer(painter: &Painter, fit: &Fit, area: Rect, vehicle: &CarState) {
    let text = ClusterText::new(painter, fit);
    let w = area.width();
    let h = area.height();
    let k = (w / TRIP_REF_WIDTH).min(h / TRIP_REF_HEIGHT).min(1.0);

    let heading_y = area.min.y + h * 0.19;
    text.draw_unboxed(
        FaceKey::Labels,
        pos2(area.center().x, heading_y),
        Align::Center,
        27.0 * k,
        ICE,
        labels(vehicle.language).map_or(STATIC_DIALS.heading, |l| l.trip),
    );

    let col_span = 158.0 * k;
    let badge_y = area.min.y + h * 0.385;
    let badge_r = BADGE_RADIUS * k;
    let value_y = area.min.y + h * 0.565;
    let unit_y = area.min.y + h * 0.655;

    for (idx, metric) in STATIC_DIALS.metrics.into_iter().enumerate() {
        let cx = area.center().x + (idx as f32 - 1.0) * col_span;
        draw_metric_badge(painter, &text, fit, pos2(cx, badge_y), badge_r, metric.kind);
        text.draw_unboxed(
            FaceKey::Figures,
            pos2(cx, value_y),
            Align::Center,
            33.0 * k,
            Color32::WHITE,
            metric.value,
        );
        text.draw_unboxed(
            FaceKey::Labels,
            pos2(cx, unit_y),
            Align::Center,
            19.0 * k,
            ICE,
            metric.unit,
        );
    }
}

fn draw_metric_badge(
    painter: &Painter,
    text: &ClusterText<'_>,
    fit: &Fit,
    center: Pos2,
    radius_scene: f32,
    kind: TripMetricKind,
) {
    let s = fit.scale();
    let c = fit.pos(center);
    let r = radius_scene * s;
    painter.circle_filled(c, r, BADGE_FILL);
    painter.circle_stroke(c, r, Stroke::new(1.5 * s, BADGE_RIM));

    let icon_stroke = Stroke::new((2.4 * radius_scene / BADGE_RADIUS) * s, Color32::WHITE);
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
                pos2(center.x, center.y + 0.07 * radius_scene),
                Align::Center,
                radius_scene * 0.66,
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

/// Computes the circular tachometer angle in radians (standard math CCW from +X, converted to
/// screen coords via `(cos, -sin)`) for `rpm` in `0..=7000`.
fn tach_angle_rad(rpm: f32) -> f32 {
    let krpm = rpm.clamp(0.0, TACH_MAX_RPM) / 1000.0;
    (TACH_ZERO_DEG - krpm * TACH_DEG_PER_KRPM) * (PI / 180.0)
}

/// Draws the circular `0..=7` `tr/min x1000` tachometer dial centred in `slot_rect`.
fn draw_tachometer(painter: &Painter, fit: &Fit, slot_rect: Rect, rpm: f32) {
    let s = fit.scale();
    let center = slot_rect.center();
    let c = fit.pos(center);
    let r = TACH_RADIUS * s;

    painter.circle_filled(c, r, DIAL_FACE_FILL);
    painter.circle_stroke(c, r, Stroke::new(1.5 * s, DIAL_FACE_RIM));

    let radial_scene =
        |angle: f32, dist: f32| pos2(center.x + angle.cos() * dist, center.y - angle.sin() * dist);

    // Major ticks at 0..=7 and minor half-ticks at 0.5..=6.5; redline starts at 5.5.
    for half in 0..=14 {
        let krpm = half as f32 * 0.5;
        let angle = tach_angle_rad(krpm * 1000.0);
        let major = half % 2 == 0;
        let color = if krpm >= TACH_REDLINE_KRPM { POINTER_RED } else { Color32::WHITE };
        let outer = TACH_RADIUS - 10.0;
        let inner = outer - if major { 16.0 } else { 9.0 };
        let width = if major { 3.0 } else { 2.0 };
        painter.line_segment(
            [fit.pos(radial_scene(angle, inner)), fit.pos(radial_scene(angle, outer))],
            Stroke::new(width * s, color),
        );
    }

    let text = ClusterText::new(painter, fit);
    for (i, label) in TACH_LABELS.into_iter().enumerate() {
        let angle = tach_angle_rad(i as f32 * 1000.0);
        let color = if (i as f32) >= TACH_REDLINE_KRPM { POINTER_RED } else { Color32::WHITE };
        text.draw_unboxed(
            FaceKey::Figures,
            radial_scene(angle, TACH_RADIUS - 43.0),
            Align::Center,
            22.0,
            color,
            label,
        );
    }

    text.draw_unboxed(
        FaceKey::Labels,
        pos2(center.x, center.y + 42.0),
        Align::Center,
        17.5,
        ICE,
        "tr/min",
    );
    text.draw_unboxed(
        FaceKey::Labels,
        pos2(center.x, center.y + 63.0),
        Align::Center,
        17.5,
        ICE,
        "x1000",
    );

    // White pointer shaft with bright red outer tip (idle at ~800 RPM points nearly horizontal).
    let needle_angle = tach_angle_rad(rpm);
    let shaft_end = TACH_RADIUS - 36.0;
    let tip_end = TACH_RADIUS - 12.0;
    painter.line_segment(
        [fit.pos(radial_scene(needle_angle, 20.0)), fit.pos(radial_scene(needle_angle, shaft_end))],
        Stroke::new(4.2 * s, Color32::WHITE),
    );
    painter.line_segment(
        [
            fit.pos(radial_scene(needle_angle, shaft_end)),
            fit.pos(radial_scene(needle_angle, tip_end)),
        ],
        Stroke::new(4.2 * s, POINTER_RED),
    );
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
        assert_eq!(STATIC_DIALS.idle_rpm, 800.0);
    }

    #[test]
    fn rev_pointer_y_maps_zero_idle_and_top_monotonically_within_channel() {
        let tape = Rect::from_min_size(pos2(2366.67, 132.0), vec2(133.33, 480.0));
        let y0 = rev_pointer_y(tape, 0.0);
        let y800 = rev_pointer_y(tape, STATIC_DIALS.idle_rpm);
        let y2000 = rev_pointer_y(tape, 2000.0);
        assert_eq!(y0, tape.min.y + REV_BOTTOM_TICK_Y);
        assert_eq!(y2000, tape.min.y + REV_TOP_TICK_Y);
        // 800 / 2000 = 40% up from bottom tick (424.0 -> 347.2).
        assert!((y800 - (y0 - 0.4 * (y0 - y2000))).abs() < 1e-4, "y800={y800}");
        // Out-of-range RPM clamps cleanly to the 0..2000 channel endpoints.
        assert_eq!(rev_pointer_y(tape, -100.0), y0);
        assert_eq!(rev_pointer_y(tape, 6000.0), y2000);
    }

    #[test]
    fn tachometer_scale_is_symmetric_around_noon_and_horizontal_near_idle() {
        let deg = |rpm: f32| tach_angle_rad(rpm) * (180.0 / PI);
        assert!((deg(3500.0) - 90.0).abs() < 1e-4, "3.5 sits at 12 o'clock");
        assert!((deg(800.0) - 179.1).abs() < 0.05, "800 RPM idle points nearly horizontal left");
        assert!((deg(0.0) + deg(7000.0) - 180.0).abs() < 1e-4, "0 and 7 mirror horizontally");
        assert_eq!(tach_angle_rad(-100.0), tach_angle_rad(0.0));
        assert_eq!(tach_angle_rad(9000.0), tach_angle_rad(7000.0));
    }
}
