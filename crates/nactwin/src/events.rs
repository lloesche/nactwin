//! Typed input from the cockpit's controls.
//!
//! Every control of the dashboard — panel keys, the volume knob, the steering-wheel buttons and
//! scroll wheels, the touchscreen — reports into one [`InputSender`]. Each control knows the unit
//! that owns it in the car ([`Unit`]), so routing can later send head-unit input to the guest and
//! keep the rest in the dashboard's own vehicle simulation.

use std::collections::VecDeque;
use std::fmt;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The unit in the car that receives a control's input (see `docs/dashboard.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unit {
    /// The emulated NAC.
    HeadUnit,
    /// The instrument cluster, simulated by the dashboard.
    Cluster,
    /// The engine ECU (speed limiter, cruise control), simulated by the dashboard.
    Engine,
    /// The rest of the vehicle (ignition, hazard lights), simulated by the dashboard.
    Vehicle,
    /// The telematics box (emulated with the head unit), its roof buttons wired to it.
    TelematicsBox,
}

impl Unit {
    pub fn label(self) -> &'static str {
        match self {
            Unit::HeadUnit => "head unit",
            Unit::Cluster => "cluster",
            Unit::Engine => "engine",
            Unit::Vehicle => "vehicle",
            Unit::TelematicsBox => "telematics box",
        }
    }
}

/// Keys on the centre console, around the touchscreen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelKey {
    StartStop,
    Hazard,
    DemistFront,
    DemistRear,
    Climate,
    Navigation,
    Media,
    Phone,
    Apps,
    VehicleSettings,
    /// Pressing the volume knob: on/off/mute.
    Power,
}

impl PanelKey {
    pub fn label(self) -> &'static str {
        match self {
            PanelKey::StartStop => "START/STOP",
            PanelKey::Hazard => "hazard",
            PanelKey::DemistFront => "front demist",
            PanelKey::DemistRear => "rear demist",
            PanelKey::Climate => "climate",
            PanelKey::Navigation => "navigation",
            PanelKey::Media => "media",
            PanelKey::Phone => "phone",
            PanelKey::Apps => "applications",
            PanelKey::VehicleSettings => "vehicle",
            PanelKey::Power => "power",
        }
    }

    /// The head unit's keys are those its vehicle controller reports; the rest (START/STOP,
    /// hazard lights, the demisters of the climate control) are the vehicle's.
    pub fn owner(self) -> Unit {
        if self.vuc_key().is_some() { Unit::HeadUnit } else { Unit::Vehicle }
    }

    /// The key as the head unit's vehicle controller reports it (its HNet code), if it is one
    /// of the head unit's.
    pub fn vuc_key(self) -> Option<nac_vuc::keys::Key> {
        use nac_vuc::keys::Key as Vuc;
        match self {
            PanelKey::Climate => Some(Vuc::Climate),
            PanelKey::Navigation => Some(Vuc::Navigation),
            PanelKey::Media => Some(Vuc::Media),
            PanelKey::Phone => Some(Vuc::Phone),
            PanelKey::Apps => Some(Vuc::Web),
            PanelKey::VehicleSettings => Some(Vuc::Drive),
            PanelKey::Power => Some(Vuc::Standby),
            PanelKey::StartStop
            | PanelKey::Hazard
            | PanelKey::DemistFront
            | PanelKey::DemistRear => None,
        }
    }
}

/// Buttons on the steering wheel's two pods.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WheelButton {
    /// Left pod, upper: speed limiter and cruise control.
    CruisePlus,
    CruiseMinus,
    CruisePause,
    CruiseMemory,
    /// Left pod, lower: cluster.
    DriverAssist,
    Display,
    /// Right pod, upper: head unit.
    Voice,
    VolumeUp,
    VolumeDown,
    List,
    /// Right pod, lower: head unit.
    Source,
    Call,
}

impl WheelButton {
    pub fn label(self) -> &'static str {
        match self {
            WheelButton::CruisePlus => "cruise +",
            WheelButton::CruiseMinus => "cruise −",
            WheelButton::CruisePause => "cruise pause/resume",
            WheelButton::CruiseMemory => "MEM",
            WheelButton::DriverAssist => "driver assistance",
            WheelButton::Display => "display",
            WheelButton::Voice => "voice",
            WheelButton::VolumeUp => "volume +",
            WheelButton::VolumeDown => "volume −",
            WheelButton::List => "LIST",
            WheelButton::Source => "SRC",
            WheelButton::Call => "phone",
        }
    }

    pub fn owner(self) -> Unit {
        match self {
            WheelButton::CruisePlus
            | WheelButton::CruiseMinus
            | WheelButton::CruisePause
            | WheelButton::CruiseMemory => Unit::Engine,
            WheelButton::DriverAssist | WheelButton::Display => Unit::Cluster,
            WheelButton::Voice
            | WheelButton::VolumeUp
            | WheelButton::VolumeDown
            | WheelButton::List
            | WheelButton::Source
            | WheelButton::Call => Unit::HeadUnit,
        }
    }

    /// The button as the head unit's vehicle controller reports it (its HNet code), for the
    /// right pod's, the head unit's.
    pub fn vuc_key(self) -> Option<nac_vuc::keys::Key> {
        use nac_vuc::keys::Key as Vuc;
        match self {
            WheelButton::Voice => Some(Vuc::WheelVoice),
            WheelButton::VolumeUp => Some(Vuc::WheelVolumeUp),
            WheelButton::VolumeDown => Some(Vuc::WheelVolumeDown),
            WheelButton::List => Some(Vuc::WheelList),
            WheelButton::Source => Some(Vuc::WheelSource),
            WheelButton::Call => Some(Vuc::WheelPhone),
            WheelButton::CruisePlus
            | WheelButton::CruiseMinus
            | WheelButton::CruisePause
            | WheelButton::CruiseMemory
            | WheelButton::DriverAssist
            | WheelButton::Display => None,
        }
    }
}

/// A key anywhere in the cockpit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Panel(PanelKey),
    Wheel(WheelButton),
    /// The telematics box's buttons in the roof panel.
    Roof(nac_atb::Button),
}

impl Key {
    pub fn label(self) -> &'static str {
        match self {
            Key::Panel(key) => key.label(),
            Key::Wheel(button) => button.label(),
            Key::Roof(button) => button.label(),
        }
    }

    pub fn owner(self) -> Unit {
        match self {
            Key::Panel(key) => key.owner(),
            Key::Wheel(button) => button.owner(),
            Key::Roof(_) => Unit::TelematicsBox,
        }
    }

    /// The key as the head unit's vehicle controller reports it, for the head unit's keys.
    pub fn vuc_key(self) -> Option<nac_vuc::keys::Key> {
        match self {
            Key::Panel(key) => key.vuc_key(),
            Key::Wheel(button) => button.vuc_key(),
            Key::Roof(_) => None,
        }
    }
}

/// Things that turn: the volume knob and the four steering-wheel scroll wheels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rotary {
    /// The power/volume knob on the panel.
    VolumeKnob,
    /// Left pod, upper: LIMIT/CRUISE selector.
    LimitCruise,
    /// Left pod, lower: cluster MODE.
    Mode,
    /// Right pod, upper: volume.
    Volume,
    /// Right pod, lower: skip/scroll.
    Scroll,
}

impl Rotary {
    pub fn label(self) -> &'static str {
        match self {
            Rotary::VolumeKnob => "volume knob",
            Rotary::LimitCruise => "LIMIT/CRUISE wheel",
            Rotary::Mode => "MODE wheel",
            Rotary::Volume => "volume wheel",
            Rotary::Scroll => "scroll wheel",
        }
    }

    pub fn owner(self) -> Unit {
        match self {
            Rotary::LimitCruise => Unit::Engine,
            Rotary::Mode => Unit::Cluster,
            Rotary::VolumeKnob | Rotary::Volume | Rotary::Scroll => Unit::HeadUnit,
        }
    }

    /// The encoder as the head unit's vehicle controller reports it, for the head unit's.
    pub fn vuc_rotary(self) -> Option<nac_vuc::keys::Rotary> {
        use nac_vuc::keys::Rotary as Vuc;
        match self {
            Rotary::VolumeKnob => Some(Vuc::Volume),
            Rotary::Volume => Some(Vuc::WheelVolume),
            Rotary::Scroll => Some(Vuc::WheelAudio),
            Rotary::LimitCruise | Rotary::Mode => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Press,
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
}

/// A touch on the 7" screen, in the coordinates of the head unit's first output (800×480).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Touch {
    pub phase: TouchPhase,
    pub x: u16,
    pub y: u16,
}

/// One input from the cockpit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Key {
        key: Key,
        action: KeyAction,
    },
    /// Positive steps turn clockwise / scroll up.
    Rotate {
        rotary: Rotary,
        steps: i32,
    },
    Touch(Touch),
}

impl InputEvent {
    pub fn owner(&self) -> Unit {
        match self {
            InputEvent::Key { key, .. } => key.owner(),
            InputEvent::Rotate { rotary, .. } => rotary.owner(),
            InputEvent::Touch(_) => Unit::HeadUnit,
        }
    }
}

impl fmt::Display for InputEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputEvent::Key { key, action } => {
                let action = match action {
                    KeyAction::Press => "pressed",
                    KeyAction::Release => "released",
                };
                write!(f, "{} {action}", key.label())
            }
            InputEvent::Rotate { rotary, steps } => write!(f, "{} {steps:+}", rotary.label()),
            InputEvent::Touch(Touch { phase, x, y }) => {
                let phase = match phase {
                    TouchPhase::Down => "down",
                    TouchPhase::Move => "move",
                    TouchPhase::Up => "up",
                };
                write!(f, "touch {phase} at {x},{y}")
            }
        }
    }
}

/// The sending side of the cockpit's input channel; cheap to clone.
#[derive(Clone, Debug)]
pub struct InputSender(mpsc::Sender<InputEvent>);

impl InputSender {
    pub fn send(&self, event: InputEvent) {
        // The receiver lives as long as the app; a send after shutdown is harmless.
        let _ = self.0.send(event);
    }
}

/// The receiving side of the cockpit's input channel.
#[derive(Debug)]
pub struct InputReceiver(mpsc::Receiver<InputEvent>);

impl InputReceiver {
    /// All events sent since the last call, oldest first.
    pub fn drain(&self) -> impl Iterator<Item = InputEvent> + '_ {
        self.0.try_iter()
    }
}

pub fn channel() -> (InputSender, InputReceiver) {
    let (tx, rx) = mpsc::channel();
    (InputSender(tx), InputReceiver(rx))
}

/// The most recent events with their time since start, for display.
#[derive(Debug)]
pub struct EventLog {
    start: Instant,
    capacity: usize,
    entries: VecDeque<(Duration, InputEvent)>,
}

impl EventLog {
    pub fn new(capacity: usize) -> Self {
        EventLog { start: Instant::now(), capacity, entries: VecDeque::with_capacity(capacity) }
    }

    pub fn push(&mut self, event: InputEvent) {
        // Successive touch moves collapse into one entry so drags don't flush the log.
        if let (InputEvent::Touch(Touch { phase: TouchPhase::Move, .. }), Some(last)) =
            (event, self.entries.back_mut())
            && matches!(last.1, InputEvent::Touch(Touch { phase: TouchPhase::Move, .. }))
        {
            *last = (self.start.elapsed(), event);
            return;
        }
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back((self.start.elapsed(), event));
    }

    /// Newest first.
    pub fn recent(&self) -> impl Iterator<Item = &(Duration, InputEvent)> {
        self.entries.iter().rev()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(phase: TouchPhase, x: u16) -> InputEvent {
        InputEvent::Touch(Touch { phase, x, y: 0 })
    }

    #[test]
    fn owners_follow_the_dashboard_spec() {
        assert_eq!(Key::Panel(PanelKey::StartStop).owner(), Unit::Vehicle);
        assert_eq!(Key::Panel(PanelKey::Navigation).owner(), Unit::HeadUnit);
        assert_eq!(Key::Wheel(WheelButton::CruisePlus).owner(), Unit::Engine);
        assert_eq!(Key::Wheel(WheelButton::Display).owner(), Unit::Cluster);
        assert_eq!(Key::Wheel(WheelButton::Source).owner(), Unit::HeadUnit);
        assert_eq!(Rotary::Mode.owner(), Unit::Cluster);
        assert_eq!(Rotary::Scroll.owner(), Unit::HeadUnit);
        assert_eq!(Key::Roof(nac_atb::Button::Sos).owner(), Unit::TelematicsBox);
    }

    #[test]
    fn the_head_units_controls_reach_its_vehicle_controller() {
        use PanelKey as P;
        use WheelButton as W;
        use nac_vuc::keys;
        let panel = [
            P::StartStop,
            P::Hazard,
            P::DemistFront,
            P::DemistRear,
            P::Climate,
            P::Navigation,
            P::Media,
            P::Phone,
            P::Apps,
            P::VehicleSettings,
            P::Power,
        ];
        let wheel = [
            W::CruisePlus,
            W::CruiseMinus,
            W::CruisePause,
            W::CruiseMemory,
            W::DriverAssist,
            W::Display,
            W::Voice,
            W::VolumeUp,
            W::VolumeDown,
            W::List,
            W::Source,
            W::Call,
        ];
        for key in panel.map(Key::Panel).into_iter().chain(wheel.map(Key::Wheel)) {
            let head_unit = key.owner() == Unit::HeadUnit;
            assert_eq!(key.vuc_key().is_some(), head_unit, "{key:?}: reported iff the head unit's");
        }
        assert_eq!(Key::Panel(P::DemistFront).owner(), Unit::Vehicle, "the climate control's");
        assert_eq!(Key::Wheel(WheelButton::VolumeUp).vuc_key(), Some(keys::Key::WheelVolumeUp));
        assert_eq!(Key::Wheel(WheelButton::CruisePlus).vuc_key(), None, "the engine's");
        assert_eq!(Key::Panel(PanelKey::Hazard).vuc_key(), None, "the vehicle's");
        assert_eq!(Rotary::VolumeKnob.vuc_rotary(), Some(keys::Rotary::Volume));
        assert_eq!(Rotary::Mode.vuc_rotary(), None, "the cluster's");
    }

    #[test]
    fn channel_delivers_in_order() {
        let (tx, rx) = channel();
        tx.send(touch(TouchPhase::Down, 1));
        tx.clone().send(touch(TouchPhase::Up, 2));
        let got: Vec<_> = rx.drain().collect();
        assert_eq!(got, [touch(TouchPhase::Down, 1), touch(TouchPhase::Up, 2)]);
        assert_eq!(rx.drain().count(), 0);
    }

    #[test]
    fn log_is_bounded_and_collapses_moves() {
        let mut log = EventLog::new(3);
        log.push(touch(TouchPhase::Down, 0));
        for x in 1..10 {
            log.push(touch(TouchPhase::Move, x));
        }
        assert_eq!(log.len(), 2);
        assert_eq!(log.recent().next().unwrap().1, touch(TouchPhase::Move, 9));
        log.push(touch(TouchPhase::Up, 9));
        log.push(touch(TouchPhase::Down, 5));
        assert_eq!(log.len(), 3);
        assert_eq!(log.recent().last().unwrap().1, touch(TouchPhase::Move, 9));
    }

    #[test]
    fn events_read_well() {
        let event = InputEvent::Rotate { rotary: Rotary::VolumeKnob, steps: -2 };
        assert_eq!(event.to_string(), "volume knob -2");
        let event =
            InputEvent::Key { key: Key::Wheel(WheelButton::Source), action: KeyAction::Press };
        assert_eq!(event.to_string(), "SRC pressed");
    }
}
