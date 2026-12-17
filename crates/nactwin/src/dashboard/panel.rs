//! The dashboard's surfaces, the vent band with the hazard switch, and the centre console's keys
//! around the touchscreen (German left-hand-drive layout).

use eframe::egui::{Align2, Color32, Rect, Shape, Stroke, StrokeKind, epaint::PathShape, vec2};

use super::controls::{ControlState, KeyLook};
use super::icons::{self, Icon};
use super::{Frame, Vehicle, theme};
use crate::events::{Key, PanelKey, Rotary};

/// Console keys beside the screen: (key, icon, centre x, centre y).
const COLUMN_KEYS: [(PanelKey, Icon, f32, f32); 6] = [
    (PanelKey::Climate, Icon::Climate, 790.0, 560.0),
    (PanelKey::Navigation, Icon::Navigation, 790.0, 650.0),
    (PanelKey::Media, Icon::Media, 790.0, 740.0),
    (PanelKey::Phone, Icon::Phone, 1432.0, 560.0),
    (PanelKey::Apps, Icon::Apps, 1432.0, 650.0),
    (PanelKey::VehicleSettings, Icon::Vehicle, 1432.0, 740.0),
];

const DEMIST_KEYS: [(PanelKey, Icon, f32, f32); 2] = [
    (PanelKey::DemistFront, Icon::DemistFront, 626.0, 522.0),
    (PanelKey::DemistRear, Icon::DemistRear, 700.0, 522.0),
];

const KNOB: (f32, f32) = (1528.0, 530.0);
const START_STOP: (f32, f32) = (652.0, 690.0);

/// The dash itself: upper dash, the cluster's hood, the console's outline.
pub(super) fn draw_dash(f: &Frame) {
    let p = f.painter;

    // The cluster's hood, a dark visor over the panoramic display.
    let hood = [
        f.pos(536.0, 352.0),
        f.pos(556.0, 52.0),
        f.pos(600.0, 14.0),
        f.pos(1516.0, 14.0),
        f.pos(1560.0, 52.0),
        f.pos(1584.0, 352.0),
    ];
    theme::gradient_polygon(p, &hood, theme::HOOD, theme::PIANO_BLACK);
    p.add(PathShape::line(hood[1..5].to_vec(), Stroke::new(f.len(2.0), theme::SEAM)));

    // Console: a piano-black face with a chrome surround.
    let console = theme::rounded_rect_points(f.rect(566.0, 452.0, 1018.0, 400.0), f.len(44.0));
    theme::gradient_polygon(p, &console, theme::PIANO_BLACK, Color32::from_rgb(6, 7, 8));
    let mut outline = console.clone();
    outline.push(console[0]);
    p.add(PathShape::line(outline.clone(), Stroke::new(f.len(5.0), theme::CHROME_DARK)));
    p.add(PathShape::line(outline, Stroke::new(f.len(2.0), theme::CHROME_LIGHT)));

    // The chrome sweep above the demist keys.
    let sweep =
        vec![f.pos(590.0, 590.0), f.pos(612.0, 494.0), f.pos(640.0, 476.0), f.pos(760.0, 476.0)];
    p.add(PathShape::line(sweep, Stroke::new(f.len(1.5), theme::KEY_SYMBOL_DIM)));
}

/// The vents with the hazard switch between them.
pub(super) fn draw_vents(f: &Frame, controls: &mut ControlState, vehicle: &Vehicle) {
    let p = f.painter;
    theme::chrome_line(p, vec![f.pos(566.0, 362.0), f.pos(1584.0, 362.0)], f.len(4.0));
    let band = f.rect(566.0, 368.0, 1018.0, 72.0);
    p.rect_filled(band, f.len(10.0), theme::PIANO_BLACK);

    for x in [584.0, 1104.0] {
        let grille = f.rect(x, 378.0, 460.0, 52.0);
        p.rect_filled(grille, f.len(8.0), Color32::from_rgb(5, 5, 6));
        for k in 0..5 {
            let y = 386.0 + k as f32 * 9.0;
            p.line_segment(
                [f.pos(x + 10.0, y), f.pos(x + 450.0, y)],
                Stroke::new(f.len(2.5), Color32::from_rgb(28, 29, 32)),
            );
        }
        // The louvre's adjuster tab.
        let tab = f.rect(x + 190.0, 396.0, 80.0, 12.0);
        p.rect_filled(tab, f.len(5.0), theme::CHROME_DARK);
        p.rect_filled(tab.shrink(f.len(2.0)), f.len(4.0), theme::CHROME_LIGHT.gamma_multiply(0.8));
    }

    let rect = f.centered(1074.0, 404.0, 52.0, 44.0);
    let look = controls.key(f.ui, rect, Key::Panel(PanelKey::Hazard), f.input);
    p.rect_filled(rect, f.len(6.0), key_fill(look, theme::PLASTIC));
    let lit = vehicle.hazard && f.blink();
    let red =
        if lit { Color32::from_rgb(255, 90, 70) } else { theme::WARNING_RED.gamma_multiply(0.85) };
    let c = rect.center() + vec2(0.0, f.len(2.0));
    for (size, width) in [(17.0, 3.0), (8.0, 2.0)] {
        let points = (0..3)
            .map(|k| theme::point_on(c, f.len(size), -90.0 + 120.0 * k as f32))
            .collect::<Vec<_>>();
        p.add(PathShape::closed_line(points, Stroke::new(f.len(width), red)));
    }
    if lit {
        p.circle_filled(c, f.len(26.0), Color32::from_rgba_unmultiplied(255, 60, 40, 28));
    }
}

/// Keys, knob and START/STOP on the console.
pub(super) fn draw_console(f: &Frame, controls: &mut ControlState, vehicle: &Vehicle) {
    let p = f.painter;

    for (key, icon, x, y) in COLUMN_KEYS {
        let rect = f.centered(x, y, 92.0, 82.0);
        let look = controls.key(f.ui, rect, Key::Panel(key), f.input);
        key_face(f, rect, look);
        icons::draw(p, icon, rect.center() - vec2(0.0, f.len(4.0)), f.len(30.0), symbol(look));
        // The short separator under each key.
        let y = rect.bottom() - f.len(3.0);
        p.line_segment(
            [
                rect.left_bottom() + vec2(f.len(10.0), -f.len(3.0)),
                (rect.right() - f.len(10.0), y).into(),
            ],
            Stroke::new(f.len(1.5), theme::KEY_SYMBOL_DIM.gamma_multiply(0.7)),
        );
    }

    for (key, icon, x, y) in DEMIST_KEYS {
        let rect = f.centered(x, y, 64.0, 50.0);
        let look = controls.key(f.ui, rect, Key::Panel(key), f.input);
        key_face(f, rect, look);
        icons::draw(p, icon, rect.center(), f.len(28.0), symbol(look));
    }

    draw_start_stop(f, controls, vehicle);
    draw_knob(f, controls);
}

fn draw_start_stop(f: &Frame, controls: &mut ControlState, vehicle: &Vehicle) {
    let p = f.painter;
    let (x, y) = START_STOP;
    let center = f.pos(x, y);
    let rect = f.centered(x, y, 96.0, 96.0);
    let look = controls.key(f.ui, rect, Key::Panel(PanelKey::StartStop), f.input);

    p.circle_filled(center, f.len(50.0), theme::CHROME_DARK);
    p.circle_filled(center, f.len(47.0), theme::CHROME_LIGHT);
    p.circle_filled(center, f.len(41.0), Color32::from_rgb(70, 72, 78));
    p.circle_filled(center, f.len(39.0), key_fill(look, Color32::from_rgb(14, 15, 17)));
    theme::text(
        p,
        center - vec2(0.0, f.len(6.0)),
        Align2::CENTER_CENTER,
        "START",
        f.len(17.0),
        theme::KEY_SYMBOL,
    );
    theme::text(
        p,
        center + vec2(0.0, f.len(13.0)),
        Align2::CENTER_CENTER,
        "STOP",
        f.len(10.0),
        theme::KEY_SYMBOL_DIM,
    );
    let led = if vehicle.ignition { theme::AMBER } else { Color32::from_rgb(60, 50, 40) };
    p.circle_filled(center + vec2(0.0, f.len(28.0)), f.len(2.5), led);
}

fn draw_knob(f: &Frame, controls: &mut ControlState) {
    let p = f.painter;
    let (x, y) = KNOB;
    let center = f.pos(x, y);
    let ring = f.centered(x, y, 76.0, 76.0);
    let position = controls.rotary(f.ui, ring, Rotary::VolumeKnob, f.canvas.len(1.0), f.input);
    let cap = f.centered(x, y, 44.0, 44.0);
    let look = controls.key(f.ui, cap, Key::Panel(PanelKey::Power), f.input);

    p.circle_filled(center + vec2(0.0, f.len(3.0)), f.len(40.0), Color32::from_black_alpha(160));
    p.circle_filled(center, f.len(38.0), theme::CHROME_DARK);
    p.circle_filled(center, f.len(36.0), theme::CHROME_LIGHT);
    // Knurling, turning with the knob.
    let turn = position as f32 * 12.0;
    for k in 0..36 {
        let deg = turn + k as f32 * 10.0;
        p.line_segment(
            [theme::point_on(center, f.len(29.0), deg), theme::point_on(center, f.len(35.0), deg)],
            Stroke::new(f.len(1.2), theme::CHROME_DARK),
        );
    }
    p.circle_filled(center, f.len(27.0), Color32::from_rgb(40, 42, 46));
    p.circle_filled(center, f.len(24.0), key_fill(look, Color32::from_rgb(16, 17, 19)));
    icons::draw(p, Icon::Power, center, f.len(20.0), symbol(look));
}

fn key_fill(look: KeyLook, base: Color32) -> Color32 {
    if look.held {
        theme::PLASTIC_PRESSED
    } else if look.hovered {
        theme::lighten(base, 0.06)
    } else {
        base
    }
}

/// The soft glow behind a console key while it is touched.
fn key_face(f: &Frame, rect: Rect, look: KeyLook) {
    if look.held || look.hovered {
        let alpha = if look.held { 46 } else { 16 };
        f.painter.add(Shape::rect_filled(
            rect.shrink(f.len(4.0)),
            f.len(10.0),
            Color32::from_white_alpha(alpha),
        ));
        if look.held {
            f.painter.rect_stroke(
                rect.shrink(f.len(4.0)),
                f.len(10.0),
                Stroke::new(f.len(1.0), theme::ACCENT.gamma_multiply(0.6)),
                StrokeKind::Inside,
            );
        }
    }
}

fn symbol(look: KeyLook) -> Color32 {
    if look.held { theme::ACCENT } else { theme::KEY_SYMBOL }
}
