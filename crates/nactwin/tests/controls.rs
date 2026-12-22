//! Drives the drawn cockpit with synthetic pointer input, without a window: every control must
//! report into the input channel.

use eframe::egui::{
    self, Event, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect,
    TouchPhase, pos2, vec2,
};
use nactwin::bsi::{Bsi, DrivingCommand};
use nactwin::dashboard::{Dashboard, Displays, Fit};
use nactwin::events::{
    self, InputEvent, Key, KeyAction, KeyFobButton, LimitCruise, PanelKey, Rotary, WheelButton,
};

const SCREEN: Rect = Rect { min: Pos2::ZERO, max: Pos2 { x: 1600.0, y: 900.0 } };

struct Harness {
    ctx: egui::Context,
    dashboard: Dashboard,
    vehicle: Bsi,
    displays: Displays,
}

impl Harness {
    fn new() -> Self {
        let ctx = egui::Context::default();
        let displays = Displays { touchscreen: None, cluster_map: None };
        let dashboard = Dashboard::new(&ctx, true);
        Harness { ctx, dashboard, vehicle: Bsi::default(), displays }
    }

    /// Runs one frame with the given events; returns what the controls reported.
    fn frame(&mut self, events: Vec<Event>) -> Vec<InputEvent> {
        let (tx, rx) = events::channel();
        let raw = RawInput { screen_rect: Some(SCREEN), events, ..Default::default() };
        let (dashboard, vehicle, displays) = (&mut self.dashboard, &self.vehicle, &self.displays);
        let mut output = self.ctx.run_ui(raw, |ui| {
            dashboard.show(
                ui,
                SCREEN,
                displays,
                vehicle,
                None,
                &tx,
                None,
                std::time::Instant::now(),
            );
        });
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

/// A point of the artwork's scene in the harness's window.
fn at(x: f32, y: f32) -> Pos2 {
    Fit::cockpit(SCREEN, 1.0).pos(pos2(x, y))
}

/// A point of the steering-wheel kit, through the scene's wheel matrix.
fn on_wheel(x: f32, y: f32) -> Pos2 {
    at(0.98 * x - 40.0, 0.98 * y - 61.76)
}

fn press_release(key: Key) -> Vec<InputEvent> {
    vec![
        InputEvent::Key { key, action: KeyAction::Press },
        InputEvent::Key { key, action: KeyAction::Release },
    ]
}

const START: (f32, f32) = (1082.7, 1146.5);

#[test]
fn a_tap_within_one_frame_still_presses_the_key() {
    let mut h = Harness::new();
    assert_eq!(h.tap(at(START.0, START.1)), press_release(Key::Panel(PanelKey::StartStop)));
}

#[test]
fn start_stop_with_the_brake_switches_the_ignition_on() {
    let mut h = Harness::new();
    assert!(!h.vehicle.can().is_ignition_on(), "the car starts switched off");
    let got = h.click(at(START.0, START.1));
    assert_eq!(got, press_release(Key::Panel(PanelKey::StartStop)));
    for (brake, on) in [(0.0, false), (20.0, true)] {
        h.vehicle.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake });
        for event in &got {
            h.vehicle.apply(event, std::time::Instant::now());
        }
        assert_eq!(h.vehicle.can().is_ignition_on(), on);
    }
}

#[test]
fn mouse_wheel_turns_rotaries() {
    let mut h = Harness::new();
    let over = on_wheel(852.0, 747.0); // the right lower roller
    h.frame(vec![Event::PointerMoved(over)]);
    let got = h.frame(vec![line_wheel(2.0)]);
    assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::Menu, steps: 2 }]);
    let got = h.frame(vec![Event::PointerMoved(at(2555.0, 999.0)), line_wheel(-1.0)]);
    assert_eq!(got, [InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: -1 }]);
}

#[test]
fn every_panel_key_reports_itself() {
    let mut h = Harness::new();
    // The centres of the keys' hit boxes in the artwork (`cockpit.json`, `controls`).
    let keys = [
        (PanelKey::Hazard, (1852.0, 785.0)),
        (PanelKey::DemistFront, (1027.7, 978.2)),
        (PanelKey::DemistRear, (1146.8, 978.2)),
        (PanelKey::Climate, (1268.5, 978.2)),
        (PanelKey::Navigation, (1265.2, 1095.7)),
        (PanelKey::Media, (1263.5, 1214.0)),
        (PanelKey::Phone, (2346.0, 979.8)),
        (PanelKey::Apps, (2349.3, 1099.8)),
        (PanelKey::VehicleSettings, (2351.0, 1214.0)),
        (PanelKey::Power, (2555.2, 999.0)),
        (PanelKey::StartStop, START),
    ];
    for (key, (x, y)) in keys {
        assert_eq!(h.click(at(x, y)), press_release(Key::Panel(key)), "{key:?}");
    }
}

#[test]
fn the_roof_buttons_report_themselves_only_in_a_car_with_the_box() {
    let mut h = Harness::new();
    let buttons =
        [(nac_atb::Button::Assistance, (1772.0, 35.0)), (nac_atb::Button::Sos, (1878.0, 35.0))];
    for (button, (x, y)) in buttons {
        assert_eq!(h.click(at(x, y)), press_release(Key::Roof(button)), "{button:?}");
    }
    h.dashboard = Dashboard::new(&h.ctx, false);
    for (_, (x, y)) in buttons {
        assert!(h.click(at(x, y)).is_empty());
    }
}

#[test]
fn every_wheel_control_reports_itself() {
    let mut h = Harness::new();
    // Points inside the controls' hit outlines, in the wheel kit's units (`wheel.json`).
    let buttons = [
        (WheelButton::CruisePlus, (305.0, 520.0)),
        (WheelButton::CruiseMinus, (250.0, 600.0)),
        (WheelButton::CruisePause, (354.0, 498.0)),
        (WheelButton::CruiseMemory, (321.0, 614.0)),
        (WheelButton::DriverAssist, (309.0, 685.0)),
        (WheelButton::Display, (350.0, 807.0)),
        (WheelButton::VolumeUp, (895.0, 520.0)),
        (WheelButton::VolumeDown, (950.0, 600.0)),
        (WheelButton::Voice, (846.0, 498.0)),
        (WheelButton::List, (879.0, 614.0)),
        (WheelButton::Source, (891.0, 685.0)),
        (WheelButton::Call, (850.0, 807.0)),
    ];
    for (button, (x, y)) in buttons {
        assert_eq!(h.click(on_wheel(x, y)), press_release(Key::Wheel(button)), "{button:?}");
    }
    let rollers = [
        (Rotary::Mode, WheelButton::ModeOk, (348.0, 747.0)),
        (Rotary::Audio, WheelButton::AudioOk, (875.0, 562.0)),
        (Rotary::Menu, WheelButton::MenuOk, (852.0, 747.0)),
    ];
    for (rotary, push, (x, y)) in rollers {
        let got = h.frame(vec![Event::PointerMoved(on_wheel(x, y)), line_wheel(1.0)]);
        assert_eq!(got, [InputEvent::Rotate { rotary, steps: 1 }], "{rotary:?}");
        assert_eq!(h.click(on_wheel(x, y)), press_release(Key::Wheel(push)), "{push:?}");
    }
    // Left-upper LIMIT / 0 / CRUISE selector: 3-position latching switch + push.
    let cruise = on_wheel(325.0, 562.0);
    let got = h.frame(vec![Event::PointerMoved(cruise), line_wheel(1.0)]);
    assert_eq!(got, [InputEvent::LimitCruise(LimitCruise::Limit)]);
    let got = h.frame(vec![Event::PointerMoved(cruise), line_wheel(-2.0)]);
    assert_eq!(got, [InputEvent::LimitCruise(LimitCruise::Cruise)]);
    assert_eq!(h.click(cruise), press_release(Key::Wheel(WheelButton::LimitCruisePush)));
}

#[test]
fn key_fob_unlock_and_lock_click_through_cockpit_and_drive_bsi() {
    let mut h = Harness::new();
    let now = std::time::Instant::now();
    let lock = at(1090.0467, 1316.9947);
    let unlock = at(1136.7867, 1398.1747);
    let boot_button = at(1113.0, 1358.0);

    assert!(h.vehicle.locked(), "starts parked and locked");
    assert!(h.click(boot_button).is_empty(), "boot button is visual only");

    let got = h.click(unlock);
    assert_eq!(got, press_release(Key::KeyFob(KeyFobButton::Unlock)));
    for event in &got {
        h.vehicle.apply(event, now);
    }
    assert!(!h.vehicle.locked());
    assert!(h.vehicle.can().life_phase.is_awake());

    let got = h.click(lock);
    assert_eq!(got, press_release(Key::KeyFob(KeyFobButton::Lock)));
    for event in &got {
        h.vehicle.apply(event, now);
    }
    assert!(h.vehicle.locked());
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
