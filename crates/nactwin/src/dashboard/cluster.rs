//! The panoramic instrument cluster: a separate ECU, so the dashboard draws its instruments and
//! status bar itself and places the head unit's second output in the map area.

use eframe::egui::{Align2, Color32, Rect, Shape, Stroke, pos2, vec2};

use super::icons::{self, Icon};
use super::{Frame, Gear, Vehicle, Video, theme};

/// The cluster's display, in design units.
const DISPLAY: (f32, f32, f32, f32) = (606.0, 64.0, 908.0, 268.0);
const BAR_HEIGHT: f32 = 30.0;
const MAX_SPEED: f32 = 220.0;

pub(super) fn draw(f: &Frame, vehicle: &Vehicle, map: Option<&Video>) {
    let p = f.painter;
    let (x, y, w, h) = DISPLAY;
    let display = f.rect(x, y, w, h);
    p.rect_filled(display.expand(f.len(6.0)), f.len(18.0), Color32::from_rgb(2, 2, 3));
    p.rect_filled(display, f.len(14.0), theme::GLASS);

    if vehicle.ignition {
        let map_width = (h - BAR_HEIGHT) * 800.0 / 480.0;
        let map_rect = f.rect(x + w - map_width, y + BAR_HEIGHT, map_width, h - BAR_HEIGHT);
        draw_map(f, map_rect, map);
        draw_status_bar(f, f.rect(x, y, w, BAR_HEIGHT), vehicle);
        draw_instruments(f, vehicle);
    }

    // A faint reflection across the glass.
    let glare = [
        f.pos(x + 40.0, y),
        f.pos(x + 360.0, y),
        f.pos(x + 200.0, y + h),
        f.pos(x - 20.0 + 40.0, y + h),
    ];
    p.add(Shape::convex_polygon(glare.to_vec(), Color32::from_white_alpha(5), Stroke::NONE));
}

fn draw_status_bar(f: &Frame, bar: Rect, vehicle: &Vehicle) {
    let p = f.painter;
    let rounded =
        eframe::egui::CornerRadius { nw: f.len(14.0) as u8, ne: f.len(14.0) as u8, sw: 0, se: 0 };
    p.rect_filled(bar, rounded, theme::NAC_BAR_BOTTOM);
    theme::vertical_gradient(
        p,
        Rect::from_min_max(
            bar.min + vec2(f.len(14.0), 0.0),
            bar.max - vec2(f.len(14.0), bar.height() * 0.5),
        ),
        theme::NAC_BAR_TOP.gamma_multiply(0.6),
        theme::NAC_BAR_BOTTOM,
    );
    let size = f.len(17.0);
    let mid = bar.center().y;
    theme::digits(
        p,
        pos2(bar.left() + f.len(18.0), mid),
        Align2::LEFT_CENTER,
        &format!("{:.0} °C", vehicle.outside_temp_c),
        size,
        Color32::WHITE,
    );
    let now = chrono::Local::now().format("%H:%M").to_string();
    theme::digits(
        p,
        pos2(bar.right() - f.len(18.0), mid),
        Align2::RIGHT_CENTER,
        &now,
        size,
        Color32::WHITE,
    );

    if vehicle.hazard && f.blink() {
        for (cx, dir) in [(bar.left() + f.len(110.0), -1.0), (bar.right() - f.len(110.0), 1.0)] {
            let tip = pos2(cx + dir * f.len(10.0), mid);
            let points = vec![
                tip,
                pos2(cx - dir * f.len(6.0), mid - f.len(9.0)),
                pos2(cx - dir * f.len(6.0), mid + f.len(9.0)),
            ];
            p.add(Shape::convex_polygon(points, theme::INDICATOR_GREEN, Stroke::NONE));
        }
    }
}

fn draw_instruments(f: &Frame, vehicle: &Vehicle) {
    let p = f.painter;

    // Tell-tales, top to bottom.
    let mut telltales = vec![(Icon::LowBeam, theme::INDICATOR_GREEN)];
    if vehicle.gear == Gear::Park {
        telltales.push((Icon::ParkingBrake, theme::WARNING_RED));
    }
    if vehicle.speed_kmh < 1.0 {
        telltales.push((Icon::Seatbelt, theme::WARNING_RED));
    }
    for (k, (icon, color)) in telltales.into_iter().enumerate() {
        icons::draw(p, icon, f.pos(646.0, 132.0 + k as f32 * 52.0), f.len(30.0), color);
    }

    // Speed: an arc gauge around the digital reading.
    let center = f.pos(830.0, 214.0);
    let radius = f.len(96.0);
    let (start, sweep) = (135.0, 270.0);
    theme::arc(
        p,
        center,
        radius,
        start,
        start + sweep,
        Stroke::new(f.len(5.0), Color32::from_rgb(34, 40, 50)),
    );
    let fraction = (vehicle.speed_kmh / MAX_SPEED).clamp(0.0, 1.0);
    if fraction > 0.0 {
        theme::arc(
            p,
            center,
            radius,
            start,
            start + sweep * fraction,
            Stroke::new(f.len(5.0), theme::ACCENT),
        );
    }
    for k in 0..=11 {
        let speed = k as f32 * 20.0;
        let deg = start + sweep * speed / MAX_SPEED;
        let major = k % 2 == 0;
        let inner = radius - f.len(if major { 14.0 } else { 9.0 });
        p.line_segment(
            [
                theme::point_on(center, inner, deg),
                theme::point_on(center, radius - f.len(4.0), deg),
            ],
            Stroke::new(f.len(if major { 2.0 } else { 1.2 }), theme::TEXT_MUTED),
        );
        if major {
            let label = theme::point_on(center, radius - f.len(28.0), deg);
            theme::digits(
                p,
                label,
                Align2::CENTER_CENTER,
                &format!("{speed:.0}"),
                f.len(11.0),
                theme::TEXT_MUTED,
            );
        }
    }
    let needle = theme::point_on(center, radius + f.len(3.0), start + sweep * fraction);
    p.circle_filled(needle, f.len(5.0), Color32::WHITE);

    let square = Rect::from_center_size(center, vec2(f.len(70.0), f.len(70.0)));
    p.rect_stroke(
        square,
        f.len(14.0),
        Stroke::new(f.len(4.0), Color32::WHITE),
        eframe::egui::StrokeKind::Middle,
    );
    theme::digits(
        p,
        center,
        Align2::CENTER_CENTER,
        &format!("{:.0}", vehicle.speed_kmh),
        f.len(40.0),
        Color32::WHITE,
    );
    theme::text(
        p,
        center + vec2(0.0, f.len(52.0)),
        Align2::CENTER_CENTER,
        "km/h",
        f.len(12.0),
        theme::TEXT_MUTED,
    );

    // Gear selector.
    let gears = [(Gear::Park, "P"), (Gear::Reverse, "R"), (Gear::Neutral, "N"), (Gear::Drive, "D")];
    let active = gears.iter().find(|(g, _)| *g == vehicle.gear).map_or("P", |(_, l)| l);
    theme::text(
        p,
        f.pos(1010.0, 180.0),
        Align2::CENTER_CENTER,
        active,
        f.len(46.0),
        Color32::WHITE,
    );
    for (k, (gear, label)) in gears.iter().enumerate() {
        let color = if *gear == vehicle.gear {
            theme::ACCENT
        } else {
            theme::TEXT_MUTED.gamma_multiply(0.6)
        };
        theme::text(
            p,
            f.pos(980.0 + k as f32 * 20.0, 228.0),
            Align2::CENTER_CENTER,
            label,
            f.len(14.0),
            color,
        );
    }
}

fn draw_map(f: &Frame, rect: Rect, map: Option<&Video>) {
    let p = f.painter;
    match map {
        Some(video) => {
            let tint = if video.live { Color32::WHITE } else { Color32::from_gray(110) };
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            p.image(video.texture, rect, uv, tint);
        }
        None => {
            theme::vertical_gradient(
                p,
                rect,
                Color32::from_rgb(14, 20, 30),
                Color32::from_rgb(6, 9, 14),
            );
            let grid = Stroke::new(f.len(1.0), Color32::from_rgb(22, 32, 46));
            for k in 1..8 {
                let x = rect.left() + rect.width() * k as f32 / 8.0;
                p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], grid);
            }
            for k in 1..5 {
                let y = rect.top() + rect.height() * k as f32 / 5.0;
                p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
            }
            theme::text(
                p,
                rect.center(),
                Align2::CENTER_CENTER,
                "no map feed",
                f.len(14.0),
                theme::TEXT_MUTED,
            );
        }
    }
}
