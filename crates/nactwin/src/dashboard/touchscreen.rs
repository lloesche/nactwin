//! The 7" touchscreen: the head unit's first output, dark while the unit hasn't switched it on,
//! or a status card in the NAC's style while there is no head unit to show. Pointer input on the
//! picture becomes touch events in output pixels.

use eframe::egui::{Align2, Color32, Id, Rect, Sense, Shape, Stroke, pos2, vec2};

use super::icons::{self, Icon};
use super::{CardLine, Frame, Mark, ScreenContent, StatusCard, Video, letterbox, theme, to_output};
use crate::events::{InputEvent, Touch, TouchPhase};

/// The visible screen, in design units (800×480 at 0.675).
const SCREEN: (f32, f32, f32, f32) = (840.0, 490.0, 540.0, 324.0);

/// The finger currently on the screen, in output pixels.
#[derive(Debug, Default)]
pub struct TouchState {
    down_at: Option<(u16, u16)>,
}

pub(super) fn draw(f: &Frame, touch: &mut TouchState, content: &ScreenContent) {
    let p = f.painter;
    let (x, y, w, h) = SCREEN;
    let screen = f.rect(x, y, w, h);
    p.rect_filled(screen.expand(f.len(5.0)), f.len(6.0), Color32::from_rgb(2, 2, 3));
    p.rect_stroke(
        screen.expand(f.len(5.0)),
        f.len(6.0),
        Stroke::new(f.len(1.0), theme::SEAM),
        eframe::egui::StrokeKind::Outside,
    );

    match content {
        ScreenContent::Video(video) => draw_video(f, touch, screen, video),
        ScreenContent::Off => touch.down_at = None,
        ScreenContent::Card(card) => {
            touch.down_at = None;
            draw_card(f, screen, card);
        }
    }

    let glare = vec![
        screen.left_top(),
        screen.left_top() + vec2(screen.width() * 0.35, 0.0),
        screen.left_top() + vec2(screen.width() * 0.12, screen.height()),
        screen.left_bottom(),
    ];
    p.add(Shape::convex_polygon(glare, Color32::from_white_alpha(4), Stroke::NONE));
}

fn draw_video(f: &Frame, touch: &mut TouchState, screen: Rect, video: &Video) {
    let p = f.painter;
    p.rect_filled(screen, 0.0, Color32::BLACK);
    let picture = letterbox(screen, video.size.x / video.size.y);
    let tint = if video.live { Color32::WHITE } else { Color32::from_gray(110) };
    p.image(video.texture, picture, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);

    let response = f.ui.interact(picture, Id::unique("touchscreen"), Sense::click_and_drag());
    let pointer = response.interact_pointer_pos().or(response.hover_pos());
    let down = response.is_pointer_button_down_on();
    let at = pointer.map(|pos| to_output(picture, video.size, pos));
    let send = |phase, (x, y): (u16, u16)| f.input.send(InputEvent::Touch(Touch { phase, x, y }));
    match (touch.down_at, down, at) {
        (None, true, Some(at)) => {
            send(TouchPhase::Down, at);
            touch.down_at = Some(at);
        }
        (Some(last), true, Some(at)) if last != at => {
            send(TouchPhase::Move, at);
            touch.down_at = Some(at);
        }
        (Some(last), false, _) => {
            send(TouchPhase::Up, at.unwrap_or(last));
            touch.down_at = None;
        }
        _ => {}
    }
    if response.hovered() {
        f.ui.ctx().set_cursor_icon(eframe::egui::CursorIcon::Crosshair);
    }
}

/// The dashboard's own screen, styled like the NAC: teal status bar, dark body.
fn draw_card(f: &Frame, screen: Rect, card: &StatusCard) {
    let clipped = f.painter.with_clip_rect(screen);
    let p = &clipped;
    let unit = screen.height() / 480.0; // one output pixel
    let bar = Rect::from_min_size(screen.min, vec2(screen.width(), 44.0 * unit));
    theme::vertical_gradient(p, screen, theme::NAC_SCREEN_TOP, theme::NAC_SCREEN_BOTTOM);
    theme::vertical_gradient(p, bar, theme::NAC_BAR_TOP, theme::NAC_BAR_BOTTOM);
    let now = chrono::Local::now().format("%H:%M").to_string();
    theme::digits(
        p,
        pos2(bar.right() - 16.0 * unit, bar.center().y),
        Align2::RIGHT_CENTER,
        &now,
        26.0 * unit,
        Color32::WHITE,
    );
    theme::text(
        p,
        pos2(bar.left() + 16.0 * unit, bar.center().y),
        Align2::LEFT_CENTER,
        "nactwin",
        24.0 * unit,
        Color32::WHITE,
    );

    let mut y = bar.bottom() + 70.0 * unit;
    theme::text(
        p,
        pos2(screen.center().x, y),
        Align2::CENTER_CENTER,
        &card.title,
        34.0 * unit,
        Color32::WHITE,
    );
    y += 58.0 * unit;

    if card.busy {
        draw_spinner(f, pos2(screen.center().x, y), 22.0 * unit);
        y += 56.0 * unit;
    }
    if let Some(progress) = card.progress {
        let track =
            Rect::from_center_size(pos2(screen.center().x, y), vec2(520.0 * unit, 8.0 * unit));
        p.rect_filled(track, 4.0 * unit, Color32::from_rgb(40, 46, 56));
        let mut done = track;
        done.set_width(track.width() * progress.clamp(0.0, 1.0));
        p.rect_filled(done, 4.0 * unit, theme::ACCENT);
        y += 40.0 * unit;
    }

    let left = screen.center().x - 260.0 * unit;
    for CardLine { text, mark } in &card.lines {
        let (icon_center, size) = (pos2(left + 12.0 * unit, y), 24.0 * unit);
        draw_mark(p, *mark, icon_center, size);
        let color = match mark {
            Mark::Done | Mark::Info => Color32::from_gray(225),
            Mark::Missing => theme::TEXT_MUTED,
            Mark::Error => Color32::from_rgb(255, 140, 120),
        };
        theme::text(p, pos2(left + 36.0 * unit, y), Align2::LEFT_CENTER, text, 21.0 * unit, color);
        y += 38.0 * unit;
    }
}

fn draw_mark(p: &eframe::egui::Painter, mark: Mark, center: eframe::egui::Pos2, size: f32) {
    let r = size / 2.0;
    match mark {
        Mark::Done => {
            p.circle_filled(center, r, theme::ACCENT_DARK);
            let points = vec![
                center + vec2(-0.45, 0.0) * r,
                center + vec2(-0.1, 0.35) * r,
                center + vec2(0.5, -0.35) * r,
            ];
            p.add(eframe::egui::epaint::PathShape::line(
                points,
                Stroke::new(r * 0.25, Color32::WHITE),
            ));
        }
        Mark::Missing => {
            p.circle_stroke(center, r * 0.85, Stroke::new(r * 0.15, theme::TEXT_MUTED));
        }
        Mark::Info => icons::draw(p, Icon::Plus, center, size * 0.6, theme::ACCENT),
        Mark::Error => {
            p.circle_filled(center, r, Color32::from_rgb(170, 50, 40));
            icons::draw(p, Icon::Minus, center, size * 0.7, Color32::WHITE);
        }
    }
}

fn draw_spinner(f: &Frame, center: eframe::egui::Pos2, radius: f32) {
    let start = (f.time as f32 * 300.0) % 360.0;
    theme::arc(
        f.painter,
        center,
        radius,
        0.0,
        360.0,
        Stroke::new(radius * 0.16, Color32::from_rgb(40, 46, 56)),
    );
    theme::arc(
        f.painter,
        center,
        radius,
        start,
        start + 100.0,
        Stroke::new(radius * 0.16, theme::ACCENT),
    );
    f.ui.ctx().request_repaint();
}
