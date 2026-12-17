//! The 7" touchscreen: the head unit's first output, dark while the unit is off or hasn't
//! switched it on. Pointer input on the picture becomes touch events in output pixels.

use eframe::egui::{Color32, Id, Rect, Sense, Shape, Stroke, pos2, vec2};

use super::{Frame, Video, letterbox, theme, to_output};
use crate::events::{InputEvent, Touch, TouchPhase};

/// The visible screen, in design units (800×480 at 0.675).
const SCREEN: (f32, f32, f32, f32) = (840.0, 490.0, 540.0, 324.0);

/// The finger currently on the screen, in output pixels.
#[derive(Debug, Default)]
pub struct TouchState {
    down_at: Option<(u16, u16)>,
}

pub(super) fn draw(f: &Frame, touch: &mut TouchState, video: Option<&Video>) {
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

    match video {
        Some(video) => draw_video(f, touch, screen, video),
        None => touch.down_at = None,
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
