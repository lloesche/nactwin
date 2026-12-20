//! CAN turn-by-turn navigation guidance pane for the cluster's right-hand `lvds-navigation` area
//! (shown by default when no live LVDS2 picture is present; disable with `--no-cluster-guidance`).
//!
//! Renders maneuver pictograms, the dynamic 15-segment intersection rose, the 8-segment approach
//! bargraph, distance, street / road-panel / exit text and ETA from [`nac_cluster::Navigation`]
//! using the cluster's bundled labels face.

use std::f32::consts::{FRAC_PI_2, PI};

use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2,
};
use nac_cluster::{
    Distance, Eta, Guidance, IntersectionRose, ManeuverShape, Navigation, RoseSegment, Side,
};

use super::{ICE, draw_arc, format_hm};
use crate::dashboard::cluster_fonts::{MIN_PAINT_FONT_SIZE, labels_font};
use crate::dashboard::fit::Fit;
use crate::dashboard::theme::ClusterPalette;

/// Returns whether `nav` currently has any guidance content to render in the right pane.
pub(super) fn has_content(nav: &Navigation) -> bool {
    GuidanceView::from_nav(nav).is_some()
}

/// Draws the CAN turn-by-turn guidance pane inside `nav_rect` when at least one element is
/// active to display.
pub(super) fn draw(
    painter: &Painter,
    fit: &Fit,
    nav: &Navigation,
    nav_rect: Rect,
    palette: &ClusterPalette,
) {
    if let Some(view) = GuidanceView::from_nav(nav) {
        draw_guidance_pane(painter, fit, &view, nav_rect, palette);
    }
}

/// Resolved maneuver graphic to draw in the left column of the guidance pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManeuverGraphic {
    /// Static 6-bit maneuver pictogram (`0x169` pre-instruction or `0x3a1`/`0x229`/`0x0a9` picto).
    Picto(ManeuverShape),
    /// Dynamic 15-segment intersection rose sent by `0x3a1`/`0x229`/`0x0a9` for normal junctions.
    Rose { rose: IntersectionRose, roundabout: bool },
}

/// Resolved, single-source-of-truth view of what [`draw_guidance_pane`] will render.
///
/// Immediate maneuver fields (`picto`, `rose`, `roundabout`, `distance`, `bargraph`,
/// street/panel/exit text) are read strictly while `guidance.instruction_active` is true;
/// otherwise the pane falls back to `0x169`'s pre-instruction (`pre_picto` / `pre_distance`)
/// without leaking `guidance`'s `roundabout` flag or drawing a stale bargraph.
struct GuidanceView<'a> {
    graphic: Option<ManeuverGraphic>,
    calculating: bool,
    bargraph: Option<u8>,
    distance_text: String,
    primary: Option<&'a str>,
    secondary: Option<&'a str>,
    eta_summary: Option<String>,
}

impl<'a> GuidanceView<'a> {
    fn from_nav(nav: &'a Navigation) -> Option<Self> {
        if !nav.has_guidance() {
            return None;
        }
        let g = &nav.guidance;
        let (graphic, distance, bargraph, primary, secondary) = if g.instruction_active {
            let (primary, secondary) = guidance_lines(g);
            let graphic = g
                .picto
                .map(|picto| ManeuverGraphic::Picto(picto.shape(g.roundabout)))
                .or_else(|| {
                    g.rose
                        .has_any()
                        .then_some(ManeuverGraphic::Rose { rose: g.rose, roundabout: g.roundabout })
                });
            (graphic, g.distance, Some(g.bargraph), primary, secondary)
        } else {
            (
                nav.pre_picto.map(|picto| ManeuverGraphic::Picto(picto.shape(false))),
                nav.pre_distance,
                None,
                None,
                None,
            )
        };
        let distance_text = distance_heading(distance, nav.calculating);
        let eta_summary = eta_summary(nav);
        let has_content = graphic.is_some()
            || nav.calculating
            || !distance_text.is_empty()
            || bargraph.is_some_and(|lit| lit > 0)
            || primary.is_some()
            || eta_summary.is_some();
        has_content.then_some(Self {
            graphic,
            calculating: nav.calculating,
            bargraph,
            distance_text,
            primary,
            secondary,
            eta_summary,
        })
    }
}

fn draw_guidance_pane(
    painter: &Painter,
    fit: &Fit,
    view: &GuidanceView<'_>,
    nav_rect: Rect,
    palette: &ClusterPalette,
) {
    let s = fit.scale();
    let w = nav_rect.width();
    let h = nav_rect.height();
    let screen = fit.rect(nav_rect);
    let clipped = painter.with_clip_rect(painter.clip_rect().intersect(screen));

    clipped.rect_filled(screen, 0.0, palette.guidance_bg);
    clipped.line_segment(
        [screen.left_top(), screen.left_bottom()],
        Stroke::new(1.5 * s, palette.guidance_divider),
    );

    let arrow_center = pos2(nav_rect.min.x + w * 0.22, nav_rect.min.y + h * 0.41);
    let arrow_radius = (h * 0.155).min(w * 0.14);
    match view.graphic {
        Some(ManeuverGraphic::Picto(shape)) => {
            draw_maneuver_picto(&clipped, fit, arrow_center, arrow_radius, shape, palette);
        }
        Some(ManeuverGraphic::Rose { rose, roundabout }) => {
            draw_intersection_rose(
                &clipped,
                fit,
                arrow_center,
                arrow_radius,
                rose,
                roundabout,
                palette,
            );
        }
        None if view.calculating => {
            clipped.circle_stroke(
                fit.pos(arrow_center),
                h * 0.09 * s,
                Stroke::new(4.0 * s, palette.guidance_accent),
            );
        }
        None => {}
    }
    if let Some(bargraph) = view.bargraph {
        let bar_rect = Rect::from_min_size(
            pos2(nav_rect.min.x + w * 0.37, nav_rect.min.y + h * 0.22),
            vec2(w * 0.023, h * 0.36),
        );
        draw_bargraph(&clipped, fit, bar_rect, bargraph, palette);
    }

    let text_x = nav_rect.min.x + w * 0.43;
    let text_max_w = (nav_rect.max.x - text_x - w * 0.035) * s;
    if !view.distance_text.is_empty() {
        draw_truncated_line(
            &clipped,
            fit.pos(pos2(text_x, nav_rect.min.y + h * 0.27)),
            text_max_w,
            h * 0.112 * s,
            ICE,
            &view.distance_text,
        );
    }

    if let Some(street) = view.primary {
        draw_truncated_line(
            &clipped,
            fit.pos(pos2(text_x, nav_rect.min.y + h * 0.43)),
            text_max_w,
            h * 0.063 * s,
            palette.guidance_accent,
            street,
        );
    }
    if let Some(sub) = view.secondary {
        draw_truncated_line(
            &clipped,
            fit.pos(pos2(text_x, nav_rect.min.y + h * 0.53)),
            text_max_w,
            h * 0.046 * s,
            ICE,
            sub,
        );
    }

    if let Some(summary) = &view.eta_summary {
        let strip_y = nav_rect.max.y - h * 0.14;
        let pad_x = w * 0.035;
        let eta_x = nav_rect.min.x + w * 0.052;
        clipped.line_segment(
            [
                fit.pos(pos2(nav_rect.min.x + pad_x, strip_y)),
                fit.pos(pos2(nav_rect.max.x - pad_x, strip_y)),
            ],
            Stroke::new(1.5 * s, palette.guidance_divider),
        );
        draw_truncated_line(
            &clipped,
            fit.pos(pos2(eta_x, nav_rect.max.y - h * 0.07)),
            (nav_rect.max.x - eta_x - pad_x) * s,
            h * 0.054 * s,
            ICE,
            summary,
        );
    }
}

/// Paints a single guidance text line in the bundled labels face, truncated cleanly with an
/// ellipsis when guest text exceeds `max_width`, and skipped if `font_size` is below the minimum
/// legible size.
fn draw_truncated_line(
    painter: &Painter,
    left_center: Pos2,
    max_width: f32,
    font_size: f32,
    color: Color32,
    text: &str,
) {
    if !(font_size.is_finite()
        && font_size >= MIN_PAINT_FONT_SIZE
        && max_width.is_finite()
        && max_width > 0.0)
    {
        return;
    }
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat::simple(labels_font(font_size), color),
    );
    job.wrap = TextWrapping::truncate_at_width(max_width);
    job.break_on_newline = false;
    let galley = painter.layout_job(job);
    let pos = pos2(left_center.x, left_center.y - galley.rect.height() / 2.0);
    painter.galley(pos, galley, color);
}

fn draw_bargraph(painter: &Painter, fit: &Fit, area: Rect, lit: u8, palette: &ClusterPalette) {
    let lit = lit.min(8);
    let step = area.height() / 8.0;
    let seg_h = step * 0.68;
    for i in 0..8u8 {
        // Segments fill from bottom (closest to maneuver) to top.
        let active = (7 - i) < lit;
        let y = area.min.y + f32::from(i) * step;
        let rect = fit.rect(Rect::from_min_size(pos2(area.min.x, y), vec2(area.width(), seg_h)));
        painter.rect_filled(
            rect,
            2.0 * fit.scale(),
            if active { palette.guidance_accent } else { palette.guidance_accent_dim },
        );
    }
}

fn side_sign(side: Side) -> f32 {
    match side {
        Side::Left => -1.0,
        Side::Right => 1.0,
    }
}

fn draw_maneuver_picto(
    painter: &Painter,
    fit: &Fit,
    center_scene: Pos2,
    radius_scene: f32,
    shape: ManeuverShape,
    palette: &ClusterPalette,
) {
    let s = fit.scale();
    let c = fit.pos(center_scene);
    let r = radius_scene * s;
    let stroke = Stroke::new(10.0 * s, ICE);
    let dim_stroke = Stroke::new(6.0 * s, palette.guidance_accent_dim);

    match shape {
        ManeuverShape::Straight => {
            let tip = c + vec2(0.0, -r * 0.72);
            painter.line_segment([c + vec2(0.0, r * 0.85), tip], stroke);
            draw_arrowhead(painter, tip, vec2(0.0, -1.0), 22.0 * s, ICE);
        }
        ManeuverShape::Turn(side) => {
            let d = side_sign(side);
            let pts = [
                c + vec2(-d * r * 0.25, r * 0.85),
                c + vec2(-d * r * 0.25, -r * 0.10),
                c + vec2(d * r * 0.65, -r * 0.10),
            ];
            painter.add(Shape::line(pts.to_vec(), stroke));
            draw_arrowhead(painter, pts[2], vec2(d, 0.0), 22.0 * s, ICE);
        }
        ManeuverShape::Slight(side) | ManeuverShape::Exit(side) => {
            let d = side_sign(side);
            if matches!(shape, ManeuverShape::Exit(_)) {
                painter.line_segment(
                    [c + vec2(-d * r * 0.25, r * 0.85), c + vec2(-d * r * 0.25, -r * 0.75)],
                    dim_stroke,
                );
            }
            let pts = [
                c + vec2(-d * r * 0.25, r * 0.85),
                c + vec2(-d * r * 0.25, r * 0.08),
                c + vec2(d * r * 0.55, -r * 0.68),
            ];
            painter.add(Shape::line(pts.to_vec(), stroke));
            draw_arrowhead(painter, pts[2], vec2(d * 0.707, -0.707), 22.0 * s, ICE);
        }
        ManeuverShape::Sharp(side) => {
            let d = side_sign(side);
            let pts = [
                c + vec2(-d * r * 0.35, r * 0.85),
                c + vec2(-d * r * 0.35, -r * 0.45),
                c + vec2(d * r * 0.55, r * 0.35),
            ];
            painter.add(Shape::line(pts.to_vec(), stroke));
            draw_arrowhead(painter, pts[2], vec2(d * 0.707, 0.707), 22.0 * s, ICE);
        }
        ManeuverShape::UTurn(side) => {
            let d = side_sign(side);
            let arch_r = r * 0.36;
            let arch_c = c + vec2(0.0, -r * 0.22);
            painter.line_segment(
                [c + vec2(-d * arch_r, r * 0.82), arch_c + vec2(-d * arch_r, 0.0)],
                stroke,
            );
            draw_arc(
                painter,
                arch_c,
                arch_r,
                std::f32::consts::PI,
                2.0 * std::f32::consts::PI,
                16,
                stroke,
            );
            let tip = c + vec2(d * arch_r, r * 0.42);
            painter.line_segment([arch_c + vec2(d * arch_r, 0.0), tip], stroke);
            draw_arrowhead(painter, tip, vec2(0.0, 1.0), 21.0 * s, ICE);
        }
        ManeuverShape::Roundabout => {
            let ring_r = r * 0.45;
            painter.circle_stroke(c, ring_r, Stroke::new(8.0 * s, palette.guidance_accent));
            painter.line_segment([c + vec2(0.0, r * 0.90), c + vec2(0.0, ring_r)], stroke);
            let tip = c + vec2(r * 0.86, 0.0);
            painter.line_segment([c + vec2(ring_r, 0.0), tip], stroke);
            draw_arrowhead(painter, tip, vec2(1.0, 0.0), 20.0 * s, ICE);
        }
        ManeuverShape::Destination => {
            let pole_top = c + vec2(-r * 0.32, -r * 0.65);
            let pole_bottom = c + vec2(-r * 0.32, r * 0.78);
            painter.line_segment([pole_top, pole_bottom], stroke);
            let flag = Rect::from_min_max(pole_top, c + vec2(r * 0.55, r * 0.02));
            painter.rect_stroke(
                flag,
                CornerRadius::same((2.0 * s).clamp(0.0, 255.0) as u8),
                Stroke::new(4.0 * s, ICE),
                StrokeKind::Inside,
            );
            let cw = flag.width() / 3.0;
            let ch = flag.height() / 2.0;
            for row in 0..2 {
                for col in 0..3 {
                    if (row + col) % 2 == 0 {
                        let cell = Rect::from_min_size(
                            pos2(flag.min.x + col as f32 * cw, flag.min.y + row as f32 * ch),
                            vec2(cw, ch),
                        );
                        painter.rect_filled(cell, 0.0, ICE);
                    }
                }
            }
        }
        ManeuverShape::Other(_) => {
            // Unmapped pictogram code: draw a neutral, non-directional diamond outline so we
            // never give the driver a wrong turn direction.
            let d = r * 0.52;
            let pts = vec![
                c + vec2(0.0, -d),
                c + vec2(d, 0.0),
                c + vec2(0.0, d),
                c + vec2(-d, 0.0),
                c + vec2(0.0, -d),
            ];
            painter.add(Shape::line(pts, Stroke::new(7.0 * s, palette.guidance_accent)));
        }
    }
}

fn draw_intersection_rose(
    painter: &Painter,
    fit: &Fit,
    center_scene: Pos2,
    radius_scene: f32,
    rose: IntersectionRose,
    roundabout: bool,
    palette: &ClusterPalette,
) {
    let s = fit.scale();
    let c = fit.pos(center_scene);
    let r = radius_scene * s;
    let stroke = Stroke::new(10.0 * s, ICE);
    let dim_stroke = Stroke::new(6.0 * s, palette.guidance_accent_dim);
    let ring_r = r * 0.45;
    let has_active = rose.has_active();

    let ray_dir = |index: usize| {
        let theta = FRAC_PI_2 - (index + 1) as f32 * (PI / 8.0);
        vec2(theta.cos(), theta.sin())
    };

    // Passive junction arms first so active maneuver strokes always sit cleanly on top.
    for (i, &seg) in rose.segments.iter().enumerate() {
        if seg != RoseSegment::Road {
            continue;
        }
        let dir = ray_dir(i);
        let start = if roundabout { c + dir * ring_r } else { c };
        let end = c + dir * (r * if roundabout { 0.78 } else { 0.72 });
        painter.line_segment([start, end], dim_stroke);
    }

    if roundabout {
        painter.circle_stroke(c, ring_r, Stroke::new(8.0 * s, palette.guidance_accent));
        painter.line_segment(
            [c + vec2(0.0, r * 0.90), c + vec2(0.0, ring_r)],
            if has_active { stroke } else { dim_stroke },
        );
        for (i, &seg) in rose.segments.iter().enumerate() {
            if seg != RoseSegment::Active {
                continue;
            }
            let dir = ray_dir(i);
            let tip = c + dir * (r * 0.86);
            painter.line_segment([c + dir * ring_r, tip], stroke);
            draw_arrowhead(painter, tip, dir, 20.0 * s, ICE);
        }
    } else {
        let approach = c + vec2(0.0, r * 0.85);
        if has_active {
            for (i, &seg) in rose.segments.iter().enumerate() {
                if seg != RoseSegment::Active {
                    continue;
                }
                let dir = ray_dir(i);
                let tip = c + dir * (r * 0.78);
                painter.add(Shape::line(vec![approach, c, tip], stroke));
                draw_arrowhead(painter, tip, dir, 22.0 * s, ICE);
            }
        } else {
            painter.line_segment([approach, c], dim_stroke);
        }
    }
}

fn draw_arrowhead(painter: &Painter, tip: Pos2, dir: egui::Vec2, size: f32, color: Color32) {
    let perp = vec2(-dir.y, dir.x);
    let back = tip - dir * size;
    let left = back + perp * (size * 0.72);
    let right = back - perp * (size * 0.72);
    painter.add(Shape::convex_polygon(
        vec![tip + dir * (size * 0.35), left, right],
        color,
        Stroke::NONE,
    ));
}

fn format_metric(distance: Distance) -> String {
    match distance {
        Distance::Meters(m) if m >= 1000 => {
            let km = m / 1000;
            let tenths = (m % 1000) / 100;
            if tenths == 0 { format!("{km} km") } else { format!("{km}.{tenths} km") }
        }
        Distance::Meters(m) => format!("{m} m"),
        Distance::Kilometers(km) => format!("{km} km"),
    }
}

fn distance_heading(distance: Option<Distance>, calculating: bool) -> String {
    match distance {
        Some(distance) => format_metric(distance),
        None if calculating => "Calculating...".to_owned(),
        None => String::new(),
    }
}

/// Picks up to two distinct non-empty guidance text lines in priority order: street name, road
/// panel sign, exit street name.
fn guidance_lines(g: &Guidance) -> (Option<&str>, Option<&str>) {
    let mut lines =
        [g.street_name.as_str(), g.road_panel_name.as_str(), g.exit_street_name.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty());
    let primary = lines.next();
    let secondary = lines.find(|&s| Some(s) != primary);
    (primary, secondary)
}

fn eta_summary(nav: &Navigation) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(km) = nav.arrival_distance_km {
        parts.push(format!("{km} km"));
    }
    if let Some(Eta { hour, minute }) = nav.eta {
        parts.push(format!("ETA {}", format_hm(hour, minute)));
    }
    (!parts.is_empty()).then(|| parts.join("   •   "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_metric_distances() {
        assert_eq!(format_metric(Distance::Meters(250)), "250 m");
        assert_eq!(format_metric(Distance::Meters(1000)), "1 km");
        assert_eq!(format_metric(Distance::Meters(1200)), "1.2 km");
        assert_eq!(format_metric(Distance::Kilometers(14)), "14 km");
    }

    #[test]
    fn guidance_view_avoids_empty_panes_stale_inactive_fields_and_roundabout_leaks() {
        let mut nav = Navigation { active: true, ..Navigation::default() };
        assert!(GuidanceView::from_nav(&nav).is_none());

        // Active instruction with zero content and zero bargraph segments does not draw an empty
        // pane.
        nav.guidance.instruction_active = true;
        assert!(GuidanceView::from_nav(&nav).is_none());
        nav.guidance.instruction_active = false;

        // Calculating alone draws the indicator without a bargraph.
        nav.calculating = true;
        let view = GuidanceView::from_nav(&nav).unwrap();
        assert_eq!(view.distance_text, "Calculating...");
        assert_eq!(view.bargraph, None);

        // Inactive guidance with stale fields must not override pre_picto or leak roundabout.
        nav.calculating = false;
        nav.pre_picto = nac_cluster::ManeuverPicto::from_raw(6);
        nav.pre_distance = Some(Distance::Meters(800));
        nav.guidance.instruction_active = false;
        nav.guidance.picto = nac_cluster::ManeuverPicto::from_raw(12);
        nav.guidance.roundabout = true;
        nav.guidance.street_name = "Stale Street".into();
        let view = GuidanceView::from_nav(&nav).unwrap();
        assert_eq!(view.graphic, Some(ManeuverGraphic::Picto(ManeuverShape::Turn(Side::Right))));
        assert_eq!(view.distance_text, "800 m");
        assert_eq!(view.bargraph, None);
        assert_eq!(view.primary, None);

        // Active NavLane without picto keeps its own distance, bargraph and road panel.
        nav.guidance = Guidance {
            instruction_active: true,
            distance: Some(Distance::Meters(200)),
            bargraph: 5,
            road_panel_name: "Frankfurt West".into(),
            ..Guidance::default()
        };
        let view = GuidanceView::from_nav(&nav).unwrap();
        assert_eq!(view.graphic, None);
        assert_eq!(view.distance_text, "200 m");
        assert_eq!(view.bargraph, Some(5));
        assert_eq!(view.primary, Some("Frankfurt West"));
        assert_eq!(view.secondary, None);

        // Active dynamic intersection rose with picto=None resolves to ManeuverGraphic::Rose.
        let mut rose = IntersectionRose::default();
        rose.segments[4] = RoseSegment::Active;
        rose.segments[7] = RoseSegment::Road;
        nav.guidance = Guidance {
            instruction_active: true,
            rose,
            distance: Some(Distance::Meters(20)),
            bargraph: 8,
            street_name: "Neuer Jungfernstieg".into(),
            ..Guidance::default()
        };
        let view = GuidanceView::from_nav(&nav).unwrap();
        assert_eq!(view.graphic, Some(ManeuverGraphic::Rose { rose, roundabout: false }));
        assert_eq!(view.distance_text, "20 m");
        assert_eq!(view.bargraph, Some(8));
        assert_eq!(view.primary, Some("Neuer Jungfernstieg"));
    }

    #[test]
    fn formats_guidance_lines_and_eta_without_dropping_exit_name() {
        let mut nav = Navigation::default();
        assert_eq!(guidance_lines(&nav.guidance), (None, None));
        assert_eq!(eta_summary(&nav), None);

        nav.guidance.road_panel_name = "Frankfurt West".into();
        nav.guidance.exit_street_name = "Exit 12".into();
        assert_eq!(guidance_lines(&nav.guidance), (Some("Frankfurt West"), Some("Exit 12")));

        nav.guidance.street_name = "Frankfurt West".into();
        assert_eq!(guidance_lines(&nav.guidance), (Some("Frankfurt West"), Some("Exit 12")));

        nav.guidance.street_name = "Mainzer Landstr.".into();
        nav.arrival_distance_km = Some(18);
        nav.eta = Some(Eta { hour: 14, minute: 35 });
        assert_eq!(
            guidance_lines(&nav.guidance),
            (Some("Mainzer Landstr."), Some("Frankfurt West"))
        );
        assert_eq!(eta_summary(&nav).as_deref(), Some("18 km   •   ETA 14:35"));

        nav.eta = Some(Eta { hour: 9, minute: 5 });
        assert_eq!(eta_summary(&nav).as_deref(), Some("18 km   •   ETA 9:05"));
    }
}
