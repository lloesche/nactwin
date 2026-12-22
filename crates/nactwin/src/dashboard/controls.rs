//! The cockpit's controls: which part of the artwork is which control of the car, what lies
//! under the pointer, and the pointer's presses, drags and wheel turns as input events.
//!
//! All of it works in scene units. A press captures the control under it until the release (or
//! until the window loses focus), so a drag that leaves a key still releases that key, and a
//! press that starts on a physical control never becomes a touch on the screen.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::{Pos2, Rect, Vec2};
use nac_atb::Button as RoofButton;

use super::art::{Artwork, Control, End, Item, Pose};
use super::fit::output_pixel;
use crate::events::{
    InputEvent, Key, KeyAction, KeyFobButton, LimitCruise, PanelKey, Rotary, Touch, TouchPhase,
    WheelButton,
};

/// What a control with poses does in the car.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    Key(Key),
    /// Two keys sharing one control (rocker upper/lower end, or two-button overlay).
    Pair {
        first: Key,
        second: Key,
    },
    /// A steering-wheel thumbwheel that pushes inward and turns or latches `axis`.
    Roller {
        push: Key,
        axis: WheelTarget,
    },
    /// Pushed in its middle, turned by its rim.
    Knob {
        push: Key,
        turn: Rotary,
    },
}

impl Binding {
    pub(super) fn on_wheel(self) -> bool {
        matches!(
            self,
            Self::Key(Key::Wheel(_))
                | Self::Pair { first: Key::Wheel(_), .. }
                | Self::Roller { .. }
        )
    }
}

/// The artwork's controls with poses, by id. The right-hand rollers' ids are the artist's
/// placeholders; they are matched by position.
const BINDINGS: [(&str, Binding); 19] = [
    ("speed", rocker(WheelButton::CruisePlus, WheelButton::CruiseMinus)),
    ("pause", wheel_key(WheelButton::CruisePause)),
    ("mem", wheel_key(WheelButton::CruiseMemory)),
    ("distance", wheel_key(WheelButton::DriverAssist)),
    ("display", wheel_key(WheelButton::Display)),
    ("cruise", roller(WheelButton::LimitCruisePush, WheelTarget::LimitCruise)),
    ("mode", roller(WheelButton::ModeOk, WheelTarget::Rotary(Rotary::Mode))),
    ("volume", rocker(WheelButton::VolumeUp, WheelButton::VolumeDown)),
    ("voice", wheel_key(WheelButton::Voice)),
    ("list", wheel_key(WheelButton::List)),
    ("source", wheel_key(WheelButton::Source)),
    ("phone", wheel_key(WheelButton::Call)),
    ("media", roller(WheelButton::AudioOk, WheelTarget::Rotary(Rotary::Audio))),
    ("menu", roller(WheelButton::MenuOk, WheelTarget::Rotary(Rotary::Menu))),
    ("hu-start", Binding::Key(Key::Panel(PanelKey::StartStop))),
    ("hu-volume", Binding::Knob { push: Key::Panel(PanelKey::Power), turn: Rotary::VolumeKnob }),
    (
        "key-fob",
        Binding::Pair {
            first: Key::KeyFob(KeyFobButton::Lock),
            second: Key::KeyFob(KeyFobButton::Unlock),
        },
    ),
    ("oh-sos", Binding::Key(Key::Roof(RoofButton::Sos))),
    ("oh-assistance", Binding::Key(Key::Roof(RoofButton::Assistance))),
];

const fn wheel_key(button: WheelButton) -> Binding {
    Binding::Key(Key::Wheel(button))
}

const fn rocker(plus: WheelButton, minus: WheelButton) -> Binding {
    Binding::Pair { first: Key::Wheel(plus), second: Key::Wheel(minus) }
}

const fn roller(push: WheelButton, axis: WheelTarget) -> Binding {
    Binding::Roller { push: Key::Wheel(push), axis }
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

/// Vertical pointer travel in scene units before a press on a steering-wheel roller becomes a
/// drag-turn instead of a push click.
pub const DRAG_THRESHOLD: f32 = 8.0;
/// A vertical drag this long turns a rotary one step, in scene units.
const DRAG_PER_STEP: f32 = 24.0;
/// Maximum whole rotary steps extracted from one input event (prevents pathological float deltas
/// from generating unbounded VUC frames).
const MAX_STEPS_PER_EVENT: i32 = 1024;
/// Wheel-kit pose phase offset per detent of the 3-position LIMIT / 0 / CRUISE switch (out of
/// `art::PHASES` = 8): `LIMIT` = phase 2 (up), `0` = phase 0 (centre), `CRUISE` = phase 6
/// (`-2 mod 8`, down).
const LATCH_POSE_STEP: i32 = 2;
/// How long a clicked roller is drawn as pushed.
const PUSH_SHOWN: Duration = Duration::from_millis(150);
/// The scene layer that covers the controls below it.
const LAPTOP: &str = "laptop";

/// What turning a steering-wheel roller or the dashboard volume knob drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelTarget {
    Rotary(Rotary),
    LimitCruise,
}

/// What the pointer can act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Key(Key),
    /// A steering-wheel roller (`push: Some(_)`, click inside the roller without dragging or
    /// scrolling pushes on release, vertical drag turns or latches `axis`) or the dashboard volume
    /// knob's outer rim (`push: None`, drags immediately).
    Wheel {
        axis: WheelTarget,
        push: Option<Key>,
    },
    Touchscreen,
}

/// The controls' places in the scene.
#[derive(Debug)]
pub struct Layout {
    pub(super) steering: super::steering::Steering,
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
        Layout {
            steering: super::steering::Steering::new(art),
            bindings,
            posed,
            keys,
            touchscreen,
            cover,
        }
    }

    /// The laptop hides part of the wheel while the lid is up.
    pub(super) fn covered(&self, p: Pos2) -> bool {
        self.cover.contains(p)
    }

    pub(super) fn project_laptop(&mut self, art: &Artwork, fold: &super::laptop::Fold) {
        self.cover.min.y = fold.project(art.layer_bounds(LAPTOP).min.y);
    }

    /// What the control at `index` in `Artwork::controls` is in the car.
    pub fn binding(&self, index: usize) -> Binding {
        self.bindings[index]
    }

    /// The control with poses at `p`: the topmost one it is on, else a roller it is beside.
    fn control_at(&self, p: Pos2) -> Option<(&'static Control, Binding, Pos2)> {
        if self.covered(p) {
            return None;
        }
        let wheel = self.steering.local(p);
        let mut controls = self.posed.iter().map(|&(control, binding)| {
            (control, binding, if binding.on_wheel() { wheel } else { p })
        });
        controls
            .clone()
            .find(|(c, _, at)| c.contains(*at))
            .or_else(|| controls.find(|(c, _, at)| c.is_near(*at)))
    }

    /// What a press at `p` acts on.
    pub fn press_target(&self, p: Pos2) -> Option<Target> {
        if self.covered(p) {
            return None;
        }
        if let Some((control, binding, p)) = self.control_at(p) {
            return match binding {
                Binding::Key(key) => Some(Target::Key(key)),
                Binding::Pair { first, second } => {
                    let key = match control.two_way_end(p)? {
                        End::First => first,
                        End::Second => second,
                    };
                    Some(Target::Key(key))
                }
                Binding::Roller { push, axis } => Some(Target::Wheel { axis, push: Some(push) }),
                Binding::Knob { push, .. } if control.is_cap(p) => Some(Target::Key(push)),
                Binding::Knob { turn, .. } => {
                    Some(Target::Wheel { axis: WheelTarget::Rotary(turn), push: None })
                }
            };
        }
        if let Some(key) = self.keys.iter().find(|k| k.area.contains(p)) {
            return Some(Target::Key(Key::Panel(key.key)));
        }
        self.touchscreen.contains(p).then_some(Target::Touchscreen)
    }

    /// What the mouse wheel turns at `p`: a steering-wheel roller, the LIMIT / 0 / CRUISE
    /// selector, or the dashboard knob (anywhere over it).
    pub fn wheel_target_at(&self, p: Pos2) -> Option<WheelTarget> {
        match self.control_at(p)?.1 {
            Binding::Roller { axis, .. } => Some(axis),
            Binding::Knob { turn, .. } => Some(WheelTarget::Rotary(turn)),
            Binding::Key(_) | Binding::Pair { .. } => None,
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
    /// Primary mouse button released at this scene point (`None` when released outside the cockpit
    /// or over an overlay covering it).
    Release(Option<Pos2>),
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
    /// Steering-wheel roller held down and not yet dragged vertically or scrolled. `drag_origin`
    /// is the press point while a vertical drag can still begin (cleared once the pointer leaves
    /// sideways).
    RollerPush {
        axis: WheelTarget,
        push: Key,
        drag_origin: Option<Pos2>,
    },
    /// Dragging vertically to turn a roller or the dashboard knob's rim; `y` is the last drag
    /// coordinate.
    WheelDrag {
        axis: WheelTarget,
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
    limit_cruise: LatchState,
    /// The roller drawn as pushed after a click, which is one only on release, and until when.
    pushed: Option<(Key, Option<Instant>)>,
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

/// State of the 3-position latching LIMIT / 0 / CRUISE switch.
#[derive(Clone, Copy, Debug, Default)]
struct LatchState {
    position: LimitCruise,
    /// Wheel and drag input not yet worth a whole detent.
    partial: f32,
}

impl Controls {
    /// Call every frame with the size of the touchscreen's picture, `None` while it is dark: a
    /// finger on the screen is lifted when the picture goes away.
    pub fn set_touchscreen(&mut self, picture: Option<Vec2>, out: &mut Vec<InputEvent>) {
        self.touchscreen = picture;
        if picture.is_none() && matches!(self.capture, Some(Capture::Touch(_))) {
            self.cancel_capture(out);
        }
    }

    /// Lets a clicked roller come up again. Call every frame after the input; returns when to call
    /// next.
    pub fn settle(&mut self, now: Instant) -> Option<Duration> {
        let (_, until) = self.pushed.as_mut()?;
        let left = until.get_or_insert(now + PUSH_SHOWN).saturating_duration_since(now);
        if left.is_zero() {
            self.pushed = None;
            return None;
        }
        Some(left)
    }

    /// Whether a foreground control owns the current press.
    pub fn has_capture(&self) -> bool {
        self.capture.is_some()
    }

    /// Takes in one pointer input.
    pub fn handle(&mut self, layout: &Layout, pointer: Pointer, out: &mut Vec<InputEvent>) {
        let touch = self.touchscreen;
        match pointer {
            Pointer::Press(p) => {
                self.cancel_capture(out);
                if !is_finite(p) {
                    return;
                }
                self.capture = match layout.press_target(p) {
                    Some(Target::Key(key)) => {
                        out.push(InputEvent::Key { key, action: KeyAction::Press });
                        Some(Capture::Key(key))
                    }
                    Some(Target::Wheel { axis, push: Some(push) }) => {
                        Some(Capture::RollerPush { axis, push, drag_origin: Some(p) })
                    }
                    Some(Target::Wheel { axis, push: None }) => {
                        Some(Capture::WheelDrag { axis, y: p.y })
                    }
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
                Some(Capture::RollerPush { axis, drag_origin, .. }) => {
                    if !is_finite(p) {
                        return;
                    }
                    let axis = *axis;
                    let over_axis = layout.wheel_target_at(p) == Some(axis);
                    if let Some(origin) = *drag_origin {
                        let delta_x = (p.x - origin.x).abs();
                        let delta_y = (p.y - origin.y).abs();
                        if delta_y >= DRAG_THRESHOLD && delta_y >= delta_x {
                            let delta = (origin.y - p.y) / DRAG_PER_STEP;
                            self.capture = Some(Capture::WheelDrag { axis, y: p.y });
                            self.step_axis(axis, delta, out);
                        } else if !over_axis && delta_x > delta_y {
                            *drag_origin = None;
                        }
                    }
                }
                Some(Capture::WheelDrag { axis, y }) => {
                    if !is_finite(p) {
                        return;
                    }
                    let delta = (*y - p.y) / DRAG_PER_STEP;
                    *y = p.y;
                    let axis = *axis;
                    self.step_axis(axis, delta, out);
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
            Pointer::Release(at) => {
                if let Some(Capture::RollerPush { axis, push, .. }) = self.capture
                    && at.is_some_and(|p| is_finite(p) && layout.wheel_target_at(p) == Some(axis))
                {
                    self.capture = None;
                    self.pushed = Some((push, None));
                    out.push(InputEvent::Key { key: push, action: KeyAction::Press });
                    out.push(InputEvent::Key { key: push, action: KeyAction::Release });
                } else {
                    self.cancel_capture(out);
                }
            }
            Pointer::Cancel => self.cancel_capture(out),
            Pointer::Wheel { at, steps } => {
                if is_finite(at)
                    && let Some(axis) = layout.wheel_target_at(at)
                {
                    if steps.is_finite()
                        && steps != 0.0
                        && matches!(self.capture, Some(Capture::RollerPush { axis: a, .. }) if a == axis)
                    {
                        self.capture = None;
                    }
                    self.step_axis(axis, steps, out);
                }
            }
        }
    }

    /// Ends any active capture without committing a pending roller push, while still releasing
    /// any already-pressed key or finger.
    fn cancel_capture(&mut self, out: &mut Vec<InputEvent>) {
        match self.capture.take() {
            Some(Capture::Key(key)) => {
                out.push(InputEvent::Key { key, action: KeyAction::Release });
            }
            Some(Capture::Touch(at)) => out.push(touch_event(TouchPhase::Up, at)),
            Some(Capture::RollerPush { .. } | Capture::WheelDrag { .. }) | None => {}
        }
    }

    fn step_axis(&mut self, axis: WheelTarget, delta: f32, out: &mut Vec<InputEvent>) {
        self.pushed = None;
        match axis {
            WheelTarget::Rotary(rotary) => self.turn(rotary, delta, out),
            WheelTarget::LimitCruise => self.step_latch(delta, out),
        }
    }

    /// Adds a (fractional) turn and reports the whole steps it completes.
    fn turn(&mut self, rotary: Rotary, delta: f32, out: &mut Vec<InputEvent>) {
        let turn = self.rotaries.entry(rotary).or_default();
        let steps = take_steps(&mut turn.partial, delta);
        turn.position = turn.position.wrapping_add(steps);
        if steps != 0 {
            out.push(InputEvent::Rotate { rotary, steps });
        }
    }

    /// Steps the 3-position latching LIMIT / 0 / CRUISE switch, clamping at both ends so pushing
    /// past an end stop emits nothing and leaves no sticky remainder against reversing.
    fn step_latch(&mut self, delta: f32, out: &mut Vec<InputEvent>) {
        let latch = &mut self.limit_cruise;
        let steps = take_steps(&mut latch.partial, delta);
        if steps != 0 {
            let next = latch.position.step(steps);
            if next != latch.position {
                latch.position = next;
                out.push(InputEvent::LimitCruise(next));
            }
        }
        let pushed_past_stop = (latch.position == LimitCruise::Limit && latch.partial > 0.0)
            || (latch.position == LimitCruise::Cruise && latch.partial < 0.0);
        if pushed_past_stop {
            latch.partial = 0.0;
        }
    }

    pub fn is_held(&self, key: Key) -> bool {
        self.capture == Some(Capture::Key(key))
    }

    fn is_roller_pushed(&self, key: Key) -> bool {
        self.pushed.is_some_and(|(pushed, _)| pushed == key)
    }

    /// Whether a rotary or steering-wheel roller is being dragged.
    pub fn is_dragging(&self) -> bool {
        matches!(self.capture, Some(Capture::WheelDrag { .. }))
    }

    /// Cumulative signed rotary steps turned since start (preserved across presses).
    pub fn rotary_position(&self, rotary: Rotary) -> i32 {
        self.rotaries.get(&rotary).map_or(0, |t| t.position)
    }

    fn axis_position(&self, axis: WheelTarget) -> i32 {
        match axis {
            WheelTarget::Rotary(rotary) => self.rotary_position(rotary),
            WheelTarget::LimitCruise => match self.limit_cruise.position {
                LimitCruise::Limit => LATCH_POSE_STEP,
                LimitCruise::Off => 0,
                LimitCruise::Cruise => -LATCH_POSE_STEP,
            },
        }
    }

    /// How a control looks.
    pub fn pose(&self, binding: Binding) -> Pose {
        match binding {
            Binding::Key(key) if self.is_held(key) => Pose::Pressed,
            Binding::Key(_) => Pose::Rest,
            Binding::Pair { first, .. } if self.is_held(first) => Pose::First,
            Binding::Pair { second, .. } if self.is_held(second) => Pose::Second,
            Binding::Pair { .. } => Pose::Rest,
            Binding::Roller { push, axis } => {
                Pose::turned(self.is_roller_pushed(push), self.axis_position(axis))
            }
            Binding::Knob { push, turn } => {
                Pose::turned(self.is_held(push), self.axis_position(WheelTarget::Rotary(turn)))
            }
        }
    }
}

/// Accumulates a fractional turn `delta` into `partial` and extracts completed whole steps,
/// ignoring non-finite input and capping pathological bursts so downstream frame builders stay
/// bounded.
fn take_steps(partial: &mut f32, delta: f32) -> i32 {
    if !delta.is_finite() {
        return 0;
    }
    let total = *partial + delta;
    if !total.is_finite() {
        return 0;
    }
    *partial = total.fract();
    let max = MAX_STEPS_PER_EVENT as f32;
    total.trunc().clamp(-max, max) as i32
}

fn is_finite(p: Pos2) -> bool {
    p.x.is_finite() && p.y.is_finite()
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

    #[test]
    fn turned_rockers_and_rollers_answer_at_their_drawn_positions() {
        let mut layout = Layout::new(artwork(), true);
        layout.steering.advance(-90., true, 1.);
        let turned = |p: Pos2| pos2(548. - (p.y - 538.), 538. + (p.x - 548.));
        let plus = wheel(305., 520.);
        let button = Some(Target::Key(Key::Wheel(WheelButton::CruisePlus)));
        assert_eq!(layout.press_target(turned(plus)), button);
        assert_ne!(layout.press_target(plus), button);
        assert_eq!(
            layout.wheel_target_at(turned(wheel(348., 747.))),
            Some(WheelTarget::Rotary(Rotary::Mode))
        );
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
                Binding::Pair { .. } => control.kind == ControlKind::TwoWay,
                Binding::Roller { .. } => control.kind == ControlKind::Roller,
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
        assert_eq!(
            at(pos2(2555.0 + 75.0, 999.0)),
            Some(Target::Wheel { axis: WheelTarget::Rotary(Rotary::VolumeKnob), push: None })
        );
        assert_eq!(at(pos2(1265.0, 1095.0)), panel(PanelKey::Navigation));
        assert_eq!(at(pos2(1852.0, 785.0)), panel(PanelKey::Hazard));
        assert_eq!(at(pos2(1816.0, 1164.0)), Some(Target::Touchscreen));
        assert_eq!(at(wheel(354.0, 498.0)), wheel_key(WheelButton::CruisePause));
        assert_eq!(at(wheel(850.0, 807.0)), wheel_key(WheelButton::Call));
        // The rocker's one outline: plus above its split, minus below.
        assert_eq!(at(wheel(305.0, 520.0)), wheel_key(WheelButton::CruisePlus));
        assert_eq!(at(wheel(250.0, 600.0)), wheel_key(WheelButton::CruiseMinus));
        assert_eq!(at(wheel(895.0, 520.0)), wheel_key(WheelButton::VolumeUp));
        assert_eq!(
            at(wheel(348.0, 747.0)),
            Some(Target::Wheel {
                axis: WheelTarget::Rotary(Rotary::Mode),
                push: Some(Key::Wheel(WheelButton::ModeOk)),
            })
        );
        assert_eq!(
            at(wheel(325.0, 562.0)),
            Some(Target::Wheel {
                axis: WheelTarget::LimitCruise,
                push: Some(Key::Wheel(WheelButton::LimitCruisePush)),
            })
        );
        assert_eq!(at(wheel(600.0, 650.0)), None, "the airbag cover");
        assert_eq!(at(pos2(486.0, 1126.0)), None, "the laptop");
        assert_eq!(
            layout.wheel_target_at(wheel(875.0, 562.0)),
            Some(WheelTarget::Rotary(Rotary::Audio))
        );
        assert_eq!(
            layout.wheel_target_at(wheel(852.0, 747.0)),
            Some(WheelTarget::Rotary(Rotary::Menu))
        );
        assert_eq!(layout.wheel_target_at(wheel(325.0, 562.0)), Some(WheelTarget::LimitCruise));
        assert_eq!(
            layout.wheel_target_at(pos2(2555.0, 999.0)),
            Some(WheelTarget::Rotary(Rotary::VolumeKnob))
        );
        assert_eq!(layout.wheel_target_at(wheel(354.0, 498.0)), None);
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
        let got = run(&mut controls, &[Pointer::Release(None)], SCREEN);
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
            Pointer::Release(None),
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
        assert!(run(&mut controls, &[Pointer::Release(None)], None).is_empty());
    }

    #[test]
    fn rollers_take_presses_beside_them_only_where_nothing_else_does() {
        let layout = Layout::new(artwork(), true);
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
                            assert!(!matches!(target, Some(Target::Wheel { .. })), "{p:?}");
                        }
                        (None, Some((_, Binding::Roller { push, axis }))) => {
                            beside_roller += 1;
                            assert_eq!(
                                layout.press_target(p),
                                Some(Target::Wheel { axis: *axis, push: Some(*push) }),
                                "{p:?}"
                            );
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
        let mode_binding = binding("mode");
        let got = run(&mut controls, &[Pointer::Wheel { at: roller, steps: 0.75 }], None);
        assert!(got.is_empty(), "less than a step");
        let got = run(&mut controls, &[Pointer::Wheel { at: roller, steps: 0.5 }], None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Mode, steps: 1 }]);
        assert_eq!(controls.pose(mode_binding), Pose::turned(false, 1));

        // Dragging the knob's rim down turns it back; pushing it shows while it turns.
        let rim = pos2(2555.0 + 75.0, 999.0);
        let pointers = [Pointer::Press(rim), Pointer::Move(rim + vec2(0.0, 2.0 * DRAG_PER_STEP))];
        let got = run(&mut controls, &pointers, None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: -2 }]);
        assert!(controls.is_dragging());
        let knob = Binding::Knob { push: Key::Panel(PanelKey::Power), turn: Rotary::VolumeKnob };
        run(&mut controls, &[Pointer::Release(None), Pointer::Press(pos2(2555.0, 999.0))], None);
        assert_eq!(controls.pose(knob), Pose::Turned { pushed: true, phase: 6 });
        let got =
            run(&mut controls, &[Pointer::Wheel { at: pos2(2555.0, 999.0), steps: 1.0 }], None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: 1 }]);
    }

    #[test]
    fn a_roller_is_pushed_on_release_unless_it_was_turned_or_left() {
        let mut controls = Controls::default();
        let audio_pos = wheel(875.0, 562.0);
        let mode_pos = wheel(348.0, 747.0);
        let audio_binding = binding("media");
        let audio_ok = Key::Wheel(WheelButton::AudioOk);

        // Press and small jitter under DRAG_THRESHOLD neither shows nor sends a push before the release.
        assert!(run(&mut controls, &[Pointer::Press(audio_pos)], None).is_empty());
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 0 });
        assert!(!controls.is_dragging());
        let jitter = audio_pos + vec2(0.0, DRAG_THRESHOLD - 1.0);
        assert!(run(&mut controls, &[Pointer::Move(jitter)], None).is_empty());
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 0 });
        // Zero and non-finite wheel deltas do not cancel a pending push.
        assert!(
            run(
                &mut controls,
                &[
                    Pointer::Wheel { at: audio_pos, steps: 0.0 },
                    Pointer::Wheel { at: audio_pos, steps: f32::NAN },
                ],
                None,
            )
            .is_empty()
        );
        // Scrolling a different thumbwheel does not cancel this thumbwheel's pending push.
        let got = run(&mut controls, &[Pointer::Wheel { at: mode_pos, steps: 1.0 }], None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Mode, steps: 1 }]);
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 0 });
        let got = run(&mut controls, &[Pointer::Release(Some(jitter))], None);
        assert_eq!(got, [key(audio_ok, KeyAction::Press), key(audio_ok, KeyAction::Release)]);
        let now = Instant::now();
        assert_eq!(controls.settle(now), Some(PUSH_SHOWN));
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: true, phase: 0 });
        assert_eq!(controls.settle(now + PUSH_SHOWN), None);
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 0 });

        // Turned right after a click, the roller comes up at once.
        let click = [Pointer::Press(audio_pos), Pointer::Release(Some(audio_pos))];
        run(&mut controls, &click, None);
        let turns = [1.0, -1.0].map(|steps| Pointer::Wheel { at: audio_pos, steps });
        run(&mut controls, &turns, None);
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 0 });

        // Scrolling over the held thumbwheel sends scroll steps immediately and cancels the push.
        assert!(run(&mut controls, &[Pointer::Press(audio_pos)], None).is_empty());
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 0 });
        let got = run(&mut controls, &[Pointer::Wheel { at: audio_pos, steps: 1.0 }], None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Audio, steps: 1 }]);
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 1 });
        assert!(!controls.is_dragging());
        // Movement and release after a wheel scroll emit neither drag steps nor a push key.
        let got = run(
            &mut controls,
            &[
                Pointer::Move(audio_pos - vec2(0.0, DRAG_PER_STEP)),
                Pointer::Release(Some(audio_pos)),
            ],
            None,
        );
        assert!(got.is_empty());
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 1 });

        // A subsequent normal click after scroll-cancel emits its push cleanly.
        let got = run(
            &mut controls,
            &[Pointer::Press(audio_pos), Pointer::Release(Some(audio_pos))],
            None,
        );
        assert_eq!(got, [key(audio_ok, KeyAction::Press), key(audio_ok, KeyAction::Release)]);

        // Fractional scroll while held also cancels the push even before a full step completes.
        let got = run(
            &mut controls,
            &[
                Pointer::Press(audio_pos),
                Pointer::Wheel { at: audio_pos, steps: 0.5 },
                Pointer::Release(Some(audio_pos)),
            ],
            None,
        );
        assert!(got.is_empty());
        // Consume the buffered half step so phase tracking stays clean below.
        let got = run(&mut controls, &[Pointer::Wheel { at: audio_pos, steps: -0.5 }], None);
        assert!(got.is_empty());

        // Dragging sideways just off the roller pops it back out and disarms vertical dragging,
        // so moving further downward before releasing still emits nothing.
        let outside = audio_pos + vec2(40.0, 0.0);
        let outside_down = outside + vec2(0.0, 2.0 * DRAG_PER_STEP);
        assert!(
            run(&mut controls, &[Pointer::Press(audio_pos), Pointer::Move(outside)], None)
                .is_empty()
        );
        controls.settle(Instant::now());
        controls.settle(Instant::now() + PUSH_SHOWN);
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 1 });
        assert!(
            run(
                &mut controls,
                &[Pointer::Move(outside_down), Pointer::Release(Some(outside_down))],
                None,
            )
            .is_empty()
        );

        // Dragging sideways out and back in before release restores the push.
        let got = run(
            &mut controls,
            &[
                Pointer::Press(audio_pos),
                Pointer::Move(outside),
                Pointer::Move(audio_pos),
                Pointer::Release(Some(audio_pos)),
            ],
            None,
        );
        assert_eq!(got, [key(audio_ok, KeyAction::Press), key(audio_ok, KeyAction::Release)]);

        // Releasing over another thumbwheel, outside the cockpit (`None`), replacing with a new
        // press, or losing focus (`Cancel`) all drop the pending push without emitting it.
        assert!(
            run(
                &mut controls,
                &[Pointer::Press(audio_pos), Pointer::Release(Some(mode_pos))],
                None,
            )
            .is_empty()
        );
        run(&mut controls, &[Pointer::Press(audio_pos)], None);
        assert!(run(&mut controls, &[Pointer::Release(None)], None).is_empty());
        assert_eq!(
            run(
                &mut controls,
                &[
                    Pointer::Press(audio_pos),
                    Pointer::Press(mode_pos),
                    Pointer::Release(Some(mode_pos)),
                ],
                None,
            ),
            [
                key(Key::Wheel(WheelButton::ModeOk), KeyAction::Press),
                key(Key::Wheel(WheelButton::ModeOk), KeyAction::Release),
            ]
        );
        run(&mut controls, &[Pointer::Press(audio_pos)], None);
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 1 });
        assert!(run(&mut controls, &[Pointer::Cancel], None).is_empty());
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 1 });

        // Dragging vertically past DRAG_THRESHOLD turns the roller without emitting any push key,
        // even when starting near the top edge and stepping out in small increments.
        let near_top = wheel(875.0, 545.0);
        let step_out = near_top - vec2(0.0, 5.0);
        let dragged_up = near_top - vec2(0.0, DRAG_PER_STEP);
        let got = run(
            &mut controls,
            &[
                Pointer::Press(near_top),
                Pointer::Move(step_out),
                Pointer::Move(dragged_up),
                Pointer::Release(Some(dragged_up)),
            ],
            None,
        );
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Audio, steps: 1 }]);
        assert_eq!(controls.pose(audio_binding), Pose::Turned { pushed: false, phase: 2 });
    }

    #[test]
    fn limit_cruise_latches_across_three_clamped_positions_and_pushes() {
        let mut controls = Controls::default();
        let cruise_pos = wheel(325.0, 562.0);
        let cruise_binding = binding("cruise");
        assert_eq!(controls.pose(cruise_binding), Pose::Turned { pushed: false, phase: 0 });

        // Scroll up to LIMIT; further upward scroll clamps and emits nothing.
        let got = run(&mut controls, &[Pointer::Wheel { at: cruise_pos, steps: 1.0 }], None);
        assert_eq!(got, [InputEvent::LimitCruise(LimitCruise::Limit)]);
        assert_eq!(controls.pose(cruise_binding), Pose::Turned { pushed: false, phase: 2 });
        assert!(
            run(&mut controls, &[Pointer::Wheel { at: cruise_pos, steps: 2.5 }], None).is_empty()
        );
        assert_eq!(controls.pose(cruise_binding), Pose::Turned { pushed: false, phase: 2 });

        // Reversing immediately returns to 0 (no sticky remainder) and then CRUISE.
        let got = run(&mut controls, &[Pointer::Wheel { at: cruise_pos, steps: -1.0 }], None);
        assert_eq!(got, [InputEvent::LimitCruise(LimitCruise::Off)]);
        assert_eq!(controls.pose(cruise_binding), Pose::Turned { pushed: false, phase: 0 });
        let got = run(&mut controls, &[Pointer::Wheel { at: cruise_pos, steps: -1.0 }], None);
        assert_eq!(got, [InputEvent::LimitCruise(LimitCruise::Cruise)]);
        assert_eq!(controls.pose(cruise_binding), Pose::Turned { pushed: false, phase: 6 });
        assert!(
            run(&mut controls, &[Pointer::Wheel { at: cruise_pos, steps: -1.0 }], None).is_empty()
        );

        // Clicking while latched in CRUISE shows push-6 and emits LimitCruisePush.
        assert!(run(&mut controls, &[Pointer::Press(cruise_pos)], None).is_empty());
        let got = run(&mut controls, &[Pointer::Release(Some(cruise_pos))], None);
        let push = Key::Wheel(WheelButton::LimitCruisePush);
        assert_eq!(got, [key(push, KeyAction::Press), key(push, KeyAction::Release)]);
        assert_eq!(controls.pose(cruise_binding), Pose::Turned { pushed: true, phase: 6 });
        controls.settle(Instant::now());
        controls.settle(Instant::now() + PUSH_SHOWN);

        // Scrolling against the CRUISE end stop while held still cancels the push.
        let got = run(
            &mut controls,
            &[
                Pointer::Press(cruise_pos),
                Pointer::Wheel { at: cruise_pos, steps: -1.0 },
                Pointer::Release(Some(cruise_pos)),
            ],
            None,
        );
        assert!(got.is_empty());
        assert_eq!(controls.pose(cruise_binding), Pose::Turned { pushed: false, phase: 6 });

        // Dragging up steps CRUISE -> 0 without emitting a push.
        let dragged_up = cruise_pos - vec2(0.0, DRAG_PER_STEP);
        let got = run(
            &mut controls,
            &[
                Pointer::Press(cruise_pos),
                Pointer::Move(dragged_up),
                Pointer::Release(Some(dragged_up)),
            ],
            None,
        );
        assert_eq!(got, [InputEvent::LimitCruise(LimitCruise::Off)]);
        assert_eq!(controls.pose(cruise_binding), Pose::Turned { pushed: false, phase: 0 });
    }

    #[test]
    fn non_finite_and_extreme_wheel_inputs_do_not_poison_state() {
        let mut controls = Controls::default();
        let audio = wheel(875.0, 562.0);
        // Non-finite press, wheel deltas, move and release coordinates are ignored cleanly.
        assert!(run(&mut controls, &[Pointer::Press(pos2(f32::NAN, audio.y))], None).is_empty());
        assert!(
            run(&mut controls, &[Pointer::Wheel { at: audio, steps: f32::NAN }], None).is_empty()
        );
        assert!(
            run(&mut controls, &[Pointer::Wheel { at: audio, steps: f32::INFINITY }], None)
                .is_empty()
        );
        assert!(
            run(
                &mut controls,
                &[
                    Pointer::Press(audio),
                    Pointer::Move(pos2(f32::NAN, audio.y)),
                    Pointer::Move(pos2(audio.x, f32::NAN)),
                    Pointer::Move(pos2(audio.x, f32::INFINITY)),
                ],
                None,
            )
            .is_empty()
        );
        // Non-finite moves did not flip the pending push into a drag.
        let got = run(&mut controls, &[Pointer::Release(Some(audio))], None);
        let audio_ok = Key::Wheel(WheelButton::AudioOk);
        assert_eq!(got, [key(audio_ok, KeyAction::Press), key(audio_ok, KeyAction::Release)]);
        // Non-finite release coordinate cancels the pending push without poisoning state.
        assert!(
            run(
                &mut controls,
                &[Pointer::Press(audio), Pointer::Release(Some(pos2(f32::NAN, f32::NAN)))],
                None,
            )
            .is_empty()
        );

        // Huge finite delta is capped and leaves partial fractional, so the next turn works.
        let got = run(&mut controls, &[Pointer::Wheel { at: audio, steps: 3.0e9 }], None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Audio, steps: MAX_STEPS_PER_EVENT }]);
        let got = run(&mut controls, &[Pointer::Wheel { at: audio, steps: -1.0 }], None);
        assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Audio, steps: -1 }]);
    }

    #[test]
    fn the_roof_buttons_press_while_the_panel_is_shown() {
        let layout = Layout::new(artwork(), true);
        let assistance = pos2(1772.0, 35.0);
        let sos = pos2(1878.0, 35.0);
        let assist_target = Some(Target::Key(Key::Roof(RoofButton::Assistance)));
        let sos_target = Some(Target::Key(Key::Roof(RoofButton::Sos)));
        assert_eq!(layout.press_target(assistance), assist_target);
        assert_eq!(layout.press_target(sos), sos_target);
        assert_eq!(layout.press_target(pos2(1825.0, 35.0)), None, "between the buttons");
        let without = Layout::new(artwork(), false);
        assert_eq!(without.press_target(assistance), None);
        assert_eq!(without.press_target(sos), None);

        let mut controls = Controls::default();
        let assist_key = Key::Roof(RoofButton::Assistance);
        let got = run(&mut controls, &[Pointer::Press(assistance)], None);
        assert_eq!(got, [key(assist_key, KeyAction::Press)]);
        assert_eq!(controls.pose(binding("oh-assistance")), Pose::Pressed);
        assert_eq!(controls.pose(binding("oh-sos")), Pose::Rest);
        run(&mut controls, &[Pointer::Release(None)], None);
        assert_eq!(controls.pose(binding("oh-assistance")), Pose::Rest);

        let sos_key = Key::Roof(RoofButton::Sos);
        let got = run(&mut controls, &[Pointer::Press(sos)], None);
        assert_eq!(got, [key(sos_key, KeyAction::Press)]);
        assert_eq!(controls.pose(binding("oh-sos")), Pose::Pressed);
        assert_eq!(controls.pose(binding("oh-assistance")), Pose::Rest);
        run(&mut controls, &[Pointer::Release(None)], None);
        assert_eq!(controls.pose(binding("oh-sos")), Pose::Rest);
    }

    #[test]
    fn rockers_tilt_to_the_end_held() {
        let mut controls = Controls::default();
        let speed = binding("speed");
        assert_eq!(controls.pose(speed), Pose::Rest);
        run(&mut controls, &[Pointer::Press(wheel(250.0, 600.0))], None);
        assert_eq!(controls.pose(speed), Pose::Second);
        run(&mut controls, &[Pointer::Release(None), Pointer::Press(wheel(305.0, 520.0))], None);
        assert_eq!(controls.pose(speed), Pose::First);
        assert_eq!(controls.pose(binding("pause")), Pose::Rest);
    }

    #[test]
    fn key_fob_lock_and_unlock_hit_only_their_button_outlines_and_show_pressed_poses() {
        let layout = Layout::new(artwork(), true);
        let lock = pos2(1090.0467, 1316.9947);
        let unlock = pos2(1136.7867, 1398.1747);
        let boot_button = pos2(1113.0, 1358.0);
        let key_release = pos2(1156.0, 1456.0);

        assert_eq!(layout.press_target(lock), Some(Target::Key(Key::KeyFob(KeyFobButton::Lock))));
        assert_eq!(
            layout.press_target(unlock),
            Some(Target::Key(Key::KeyFob(KeyFobButton::Unlock)))
        );
        assert_eq!(layout.press_target(boot_button), None, "boot button is visual only");
        assert_eq!(layout.press_target(key_release), None, "mechanical release is visual only");

        let mut controls = Controls::default();
        let fob = binding("key-fob");
        assert_eq!(controls.pose(fob), Pose::Rest);

        let got = run(&mut controls, &[Pointer::Press(lock)], None);
        assert_eq!(got, [key(Key::KeyFob(KeyFobButton::Lock), KeyAction::Press)]);
        assert_eq!(controls.pose(fob), Pose::First);
        let got = run(&mut controls, &[Pointer::Release(None)], None);
        assert_eq!(got, [key(Key::KeyFob(KeyFobButton::Lock), KeyAction::Release)]);
        assert_eq!(controls.pose(fob), Pose::Rest);

        let got = run(&mut controls, &[Pointer::Press(unlock)], None);
        assert_eq!(got, [key(Key::KeyFob(KeyFobButton::Unlock), KeyAction::Press)]);
        assert_eq!(controls.pose(fob), Pose::Second);
        let got = run(&mut controls, &[Pointer::Cancel], None);
        assert_eq!(got, [key(Key::KeyFob(KeyFobButton::Unlock), KeyAction::Release)]);
        assert_eq!(controls.pose(fob), Pose::Rest);
    }
}
