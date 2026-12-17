//! The cockpit's controls: which part of the artwork is which control of the car, what lies
//! under the pointer, and the pointer's presses, drags and wheel turns as input events.
//!
//! All of it works in scene units. A press captures the control under it until the release (or
//! until the window loses focus), so a drag that leaves a key still releases that key, and a
//! press that starts on a physical control never becomes a touch on the screen.

use std::collections::HashMap;

use eframe::egui::{Pos2, Rect, Vec2};
use nac_atb::Button as RoofButton;

use super::art::{Artwork, Control, Item, Pose};
use super::fit::output_pixel;
use crate::events::{InputEvent, Key, KeyAction, PanelKey, Rotary, Touch, TouchPhase, WheelButton};

/// What a control with poses does in the car.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    Key(Key),
    /// One key at each end.
    Rocker {
        plus: Key,
        minus: Key,
    },
    Rotary(Rotary),
    /// Pushed in its middle, turned by its rim.
    Knob {
        push: Key,
        turn: Rotary,
    },
}

/// The artwork's controls with poses, by id. The right-hand rollers' ids are the artist's
/// placeholders; they are matched by position.
const BINDINGS: [(&str, Binding); 18] = [
    ("speed", rocker(WheelButton::CruisePlus, WheelButton::CruiseMinus)),
    ("pause", wheel_key(WheelButton::CruisePause)),
    ("mem", wheel_key(WheelButton::CruiseMemory)),
    ("distance", wheel_key(WheelButton::DriverAssist)),
    ("display", wheel_key(WheelButton::Display)),
    ("cruise", Binding::Rotary(Rotary::LimitCruise)),
    ("mode", Binding::Rotary(Rotary::Mode)),
    ("volume", rocker(WheelButton::VolumeUp, WheelButton::VolumeDown)),
    ("voice", wheel_key(WheelButton::Voice)),
    ("list", wheel_key(WheelButton::List)),
    ("source", wheel_key(WheelButton::Source)),
    ("phone", wheel_key(WheelButton::Call)),
    ("media", Binding::Rotary(Rotary::Volume)),
    ("menu", Binding::Rotary(Rotary::Scroll)),
    ("hu-start", Binding::Key(Key::Panel(PanelKey::StartStop))),
    ("hu-volume", Binding::Knob { push: Key::Panel(PanelKey::Power), turn: Rotary::VolumeKnob }),
    ("oh-sos", Binding::Key(Key::Roof(RoofButton::Sos))),
    ("oh-assistance", Binding::Key(Key::Roof(RoofButton::Assistance))),
];

const fn wheel_key(button: WheelButton) -> Binding {
    Binding::Key(Key::Wheel(button))
}

const fn rocker(plus: WheelButton, minus: WheelButton) -> Binding {
    Binding::Rocker { plus: Key::Wheel(plus), minus: Key::Wheel(minus) }
}

/// The panel keys drawn into the scene at rest, by the id of their hit box: the capacitive keys
/// printed on the console's face, and the hazard switch.
const KEYS: [(&str, PanelKey); 9] = [
    ("hu-front-defrost", PanelKey::DemistFront),
    ("hu-rear-defrost", PanelKey::DemistRear),
    ("hu-climate", PanelKey::Climate),
    ("hu-nav", PanelKey::Navigation),
    ("hu-audio", PanelKey::Media),
    ("hu-phone", PanelKey::Phone),
    ("hu-apps", PanelKey::Apps),
    ("hu-car", PanelKey::VehicleSettings),
    ("vent-hazard", PanelKey::Hazard),
];

/// A vertical drag this long turns a rotary one step, in scene units.
const DRAG_PER_STEP: f32 = 24.0;
/// The scene layer that covers the controls below it.
const LAPTOP: &str = "laptop";

/// What the pointer can act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Key(Key),
    Rotary(Rotary),
    Touchscreen,
}

/// The controls' places in the scene.
#[derive(Debug)]
pub struct Layout {
    /// What each control with poses is in the car, by index into `Artwork::controls`.
    bindings: Vec<Binding>,
    /// Controls with poses in the drawing, topmost first.
    posed: Vec<(&'static Control, Binding)>,
    pub keys: Vec<PanelKeyArea>,
    touchscreen: Rect,
    /// Covers everything else (the laptop over the steering wheel).
    cover: Rect,
}

/// A panel key without poses.
#[derive(Clone, Copy, Debug)]
pub struct PanelKeyArea {
    pub area: Rect,
    pub key: PanelKey,
}

impl PanelKeyArea {
    /// Capacitive keys answer a touch with a glow; the hazard switch is a physical one.
    pub fn is_capacitive(&self) -> bool {
        self.key != PanelKey::Hazard
    }
}

impl Layout {
    /// The controls of the drawing, with the roof panel's where the car has a telematics box.
    pub fn new(art: &'static Artwork, roof_panel: bool) -> Self {
        let bindings: Vec<Binding> = art.controls.iter().map(|c| binding(&c.id)).collect();
        let posed = art
            .drawing(roof_panel)
            .rev()
            .filter_map(|item| match item {
                Item::Control(index) => Some((&art.controls[*index], bindings[*index])),
                Item::Layer(_) => None,
            })
            .collect();
        let keys = KEYS
            .iter()
            .map(|&(id, key)| {
                let area = art.hit_box(id).unwrap_or_else(|| panic!("the artwork has no {id}"));
                PanelKeyArea { area, key }
            })
            .collect();
        let (touchscreen, cover) = (art.touchscreen, art.layer_bounds(LAPTOP));
        Layout { bindings, posed, keys, touchscreen, cover }
    }

    /// What the control at `index` in `Artwork::controls` is in the car.
    pub fn binding(&self, index: usize) -> Binding {
        self.bindings[index]
    }

    /// The control with poses at `p`: the topmost one it is on, else a roller it is beside.
    fn control_at(&self, p: Pos2) -> Option<(&'static Control, Binding)> {
        if self.cover.contains(p) {
            return None;
        }
        let on = self.posed.iter().find(|(control, _)| control.contains(p));
        on.or_else(|| self.posed.iter().find(|(control, _)| control.is_near(p))).copied()
    }

    /// What a press at `p` acts on.
    pub fn press_target(&self, p: Pos2) -> Option<Target> {
        if self.cover.contains(p) {
            return None;
        }
        if let Some((control, binding)) = self.control_at(p) {
            return Some(match binding {
                Binding::Key(key) => Target::Key(key),
                Binding::Rocker { plus, .. } if control.is_upper_end(p) => Target::Key(plus),
                Binding::Rocker { minus, .. } => Target::Key(minus),
                Binding::Rotary(rotary) => Target::Rotary(rotary),
                Binding::Knob { push, .. } if control.is_cap(p) => Target::Key(push),
                Binding::Knob { turn, .. } => Target::Rotary(turn),
            });
        }
        if let Some(key) = self.keys.iter().find(|k| k.area.contains(p)) {
            return Some(Target::Key(Key::Panel(key.key)));
        }
        self.touchscreen.contains(p).then_some(Target::Touchscreen)
    }

    /// The rotary the mouse wheel turns at `p`: a knob turns anywhere over it.
    pub fn rotary_at(&self, p: Pos2) -> Option<Rotary> {
        match self.control_at(p)?.1 {
            Binding::Rotary(rotary) | Binding::Knob { turn: rotary, .. } => Some(rotary),
            Binding::Key(_) | Binding::Rocker { .. } => None,
        }
    }
}

/// What the artwork's control `id` is in the car.
fn binding(id: &str) -> Binding {
    BINDINGS
        .iter()
        .find(|(bound, _)| *bound == id)
        .map(|&(_, binding)| binding)
        .unwrap_or_else(|| panic!("no control of the car for the artwork's {id}"))
}

/// The pointer, in scene units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pointer {
    Press(Pos2),
    Move(Pos2),
    Release,
    /// The mouse wheel at `at`, in steps (positive: up, clockwise).
    Wheel {
        at: Pos2,
        steps: f32,
    },
    /// The window lost the pointer's input: whatever is held is let go.
    Cancel,
}

/// What a press has taken hold of.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Capture {
    Key(Key),
    /// A rotary dragged; the pointer's height when last turned.
    Rotary {
        rotary: Rotary,
        y: f32,
    },
    /// A finger on the touchscreen, at this output pixel.
    Touch((u16, u16)),
}

/// What the controls remember between frames.
#[derive(Debug, Default)]
pub struct Controls {
    capture: Option<Capture>,
    rotaries: HashMap<Rotary, Turn>,
    /// The size of the touchscreen's picture while there is one: without it the screen takes
    /// no touches.
    touchscreen: Option<Vec2>,
}

/// A rotary's turning so far.
#[derive(Clone, Copy, Debug, Default)]
struct Turn {
    /// Wheel and drag input not yet worth a whole step.
    partial: f32,
    /// Whole steps since the start.
    position: i32,
}

impl Controls {
    /// Call every frame with the size of the touchscreen's picture, `None` while it is dark: a
    /// finger on the screen is lifted when the picture goes away.
    pub fn set_touchscreen(&mut self, picture: Option<Vec2>, out: &mut Vec<InputEvent>) {
        self.touchscreen = picture;
        if picture.is_none() && matches!(self.capture, Some(Capture::Touch(_))) {
            self.release(out);
        }
    }

    /// Takes in one pointer input.
    pub fn handle(&mut self, layout: &Layout, pointer: Pointer, out: &mut Vec<InputEvent>) {
        let touch = self.touchscreen;
        match pointer {
            Pointer::Press(p) => {
                self.release(out);
                self.capture = match layout.press_target(p) {
                    Some(Target::Key(key)) => {
                        out.push(InputEvent::Key { key, action: KeyAction::Press });
                        Some(Capture::Key(key))
                    }
                    Some(Target::Rotary(rotary)) => Some(Capture::Rotary { rotary, y: p.y }),
                    Some(Target::Touchscreen) => {
                        touch.and_then(|size| output_pixel(layout.touchscreen, size, p)).map(|at| {
                            out.push(touch_event(TouchPhase::Down, at));
                            Capture::Touch(at)
                        })
                    }
                    None => None,
                };
            }
            Pointer::Move(p) => match &mut self.capture {
                Some(Capture::Rotary { rotary, y }) => {
                    let delta = (*y - p.y) / DRAG_PER_STEP;
                    *y = p.y;
                    let rotary = *rotary;
                    self.turn(rotary, delta, out);
                }
                Some(Capture::Touch(last)) => {
                    let at = touch.and_then(|size| output_pixel(layout.touchscreen, size, p));
                    if let Some(at) = at.filter(|at| at != last) {
                        *last = at;
                        out.push(touch_event(TouchPhase::Move, at));
                    }
                }
                Some(Capture::Key(_)) | None => {}
            },
            Pointer::Release | Pointer::Cancel => self.release(out),
            Pointer::Wheel { at, steps } => {
                if let Some(rotary) = layout.rotary_at(at) {
                    self.turn(rotary, steps, out);
                }
            }
        }
    }

    fn release(&mut self, out: &mut Vec<InputEvent>) {
        match self.capture.take() {
            Some(Capture::Key(key)) => {
                out.push(InputEvent::Key { key, action: KeyAction::Release })
            }
            Some(Capture::Touch(at)) => out.push(touch_event(TouchPhase::Up, at)),
            Some(Capture::Rotary { .. }) | None => {}
        }
    }

    /// Adds a (fractional) turn and reports the whole steps it completes.
    fn turn(&mut self, rotary: Rotary, delta: f32, out: &mut Vec<InputEvent>) {
        let turn = self.rotaries.entry(rotary).or_default();
        turn.partial += delta;
        let steps = turn.partial.trunc() as i32;
        turn.partial -= steps as f32;
        turn.position += steps;
        if steps != 0 {
            out.push(InputEvent::Rotate { rotary, steps });
        }
    }

    pub fn is_held(&self, key: Key) -> bool {
        self.capture == Some(Capture::Key(key))
    }

    /// Whether a rotary is being dragged.
    pub fn is_dragging(&self) -> bool {
        matches!(self.capture, Some(Capture::Rotary { .. }))
    }

    /// How a control looks.
    pub fn pose(&self, binding: Binding) -> Pose {
        let position = |rotary| self.rotaries.get(&rotary).map_or(0, |t| t.position);
        match binding {
            Binding::Key(key) if self.is_held(key) => Pose::Pressed,
            Binding::Key(_) => Pose::Rest,
            Binding::Rocker { plus, .. } if self.is_held(plus) => Pose::Plus,
            Binding::Rocker { minus, .. } if self.is_held(minus) => Pose::Minus,
            Binding::Rocker { .. } => Pose::Rest,
            Binding::Rotary(rotary) => Pose::turned(false, position(rotary)),
            Binding::Knob { push, turn } => Pose::turned(self.is_held(push), position(turn)),
        }
    }
}

fn touch_event(phase: TouchPhase, (x, y): (u16, u16)) -> InputEvent {
    InputEvent::Touch(Touch { phase, x, y })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::art::{ControlKind, artwork};
    use eframe::egui::{pos2, vec2};

    /// A point of the steering-wheel kit, in the scene.
    fn wheel(x: f32, y: f32) -> Pos2 {
        pos2(0.98 * x - 40.0, 0.98 * y - 61.76)
    }

    const SCREEN: Option<Vec2> = Some(vec2(800.0, 480.0));

    fn run(controls: &mut Controls, pointers: &[Pointer], touch: Option<Vec2>) -> Vec<InputEvent> {
        let layout = Layout::new(artwork(), true);
        let mut out = Vec::new();
        controls.set_touchscreen(touch, &mut out);
        for &pointer in pointers {
            controls.handle(&layout, pointer, &mut out);
        }
        out
    }

    fn key(key: Key, action: KeyAction) -> InputEvent {
        InputEvent::Key { key, action }
    }

    #[test]
    fn every_control_of_the_artwork_is_bound() {
        let layout = Layout::new(artwork(), true);
        assert_eq!(layout.posed.len(), artwork().controls.len());
        // Each binding fits its control's kind.
        for (control, binding) in &layout.posed {
            let fits = match binding {
                Binding::Key(_) => control.kind == ControlKind::Button,
                Binding::Rocker { .. } => matches!(control.kind, ControlKind::Rocker { .. }),
                Binding::Rotary(_) => control.kind == ControlKind::Roller,
                Binding::Knob { .. } => control.kind == ControlKind::Knob,
            };
            assert!(fits, "{}: {binding:?} on a {:?}", control.id, control.kind);
        }
        assert_eq!(layout.keys.len(), KEYS.len());
    }

    #[test]
    fn presses_find_their_controls() {
        let layout = Layout::new(artwork(), true);
        let at = |p| layout.press_target(p);
        let panel = |k| Some(Target::Key(Key::Panel(k)));
        let wheel_key = |b| Some(Target::Key(Key::Wheel(b)));
        assert_eq!(at(pos2(1082.0, 1146.0)), panel(PanelKey::StartStop));
        assert_eq!(at(pos2(2555.0, 999.0)), panel(PanelKey::Power), "the knob's middle");
        assert_eq!(at(pos2(2555.0 + 75.0, 999.0)), Some(Target::Rotary(Rotary::VolumeKnob)));
        assert_eq!(at(pos2(1265.0, 1095.0)), panel(PanelKey::Navigation));
        assert_eq!(at(pos2(1852.0, 785.0)), panel(PanelKey::Hazard));
        assert_eq!(at(pos2(1816.0, 1164.0)), Some(Target::Touchscreen));
        assert_eq!(at(wheel(354.0, 498.0)), wheel_key(WheelButton::CruisePause));
        assert_eq!(at(wheel(850.0, 807.0)), wheel_key(WheelButton::Call));
        // The rocker's one outline: plus above its split, minus below.
        assert_eq!(at(wheel(305.0, 520.0)), wheel_key(WheelButton::CruisePlus));
        assert_eq!(at(wheel(250.0, 600.0)), wheel_key(WheelButton::CruiseMinus));
        assert_eq!(at(wheel(895.0, 520.0)), wheel_key(WheelButton::VolumeUp));
        assert_eq!(at(wheel(348.0, 747.0)), Some(Target::Rotary(Rotary::Mode)));
        assert_eq!(at(wheel(600.0, 650.0)), None, "the airbag cover");
        assert_eq!(at(pos2(486.0, 1126.0)), None, "the laptop");
        assert_eq!(layout.rotary_at(wheel(875.0, 562.0)), Some(Rotary::Volume));
        assert_eq!(layout.rotary_at(wheel(852.0, 747.0)), Some(Rotary::Scroll));
        assert_eq!(layout.rotary_at(pos2(2555.0, 999.0)), Some(Rotary::VolumeKnob));
        assert_eq!(layout.rotary_at(wheel(354.0, 498.0)), None);
    }

    #[test]
    fn a_press_holds_its_key_until_released() {
        let mut controls = Controls::default();
        let start = Key::Panel(PanelKey::StartStop);
        let got = run(&mut controls, &[Pointer::Press(pos2(1082.0, 1146.0))], None);
        assert_eq!(got, [key(start, KeyAction::Press)]);
        assert!(controls.is_held(start));
        // Moving off the button keeps it held; moving over the screen is no touch.
        let got = run(&mut controls, &[Pointer::Move(pos2(1816.0, 1164.0))], SCREEN);
        assert!(got.is_empty());
        let got = run(&mut controls, &[Pointer::Release], SCREEN);
        assert_eq!(got, [key(start, KeyAction::Release)]);
        assert!(!controls.is_held(start));
        // Losing focus lets go too.
        let call = Key::Wheel(WheelButton::Call);
        let got = run(&mut controls, &[Pointer::Press(wheel(850.0, 807.0)), Pointer::Cancel], None);
        assert_eq!(got, [key(call, KeyAction::Press), key(call, KeyAction::Release)]);
    }

    #[test]
    fn touches_follow_the_finger_in_output_pixels() {
        let mut controls = Controls::default();
        let touch = |phase, x, y| InputEvent::Touch(Touch { phase, x, y });
        let pointers = [
            Pointer::Press(pos2(1816.0, 1164.0)),
            Pointer::Move(pos2(1816.4, 1164.0)),
            Pointer::Move(pos2(1826.0, 1164.0)),
            Pointer::Move(pos2(3000.0, 1164.0)),
            Pointer::Release,
        ];
        let got = run(&mut controls, &pointers, SCREEN);
        assert_eq!(
            got,
            [
                touch(TouchPhase::Down, 400, 240),
                touch(TouchPhase::Move, 410, 240),
                touch(TouchPhase::Up, 410, 240),
            ]
        );
        // A dark screen takes no touches.
        assert!(run(&mut controls, &pointers, None).is_empty());
        // The picture going away lifts the finger.
        run(&mut controls, &pointers[..1], SCREEN);
        let got = run(&mut controls, &[], None);
        assert_eq!(got, [touch(TouchPhase::Up, 400, 240)]);
        assert!(run(&mut controls, &[Pointer::Release], None).is_empty());
    }

    #[test]
    fn rollers_take_presses_beside_them_only_where_nothing_else_does() {
        let layout = Layout::new(artwork(), true);
        let roller = |rotary| Some(Target::Rotary(rotary));
        let (mut beside_roller, mut on_others) = (0, 0);
        for (cx, cy) in [(325.0, 562.0), (348.0, 747.0), (875.0, 562.0), (852.0, 747.0)] {
            for dx in -40..=40 {
                for dy in -40..=40 {
                    let p = wheel(cx + dx as f32, cy + dy as f32);
                    let on = layout.posed.iter().find(|(c, _)| c.contains(p));
                    let near = layout.posed.iter().find(|(c, _)| c.is_near(p));
                    match (on, near) {
                        (Some((control, _)), _) if control.kind != ControlKind::Roller => {
                            on_others += 1;
                            let target = layout.press_target(p);
                            assert!(!matches!(target, Some(Target::Rotary(_))), "{p:?}");
                        }
                        (None, Some((_, Binding::Rotary(rotary)))) => {
                            beside_roller += 1;
                            assert_eq!(layout.press_target(p), roller(*rotary), "{p:?}");
                        }
                        _ => {}
                    }
                }
            }
        }
        assert!(beside_roller > 0 && on_others > 0, "{beside_roller} {on_others}");
    }

    #[test]
    fn rotaries_turn_by_wheel_and_drag_and_advance_their_ridges() {
        let mut controls = Controls::default();
        let roller = wheel(348.0, 747.0);
        let got = run(&mut controls, &[Pointer::Wheel { at: roller, steps: 0.75 }], None);
        assert!(got.is_empty(), "less than a step");
        let got = run(&mut controls, &[Pointer::Wheel { at: roller, steps: 0.5 }], None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Mode, steps: 1 }]);
        assert_eq!(controls.pose(Binding::Rotary(Rotary::Mode)), Pose::turned(false, 1));

        // Dragging the knob's rim down turns it back; pushing it shows while it turns.
        let rim = pos2(2555.0 + 75.0, 999.0);
        let pointers = [Pointer::Press(rim), Pointer::Move(rim + vec2(0.0, 2.0 * DRAG_PER_STEP))];
        let got = run(&mut controls, &pointers, None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: -2 }]);
        assert!(controls.is_dragging());
        let knob = Binding::Knob { push: Key::Panel(PanelKey::Power), turn: Rotary::VolumeKnob };
        run(&mut controls, &[Pointer::Release, Pointer::Press(pos2(2555.0, 999.0))], None);
        assert_eq!(controls.pose(knob), Pose::Turned { pushed: true, phase: 6 });
        let got =
            run(&mut controls, &[Pointer::Wheel { at: pos2(2555.0, 999.0), steps: 1.0 }], None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: 1 }]);
    }

    #[test]
    fn the_roof_buttons_press_while_the_panel_is_shown() {
        let layout = Layout::new(artwork(), true);
        let sos = pos2(1772.0, 36.0);
        let assistance = pos2(1878.0, 36.0);
        assert_eq!(layout.press_target(sos), Some(Target::Key(Key::Roof(RoofButton::Sos))));
        let assist = Some(Target::Key(Key::Roof(RoofButton::Assistance)));
        assert_eq!(layout.press_target(assistance), assist);
        assert_eq!(layout.press_target(pos2(1825.0, 36.0)), None, "between the buttons");
        let without = Layout::new(artwork(), false);
        assert_eq!(without.press_target(sos), None);
        assert_eq!(without.press_target(assistance), None);

        let mut controls = Controls::default();
        let roof = Key::Roof(RoofButton::Sos);
        let got = run(&mut controls, &[Pointer::Press(sos)], None);
        assert_eq!(got, [key(roof, KeyAction::Press)]);
        assert_eq!(controls.pose(binding("oh-sos")), Pose::Pressed);
        run(&mut controls, &[Pointer::Release], None);
        assert_eq!(controls.pose(binding("oh-sos")), Pose::Rest);
    }

    #[test]
    fn rockers_tilt_to_the_end_held() {
        let mut controls = Controls::default();
        let speed = binding("speed");
        assert_eq!(controls.pose(speed), Pose::Rest);
        run(&mut controls, &[Pointer::Press(wheel(250.0, 600.0))], None);
        assert_eq!(controls.pose(speed), Pose::Minus);
        run(&mut controls, &[Pointer::Release, Pointer::Press(wheel(305.0, 520.0))], None);
        assert_eq!(controls.pose(speed), Pose::Plus);
        assert_eq!(controls.pose(binding("pause")), Pose::Rest);
    }
}
