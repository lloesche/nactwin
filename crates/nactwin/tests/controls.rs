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
fn a_tap_within_one_frame_still_presses_the_key() {
    let mut h = Harness::new();
    assert_eq!(h.tap(at(534.0, 672.0)), press_release(Key::Panel(PanelKey::StartStop)));
}

#[test]
fn start_stop_toggles_the_ignition() {
    let mut h = Harness::new();
    assert!(!h.dashboard.vehicle.ignition, "the car starts switched off");
    let got = h.click(at(534.0, 672.0));
    assert_eq!(got, press_release(Key::Panel(PanelKey::StartStop)));
    for event in &got {
        h.dashboard.vehicle.apply(event);
    }
    assert!(h.dashboard.vehicle.ignition);
}

#[test]
fn mouse_wheel_turns_rotaries() {
    let mut h = Harness::new();
    let over = at(353.7, 758.5); // right lower pod's roller
    h.frame(vec![Event::PointerMoved(over)]);
    let got = h.frame(vec![line_wheel(2.0)]);
    assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Scroll, steps: 2 }]);
    let got = h.frame(vec![Event::PointerMoved(at(1490.0, 544.0)), line_wheel(-1.0)]);
    assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: -1 }]);
}

#[test]
fn every_panel_key_reports_itself() {
    let mut h = Harness::new();
    // Centres of the keys' hit areas on the design canvas (dashboard/console.rs, vents.rs,
    // start_stop.rs, knob.rs).
    let keys = [
        (PanelKey::Hazard, (1045.0, 436.0)),
        (PanelKey::DemistFront, (597.0, 581.0)),
        (PanelKey::DemistRear, (664.0, 581.0)),
        (PanelKey::Climate, (750.0, 582.0)),
        (PanelKey::Navigation, (750.0, 646.0)),
        (PanelKey::Media, (750.0, 711.0)),
        (PanelKey::Phone, (1350.0, 582.0)),
        (PanelKey::Apps, (1350.0, 646.0)),
        (PanelKey::VehicleSettings, (1350.0, 711.0)),
        (PanelKey::Power, (1490.0, 584.0)),
        (PanelKey::StartStop, (534.0, 672.0)),
    ];
    for (key, (x, y)) in keys {
        assert_eq!(h.click(at(x, y)), press_release(Key::Panel(key)), "{key:?}");
    }
}

#[test]
fn every_wheel_control_reports_itself() {
    let mut h = Harness::new();
    // Centres of the controls' hit areas (dashboard/wheel.rs, `UPPER_SLOTS` and `LOWER_SLOTS`),
    // from wheel units to the canvas: (240, 690) + 0.628 × (x, y); the right side mirrors x.
    let buttons = [
        (WheelButton::CruisePlus, (92.4, 659.9)),
        (WheelButton::CruiseMinus, (91.2, 698.2)),
        (WheelButton::CruisePause, (135.8, 648.6)),
        (WheelButton::CruiseMemory, (121.3, 701.9)),
        (WheelButton::DriverAssist, (118.8, 734.6)),
        (WheelButton::Display, (135.8, 788.0)),
        (WheelButton::VolumeUp, (387.6, 659.9)),
        (WheelButton::VolumeDown, (388.8, 698.2)),
        (WheelButton::Voice, (344.2, 648.6)),
        (WheelButton::List, (358.7, 701.9)),
        (WheelButton::Source, (361.2, 734.6)),
        (WheelButton::Call, (344.2, 788.0)),
    ];
    for (button, (x, y)) in buttons {
        assert_eq!(h.click(at(x, y)), press_release(Key::Wheel(button)), "{button:?}");
    }
    let rollers = [
        (Rotary::LimitCruise, (121.3, 678.1)),
        (Rotary::Mode, (126.3, 758.5)),
        (Rotary::Volume, (358.7, 678.1)),
        (Rotary::Scroll, (353.7, 758.5)),
    ];
    for (rotary, (x, y)) in rollers {
        let got = h.frame(vec![Event::PointerMoved(at(x, y)), line_wheel(1.0)]);
        assert_eq!(got, [InputEvent::Rotate { rotary, steps: 1 }], "{rotary:?}");
    }
}

fn line_wheel(dy: f32) -> Event {
    Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, dy),
        phase: TouchPhase::Move,
        modifiers: Modifiers::NONE,
        source: MouseWheelSource::Wheel,
    }
}
