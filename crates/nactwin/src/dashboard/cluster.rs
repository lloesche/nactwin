//! The 12" panoramic cluster in its hood. A separate ECU, so the dashboard draws its instruments
//! and status bar itself and places the head unit's second output in the map area. The layout is
//! the cluster's navigation view: status bar across the top, gear and digital speed on the
//! driver's side, the map on the right.

use eframe::egui::{Align2, Color32, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};

use super::icons::{self, Icon};
use super::{AXIS, CentredBox, Frame, Gear, VENTS_TOP, Vehicle, Video, paint, theme};

/// The hood: half its width at the top, its top edge, the half width where it meets the vents.
const HOOD_HALF_WIDTH: f32 = 493.0;
const HOOD_TOP: f32 = 6.0;
const HOOD_BOTTOM: f32 = VENTS_TOP - 2.0;
const HOOD_FOOT_HALF_WIDTH: f32 = 452.0;
const HOOD_CORNER: f32 = 70.0;
/// How far the hood's dark inside (the cowl) is set in from its outer edge.
const COWL_INSET: f32 = 26.0;

/// The display's lit area: half width, top, height.
const LCD_HALF_WIDTH: f32 = 405.0;
const LCD_TOP: f32 = 86.0;
const LCD_HEIGHT: f32 = 232.0;
/// The display's dark glass wings beyond the lit area: how far they reach out, and where.
const WING_REACH: f32 = 40.0;
const WING_KNEE: f32 = 186.0;

const BAR_HEIGHT: f32 = 30.0;
/// The head unit's second output, as drawn into the map area.
const MAP_ASPECT: f32 = 800.0 / 480.0;

/// The driver's-side instruments, in design units.
const SPEED_BOX: CentredBox = CentredBox::new(AXIS - 162.0, 238.0, 68.0, 60.0);
const GEAR: (f32, f32) = (AXIS - 142.0, 177.0);
/// The engine-speed bar: from, to, height.
const REV_BAR: (f32, f32, f32) = (AXIS - 391.0, AXIS - 331.0, 232.0);
const TELLTALE_SIZE: f32 = 22.0;
const LOW_BEAM: (f32, f32) = (AXIS - 95.0, 179.0);
const PARKING_BRAKE: (f32, f32) = (AXIS - 207.0, 300.0);
const SEATBELT: (f32, f32) = (AXIS - 357.0, 300.0);

pub(super) fn draw(f: &Frame, vehicle: &Vehicle, map: Option<&Video>) {
    draw_hood(f);
    draw_housing(f);
    let lcd = lcd(f);
    if vehicle.ignition {
        paint::vertical_gradient(f.painter, lcd, theme::CLUSTER_BACKGROUND, theme::GLASS);
        let map_width = (LCD_HEIGHT - BAR_HEIGHT) * MAP_ASPECT;
        let map_rect = Rect::from_min_max(
            pos2(lcd.right() - f.len(map_width), lcd.top() + f.len(BAR_HEIGHT)),
            lcd.right_bottom(),
        );
        draw_map(f, map_rect, map);
        draw_status_bar(f, lcd, vehicle);
        draw_instruments(f, vehicle);
    }
    draw_glare(f, lcd);
}

fn lcd(f: &Frame) -> Rect {
    f.rect(AXIS - LCD_HALF_WIDTH, LCD_TOP, 2.0 * LCD_HALF_WIDTH, LCD_HEIGHT)
}

/// The binnacle: a broad visor whose sides taper down to the vents, dark inside.
fn draw_hood(f: &Frame) {
    let p = f.painter;
    let outer = hood_outline(f, 0.0);
    paint::gradient_polygon(p, &outer, theme::DASH_UPPER_LIT, theme::DASH_UPPER);
    // Light catching the hood's rounded top edge (the outline without its feet).
    let brow = outer[1..outer.len() - 1].to_vec();
    p.add(Shape::line(brow, Stroke::new(f.len(1.5), paint::lighten(theme::DASH_UPPER_LIT, 0.12))));
    paint::gradient_polygon(p, &hood_outline(f, COWL_INSET), theme::COWL_CEILING, theme::COWL);
}

/// The hood's outline, or the cowl's set `inset` inside it: from the left foot up and round the
/// top corners to the right foot (open at the bottom, where it meets the vents).
fn hood_outline(f: &Frame, inset: f32) -> Vec<Pos2> {
    let (top, half, foot) =
        (HOOD_TOP + inset, HOOD_HALF_WIDTH - inset, HOOD_FOOT_HALF_WIDTH - inset);
    let r = f.len(HOOD_CORNER - inset * 0.6);
    let [left_foot, left_top, right_top, right_foot] = [
        (AXIS - foot, HOOD_BOTTOM),
        (AXIS - half, top),
        (AXIS + half, top),
        (AXIS + foot, HOOD_BOTTOM),
    ]
    .map(|(x, y)| f.pos(x, y));
    let mut points = vec![left_foot];
    points.extend(paint::fillet(left_foot, left_top, right_top, r, paint::FILLET_STEPS));
    points.extend(paint::fillet(left_top, right_top, right_foot, r, paint::FILLET_STEPS));
    points.push(right_foot);
    points
}

/// The display's glass: the lit area with a dark wing at each end.
fn draw_housing(f: &Frame) {
    let p = f.painter;
    let bottom = LCD_TOP + LCD_HEIGHT;
    let (left, right) = (AXIS - LCD_HALF_WIDTH, AXIS + LCD_HALF_WIDTH);
    let glass = f.points(&[
        (left, LCD_TOP - 4.0),
        (right, LCD_TOP - 4.0),
        (right + WING_REACH, WING_KNEE),
        (right + WING_REACH - 4.0, bottom + 4.0),
        (left - WING_REACH + 4.0, bottom + 4.0),
        (left - WING_REACH, WING_KNEE),
    ]);
    p.add(Shape::convex_polygon(glass.clone(), theme::GLASS, Stroke::new(f.len(1.0), theme::SEAM)));
    // The wings' outer edges catch a little light.
    let edge = Stroke::new(f.len(1.5), theme::CLUSTER_WING_EDGE);
    p.line_segment([glass[1], glass[2]], edge);
    p.line_segment([glass[5], glass[0]], edge);
    p.rect_filled(lcd(f), 0.0, Color32::BLACK);
}

fn draw_glare(f: &Frame, lcd: Rect) {
    let glare = vec![
        lcd.left_top() + vec2(f.len(60.0), 0.0),
        lcd.left_top() + vec2(f.len(300.0), 0.0),
        lcd.left_bottom() + vec2(f.len(170.0), 0.0),
        lcd.left_bottom() + vec2(f.len(10.0), 0.0),
    ];
    f.painter.add(Shape::convex_polygon(glare, theme::GLARE, Stroke::NONE));
}

fn draw_status_bar(f: &Frame, lcd: Rect, vehicle: &Vehicle) {
    let p = f.painter;
    let bar = Rect::from_min_size(lcd.min, vec2(lcd.width(), f.len(BAR_HEIGHT)));
    paint::vertical_gradient(p, bar, theme::CLUSTER_BAR_LIT, theme::CLUSTER_BAR);
    let size = f.len(17.0);
    let mid = bar.center().y;
    paint::digits(
        p,
        pos2(bar.left() + f.len(14.0), mid),
        Align2::LEFT_CENTER,
        &format!("{:.0}°C", vehicle.outside_temp_c),
        size,
        theme::CLUSTER_TEXT,
    );
    let now = chrono::Local::now().format("%H:%M").to_string();
    paint::digits(
        p,
        pos2(bar.right() - f.len(14.0), mid),
        Align2::RIGHT_CENTER,
        &now,
        size,
        theme::CLUSTER_TEXT,
    );

    if vehicle.hazard && f.blink() {
        for (cx, dir) in [(bar.left() + f.len(120.0), -1.0), (bar.right() - f.len(120.0), 1.0)] {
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
    draw_speed(f, vehicle.speed_kmh);

    let gear = match vehicle.gear {
        Gear::Park => "P",
        Gear::Reverse => "R",
        Gear::Neutral => "N",
        Gear::Drive => "D",
    };
    paint::bold_text(
        p,
        f.pos(GEAR.0, GEAR.1),
        Align2::CENTER_CENTER,
        gear,
        f.len(30.0),
        theme::CLUSTER_TEXT,
    );

    draw_rev_bar(f);

    // Tell-tales, each in its own place.
    let telltales = [
        (Icon::LowBeam, LOW_BEAM, theme::INDICATOR_GREEN, true),
        (Icon::ParkingBrake, PARKING_BRAKE, theme::WARNING_RED, vehicle.gear == Gear::Park),
        (Icon::Seatbelt, SEATBELT, theme::WARNING_RED, vehicle.speed_kmh < 1.0),
    ];
    for (icon, (x, y), color, lit) in telltales {
        if lit {
            icons::draw(p, icon, f.pos(x, y), f.len(TELLTALE_SIZE), color);
        }
    }
}

/// The digital speed in its rounded frame, the unit below.
fn draw_speed(f: &Frame, speed_kmh: f32) {
    let p = f.painter;
    let frame = f.boxed(SPEED_BOX);
    p.rect_stroke(
        frame,
        f.len(13.0),
        Stroke::new(f.len(4.5), theme::CLUSTER_TEXT),
        StrokeKind::Middle,
    );
    paint::digits(
        p,
        frame.center(),
        Align2::CENTER_CENTER,
        &format!("{speed_kmh:.0}"),
        f.len(34.0),
        theme::CLUSTER_TEXT,
    );
    paint::text(
        p,
        frame.center_bottom() + vec2(0.0, f.len(16.0)),
        Align2::CENTER_CENTER,
        "km/h",
        f.len(11.0),
        theme::TEXT_MUTED,
    );
}

/// The small engine-speed bar beside the speed: a track, its red zone, and the idle marker.
fn draw_rev_bar(f: &Frame) {
    let p = f.painter;
    let (from, to, y) = REV_BAR;
    let track = Stroke::new(f.len(3.0), theme::REV_TRACK);
    p.line_segment([f.pos(from, y), f.pos(to, y)], track);
    let red_from = from + (to - from) * 0.7;
    p.line_segment([f.pos(red_from, y), f.pos(to, y)], Stroke::new(f.len(3.0), theme::WARNING_RED));
    let idle = f.pos(from + (to - from) * 0.15, y);
    p.circle_filled(idle, f.len(5.0), theme::CLUSTER_TEXT);
    p.circle_filled(idle, f.len(2.5), theme::WARNING_RED);
}

fn draw_map(f: &Frame, rect: Rect, map: Option<&Video>) {
    let p = f.painter;
    match map {
        Some(video) => {
            let tint = if video.live { Color32::WHITE } else { theme::STALE_TINT };
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            p.image(video.texture, rect, uv, tint);
        }
        None => {
            paint::vertical_gradient(p, rect, theme::NO_MAP.0, theme::NO_MAP.1);
            let grid = Stroke::new(f.len(1.0), theme::NO_MAP_GRID);
            for k in 1..8 {
                let x = rect.left() + rect.width() * k as f32 / 8.0;
                p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], grid);
            }
            for k in 1..5 {
                let y = rect.top() + rect.height() * k as f32 / 5.0;
                p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], grid);
            }
            paint::text(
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
