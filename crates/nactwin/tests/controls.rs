//! Drives the drawn cockpit with synthetic pointer input, without a window: every control must
//! report into the input channel.

use eframe::egui::{
    self, Event, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect,
    TouchPhase, vec2,
};
use nactwin::dashboard::{Canvas, Dashboard, Displays};
use nactwin::events::{self, InputEvent, Key, KeyAction, PanelKey, Rotary, WheelButton};

const SCREEN: Rect = Rect { min: Pos2::ZERO, max: Pos2 { x: 1600.0, y: 900.0 } };

struct Harness {
    ctx: egui::Context,
    dashboard: Dashboard,
    displays: Displays,
}

impl Harness {
    fn new() -> Self {
        let displays = Displays { touchscreen: None, cluster_map: None };
        Harness { ctx: egui::Context::default(), dashboard: Dashboard::default(), displays }
    }

    /// Runs one frame with the given events; returns what the controls reported.
    fn frame(&mut self, events: Vec<Event>) -> Vec<InputEvent> {
        let (tx, rx) = events::channel();
        let raw = RawInput { screen_rect: Some(SCREEN), events, ..Default::default() };
        let (dashboard, displays) = (&mut self.dashboard, &self.displays);
        let mut output = self.ctx.run_ui(raw, |ui| dashboard.show(ui, SCREEN, displays, &tx));
        // Nothing renders here, so the frame's texture uploads are dropped on purpose.
        output.textures_delta.clear();
        rx.drain().collect()
    }

    fn click(&mut self, at: Pos2) -> Vec<InputEvent> {
        let mut got = self.frame(vec![Event::PointerMoved(at)]);
        got.extend(self.frame(vec![button(at, true)]));
        got.extend(self.frame(vec![button(at, false)]));
        got.extend(self.frame(vec![]));
        got
    }

    /// A tap so quick that the press and the release arrive in the same frame.
    fn tap(&mut self, at: Pos2) -> Vec<InputEvent> {
        let mut got = self.frame(vec![Event::PointerMoved(at)]);
        got.extend(self.frame(vec![button(at, true), button(at, false)]));
        got.extend(self.frame(vec![]));
        got
    }
}

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// A design-canvas point in the harness's 1600×900 screen (the canvas maps 1:1).
fn at(x: f32, y: f32) -> Pos2 {
    Canvas::fit(SCREEN).pos(x, y)
}

fn press_release(key: Key) -> Vec<InputEvent> {
    vec![
        InputEvent::Key { key, action: KeyAction::Press },
        InputEvent::Key { key, action: KeyAction::Release },
    ]
}

#[test]
fn panel_keys_report_press_and_release() {
    let mut h = Harness::new();
    assert_eq!(h.click(at(790.0, 650.0)), press_release(Key::Panel(PanelKey::Navigation)));
    assert_eq!(h.click(at(1432.0, 560.0)), press_release(Key::Panel(PanelKey::Phone)));
    assert_eq!(h.click(at(1528.0, 530.0)), press_release(Key::Panel(PanelKey::Power)));
}

#[test]
fn a_tap_within_one_frame_still_presses_the_key() {
    let mut h = Harness::new();
    assert_eq!(h.tap(at(652.0, 690.0)), press_release(Key::Panel(PanelKey::StartStop)));
}

#[test]
fn start_stop_toggles_the_ignition() {
    let mut h = Harness::new();
    assert!(!h.dashboard.vehicle.ignition, "the car starts switched off");
    let got = h.click(at(652.0, 690.0));
    assert_eq!(got, press_release(Key::Panel(PanelKey::StartStop)));
    for event in &got {
        h.dashboard.vehicle.apply(event);
    }
    assert!(h.dashboard.vehicle.ignition);
}

#[test]
fn steering_wheel_buttons() {
    let mut h = Harness::new();
    // Right pod, lower: SRC sits 156 right of and 12 below the wheel's centre (300, 655).
    assert_eq!(h.click(at(456.0, 667.0)), press_release(Key::Wheel(WheelButton::Source)));
    assert_eq!(h.click(at(124.0, 573.0)), press_release(Key::Wheel(WheelButton::CruisePlus)));
}

#[test]
fn mouse_wheel_turns_rotaries() {
    let mut h = Harness::new();
    let over = at(456.0, 697.0); // right pod, lower roller
    h.frame(vec![Event::PointerMoved(over)]);
    let wheel = |dy: f32| Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, dy),
        phase: TouchPhase::Move,
        modifiers: Modifiers::NONE,
        source: MouseWheelSource::Wheel,
    };
    let got = h.frame(vec![wheel(2.0)]);
    assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Scroll, steps: 2 }]);
    let got = h.frame(vec![Event::PointerMoved(at(1528.0, 500.0)), wheel(-1.0)]);
    assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: -1 }]);
}
