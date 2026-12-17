//! Interaction for drawn controls: keys that report press and release, rotaries that turn with
//! the mouse wheel or by dragging.

use std::collections::{HashMap, HashSet};

use eframe::egui::{Event, Id, MouseWheelUnit, Rect, Sense, Ui};

use crate::events::{InputEvent, InputSender, Key, KeyAction, Rotary};

/// Mouse-wheel points per rotary step (wheels reporting in points, e.g. touchpads).
const POINTS_PER_STEP: f32 = 40.0;
/// Drag distance per rotary step, in screen points.
const DRAG_PER_STEP: f32 = 14.0;

/// How a key looks this frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyLook {
    pub held: bool,
    pub hovered: bool,
}

impl KeyLook {
    /// One of three values by how the key looks: held, hovered, at rest.
    pub fn pick<T>(self, held: T, hovered: T, rest: T) -> T {
        if self.held {
            held
        } else if self.hovered {
            hovered
        } else {
            rest
        }
    }
}

/// How a rotary looks this frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct RotaryLook {
    /// The total position in steps (e.g. for the ridges of a scroll wheel).
    pub position: i32,
    pub hovered: bool,
}

/// What the controls remember between frames.
#[derive(Debug, Default)]
pub struct ControlState {
    held: HashSet<Key>,
    /// Partial steps per rotary, from wheel and drag input.
    partial: HashMap<Rotary, f32>,
    /// Total steps per rotary, for drawing (e.g. the ridges of a scroll wheel).
    position: HashMap<Rotary, i32>,
}

impl ControlState {
    /// A key covering `rect`: reports `Press` when the pointer goes down on it and `Release` when
    /// it lets go.
    pub fn key(&mut self, ui: &Ui, rect: Rect, key: Key, input: &InputSender) -> KeyLook {
        let response = ui.interact(rect, Id::unique(("key", key)), Sense::click_and_drag());
        let down = response.is_pointer_button_down_on();
        let press = InputEvent::Key { key, action: KeyAction::Press };
        let release = InputEvent::Key { key, action: KeyAction::Release };
        if down && self.held.insert(key) {
            input.send(press);
        } else if !down && self.held.remove(&key) {
            input.send(release);
        } else if response.clicked() {
            // Pressed and released within one frame (a quick tap): never seen held.
            input.send(press);
            input.send(release);
        }
        if response.hovered() {
            ui.ctx().set_cursor_icon(eframe::egui::CursorIcon::PointingHand);
        }
        KeyLook { held: down, hovered: response.hovered() }
    }

    /// A rotary covering `rect`: the mouse wheel over it or a vertical drag turns it (up =
    /// positive). `drag_scale` is the size of one design unit in screen points, so dragging feels
    /// the same at every window size.
    pub fn rotary(
        &mut self,
        ui: &Ui,
        rect: Rect,
        rotary: Rotary,
        drag_scale: f32,
        input: &InputSender,
    ) -> RotaryLook {
        let response = ui.interact(rect, Id::unique(("rotary", rotary)), Sense::drag());
        let mut delta = 0.0;
        // Not `response.contains_pointer()`: a key on top (the knob's cap) must not block the wheel.
        let hovered = ui.rect_contains_pointer(rect);
        if hovered {
            ui.ctx().set_cursor_icon(eframe::egui::CursorIcon::ResizeVertical);
            ui.input(|i| {
                for event in &i.events {
                    if let Event::MouseWheel { unit, delta: d, .. } = event {
                        delta += match unit {
                            MouseWheelUnit::Point => d.y / POINTS_PER_STEP,
                            MouseWheelUnit::Line | MouseWheelUnit::Page => d.y,
                        };
                    }
                }
            });
        }
        if response.dragged() {
            delta -= response.drag_delta().y / (DRAG_PER_STEP * drag_scale.max(0.1));
        }
        let steps = self.turn(rotary, delta);
        if steps != 0 {
            input.send(InputEvent::Rotate { rotary, steps });
        }
        RotaryLook { position: self.position.get(&rotary).copied().unwrap_or(0), hovered }
    }

    /// Adds a (fractional) turn and returns the whole steps it completes.
    fn turn(&mut self, rotary: Rotary, delta: f32) -> i32 {
        let partial = self.partial.entry(rotary).or_default();
        *partial += delta;
        let steps = partial.trunc() as i32;
        *partial -= steps as f32;
        *self.position.entry(rotary).or_default() += steps;
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_look_picks_by_state() {
        let pick = |held, hovered| KeyLook { held, hovered }.pick("held", "hovered", "rest");
        assert_eq!(pick(true, true), "held");
        assert_eq!(pick(false, true), "hovered");
        assert_eq!(pick(false, false), "rest");
    }

    #[test]
    fn rotary_turns_keep_fractions() {
        let mut state = ControlState::default();
        assert_eq!(state.turn(Rotary::Volume, 0.75), 0);
        assert_eq!(state.turn(Rotary::Volume, 0.5), 1);
        assert_eq!(state.turn(Rotary::Volume, -2.5), -2);
        assert_eq!(state.turn(Rotary::Volume, 0.2), 0);
        assert_eq!(state.position[&Rotary::Volume], -1);
        assert_eq!(state.turn(Rotary::Mode, 3.0), 3);
    }
}
