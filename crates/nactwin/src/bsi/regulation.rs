//! Simulated engine-ECU / BSI speed regulation (cruise control and speed limiter).
//!
//! Models the steering wheel's left-upper regulation pod (`LIMIT`/`0`/`CRUISE` 3-position latching
//! roller, `+`/`−` speed rocker, `II` pause/resume, and `MEM` memorized speeds) within the Grand
//! C4 Picasso's coded limits (`DSV = 01`: limiter `30..=180 km/h`, cruise `40..=180 km/h`). Kept
//! self-contained and separate from the cluster artwork renderer so visual refinements never
//! require changing the vehicle state machine.

use std::time::{Duration, Instant};

use crate::events::{InputEvent, Key, KeyAction, LimitCruise, WheelButton};

/// Minimum target speed for the speed limiter (`DSJ = 0x1E`, 30 km/h).
pub(crate) const LIMIT_MIN_KMH: u8 = 30;
/// Minimum target speed for cruise control (`DRL`/`DSL = 0x28`, 40 km/h).
pub(super) const CRUISE_MIN_KMH: u8 = 40;
/// Maximum target speed for both speed limiter and cruise control (`DSK`/`DRK`/`DSI = 0xB4`).
pub(crate) const REGULATION_MAX_KMH: u8 = 180;
/// Default memorized target speeds cycled by `MEM` (`DSW = 01`), filtered by each mode's range.
const MEMORIZED_SPEEDS: &[u8] = &[30, 50, 70, 90, 110, 130];

/// Hold delay before `+` or `−` begins stepping in 5 km/h increments.
const HOLD_DELAY: Duration = Duration::from_millis(500);
/// Repeat period for 5 km/h stepping while `+` or `−` stays held.
const HOLD_REPEAT: Duration = Duration::from_millis(300);

/// Active speed-regulation function selected by the latching `LIMIT / 0 / CRUISE` roller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegulationMode {
    Limit,
    Cruise,
}

impl RegulationMode {
    const fn min_kmh(self) -> u8 {
        match self {
            Self::Limit => LIMIT_MIN_KMH,
            Self::Cruise => CRUISE_MIN_KMH,
        }
    }

    const fn max_kmh(self) -> u8 {
        REGULATION_MAX_KMH
    }

    fn clamp_kmh(self, kmh: u16) -> u8 {
        kmh.clamp(u16::from(self.min_kmh()), u16::from(self.max_kmh())) as u8
    }

    fn next_preset(self, current: Option<u8>) -> u8 {
        let mut first = None;
        for &speed in MEMORIZED_SPEEDS {
            if speed < self.min_kmh() || speed > self.max_kmh() {
                continue;
            }
            if first.is_none() {
                first = Some(speed);
            }
            if current.is_some_and(|v| speed > v) {
                return speed;
            }
        }
        first.unwrap_or_else(|| self.min_kmh())
    }
}

/// Operating state of the selected regulation function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegulationStatus {
    /// Mode selected on the roller with no numeric setpoint yet (`---`).
    Selected,
    /// Actively regulating at the target speed in km/h.
    Active(u8),
    /// Suspended with the target speed retained in km/h.
    Paused(u8),
}

impl RegulationStatus {
    /// Current numeric setpoint in km/h, if set.
    pub const fn speed_kmh(self) -> Option<u8> {
        match self {
            Self::Selected => None,
            Self::Active(v) | Self::Paused(v) => Some(v),
        }
    }

    const fn with_speed(self, kmh: u8) -> Self {
        match self {
            Self::Selected | Self::Active(_) => Self::Active(kmh),
            Self::Paused(_) => Self::Paused(kmh),
        }
    }
}

/// Display snapshot handed to the instrument cluster when regulation is selected (`!= 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RegulationDisplay {
    pub mode: RegulationMode,
    pub status: RegulationStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepDir {
    Up,
    Down,
}

impl StepDir {
    fn from_button(button: WheelButton) -> Option<Self> {
        match button {
            WheelButton::CruisePlus => Some(Self::Up),
            WheelButton::CruiseMinus => Some(Self::Down),
            _ => None,
        }
    }

    const fn at_bound(self, mode: RegulationMode, kmh: u8) -> bool {
        match self {
            Self::Up => kmh >= mode.max_kmh(),
            Self::Down => kmh <= mode.min_kmh(),
        }
    }

    fn step_one(self, mode: RegulationMode, kmh: u8) -> u8 {
        let next = match self {
            Self::Up => kmh.saturating_add(1),
            Self::Down => kmh.saturating_sub(1),
        };
        next.clamp(mode.min_kmh(), mode.max_kmh())
    }

    fn step_five(self, mode: RegulationMode, kmh: u8) -> u8 {
        let next = match self {
            Self::Up => ((kmh / 5).saturating_add(1)).saturating_mul(5),
            Self::Down => {
                if kmh.is_multiple_of(5) {
                    kmh.saturating_sub(5)
                } else {
                    (kmh / 5) * 5
                }
            }
        };
        next.clamp(mode.min_kmh(), mode.max_kmh())
    }
}

#[derive(Clone, Copy, Debug)]
struct SpeedHold {
    dir: StepDir,
    next_at: Instant,
}

/// Simulated cruise-control and speed-limiter state owned by [`super::Bsi`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SpeedRegulation {
    /// Active mode and status (`None` when the physical `LIMIT / 0 / CRUISE` roller is at `0`).
    active: Option<RegulationDisplay>,
    /// Last setpoint chosen in each mode during the current ignition cycle.
    last_limit: Option<u8>,
    last_cruise: Option<u8>,
    hold: Option<SpeedHold>,
}

impl SpeedRegulation {
    /// Snapshot for the instrument cluster, or `None` when the roller is at `0` (Off).
    pub const fn display(&self) -> Option<RegulationDisplay> {
        self.active
    }

    /// Next hold-repeat deadline, if `+` or `−` is currently held and has room to step.
    pub const fn deadline(&self) -> Option<Instant> {
        match self.hold {
            Some(hold) => Some(hold.next_at),
            None => None,
        }
    }

    /// Disengages any active/paused setpoint and clears held repeats when ignition switches off,
    /// while preserving the physical position of the latching `LIMIT / 0 / CRUISE` roller.
    pub fn on_ignition_off(&mut self) {
        if let Some(display) = &mut self.active {
            display.status = RegulationStatus::Selected;
        }
        self.last_limit = None;
        self.last_cruise = None;
        self.hold = None;
    }

    /// Suspends active cruise control (e.g. when braking to a stop or shifting out of `D`),
    /// retaining the setpoint so `II` can resume it.
    pub fn pause_cruise(&mut self) {
        if let Some(display) = &mut self.active
            && display.mode == RegulationMode::Cruise
            && let RegulationStatus::Active(v) = display.status
        {
            display.status = RegulationStatus::Paused(v);
        }
    }

    /// Applies one engine-owned steering-wheel input at `now`.
    pub fn apply(
        &mut self,
        event: &InputEvent,
        ignition_on: bool,
        current_speed_kmh: u16,
        now: Instant,
    ) {
        match *event {
            InputEvent::LimitCruise(latch) => self.set_latch(latch),
            InputEvent::Key { key: Key::Wheel(button), action: KeyAction::Press }
                if ignition_on =>
            {
                self.press(button, current_speed_kmh, now);
            }
            InputEvent::Key { key: Key::Wheel(button), action: KeyAction::Release } => {
                if let Some(dir) = StepDir::from_button(button)
                    && self.hold.is_some_and(|h| h.dir == dir)
                {
                    self.hold = None;
                }
            }
            _ => {}
        }
    }

    /// Advances a held `+`/`−` rocker repeat at `now`, stepping in 5 km/h increments until the
    /// mode's bound is reached.
    pub fn tick(&mut self, ignition_on: bool, now: Instant) {
        let Some(hold) = self.hold else {
            return;
        };
        if !ignition_on {
            self.hold = None;
            return;
        }
        if now < hold.next_at {
            return;
        }
        let Some(display) = self.active else {
            self.hold = None;
            return;
        };
        let Some(current) = display.status.speed_kmh() else {
            self.hold = None;
            return;
        };
        let next = hold.dir.step_five(display.mode, current);
        self.set_speed(display.mode, next);
        self.hold = (!hold.dir.at_bound(display.mode, next))
            .then_some(SpeedHold { dir: hold.dir, next_at: now + HOLD_REPEAT });
    }

    fn set_latch(&mut self, latch: LimitCruise) {
        let next_mode = match latch {
            LimitCruise::Limit => Some(RegulationMode::Limit),
            LimitCruise::Off => None,
            LimitCruise::Cruise => Some(RegulationMode::Cruise),
        };
        if self.active.map(|d| d.mode) == next_mode {
            return;
        }
        self.active =
            next_mode.map(|mode| RegulationDisplay { mode, status: RegulationStatus::Selected });
        self.hold = None;
    }

    fn press(&mut self, button: WheelButton, current_speed_kmh: u16, now: Instant) {
        let Some(display) = self.active else {
            return;
        };
        if let Some(dir) = StepDir::from_button(button) {
            let next = match display.status.speed_kmh() {
                Some(current) => dir.step_one(display.mode, current),
                None => display.mode.clamp_kmh(current_speed_kmh),
            };
            self.set_speed(display.mode, next);
            self.hold = (!dir.at_bound(display.mode, next))
                .then_some(SpeedHold { dir, next_at: now + HOLD_DELAY });
            return;
        }
        self.hold = None;
        match button {
            WheelButton::CruisePause => match display.status {
                RegulationStatus::Selected => {
                    let speed = self
                        .last_speed(display.mode)
                        .unwrap_or_else(|| display.mode.clamp_kmh(current_speed_kmh));
                    self.set_speed(display.mode, speed);
                }
                RegulationStatus::Active(v) => {
                    self.active = Some(RegulationDisplay {
                        mode: display.mode,
                        status: RegulationStatus::Paused(v),
                    });
                }
                RegulationStatus::Paused(v) => {
                    self.active = Some(RegulationDisplay {
                        mode: display.mode,
                        status: RegulationStatus::Active(v),
                    });
                }
            },
            WheelButton::CruiseMemory => {
                let preset = display.mode.next_preset(display.status.speed_kmh());
                self.set_speed(display.mode, preset);
            }
            _ => {}
        }
    }

    fn last_speed(&self, mode: RegulationMode) -> Option<u8> {
        match mode {
            RegulationMode::Limit => self.last_limit,
            RegulationMode::Cruise => self.last_cruise,
        }
    }

    fn set_speed(&mut self, mode: RegulationMode, kmh: u8) {
        let clamped = kmh.clamp(mode.min_kmh(), mode.max_kmh());
        let Some(display) = &mut self.active else {
            return;
        };
        display.status = display.status.with_speed(clamped);
        match mode {
            RegulationMode::Limit => self.last_limit = Some(clamped),
            RegulationMode::Cruise => self.last_cruise = Some(clamped),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(button: WheelButton) -> InputEvent {
        InputEvent::Key { key: Key::Wheel(button), action: KeyAction::Press }
    }

    fn release(button: WheelButton) -> InputEvent {
        InputEvent::Key { key: Key::Wheel(button), action: KeyAction::Release }
    }

    #[test]
    fn off_ignores_buttons_and_selecting_modes_starts_selected() {
        let t0 = Instant::now();
        let mut reg = SpeedRegulation::default();
        assert_eq!(reg.display(), None);
        for b in [
            WheelButton::CruisePlus,
            WheelButton::CruiseMinus,
            WheelButton::CruisePause,
            WheelButton::CruiseMemory,
        ] {
            reg.apply(&press(b), true, 80, t0);
            assert_eq!(reg.display(), None);
        }

        reg.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), true, 0, t0);
        assert_eq!(
            reg.display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Selected,
            })
        );

        reg.apply(&InputEvent::LimitCruise(LimitCruise::Limit), true, 0, t0);
        assert_eq!(
            reg.display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Limit,
                status: RegulationStatus::Selected,
            })
        );

        reg.apply(&InputEvent::LimitCruise(LimitCruise::Off), true, 0, t0);
        assert_eq!(reg.display(), None);
    }

    #[test]
    fn plus_minus_pause_and_bounds_follow_coded_ranges() {
        let t0 = Instant::now();
        let mut reg = SpeedRegulation::default();

        // Cruise: 40..=180 km/h. At 0 km/h stationary, first `+` activates at 40 km/h.
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), true, 0, t0);
        reg.apply(&press(WheelButton::CruisePlus), true, 0, t0);
        assert_eq!(
            reg.display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Active(40),
            })
        );
        // `-` clamps at 40 km/h in Cruise and does not arm a no-op hold timer at the lower bound.
        reg.apply(&press(WheelButton::CruiseMinus), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(40));
        assert_eq!(reg.deadline(), None);
        // `+` steps by +1 km/h.
        reg.apply(&press(WheelButton::CruisePlus), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(41));
        reg.apply(&release(WheelButton::CruisePlus), true, 0, t0);

        // `II` toggles Active <-> Paused while retaining 41 km/h.
        reg.apply(&press(WheelButton::CruisePause), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Paused(41));
        // `+` while paused adjusts the retained setpoint in place without unpausing.
        reg.apply(&press(WheelButton::CruisePlus), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Paused(42));
        // `MEM` while paused cycles presets while staying paused.
        reg.apply(&press(WheelButton::CruiseMemory), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Paused(50));
        reg.apply(&press(WheelButton::CruisePause), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(50));

        // Limit: 30..=180 km/h. At 0 km/h stationary, first `-` activates at 30 km/h with no hold.
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Limit), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Selected);
        reg.apply(&press(WheelButton::CruiseMinus), true, 0, t0);
        assert_eq!(
            reg.display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Limit,
                status: RegulationStatus::Active(30),
            })
        );
        assert_eq!(reg.deadline(), None);
        // Clamps at upper bound 180 km/h without arming a no-op hold timer.
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Off), true, 0, t0);
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Limit), true, 220, t0);
        reg.apply(&press(WheelButton::CruisePlus), true, 220, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(180));
        assert_eq!(reg.deadline(), None);
    }

    #[test]
    fn holding_plus_or_minus_steps_in_multiples_of_5_and_stops_at_bounds_or_ignition_off() {
        let t0 = Instant::now();
        let mut reg = SpeedRegulation::default();
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), true, 82, t0);
        reg.apply(&press(WheelButton::CruisePlus), true, 82, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(82));
        assert_eq!(reg.deadline(), Some(t0 + HOLD_DELAY));
        reg.tick(true, t0 + Duration::from_millis(499));
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(82));

        // First hold repeat rounds 82 up to 85, then 90.
        let t1 = t0 + HOLD_DELAY;
        reg.tick(true, t1);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(85));
        assert_eq!(reg.deadline(), Some(t1 + HOLD_REPEAT));

        let t2 = t1 + HOLD_REPEAT;
        reg.tick(true, t2);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(90));

        // Release stops repeats.
        reg.apply(&release(WheelButton::CruisePlus), true, 82, t2);
        assert_eq!(reg.deadline(), None);
        reg.tick(true, t2 + Duration::from_secs(5));
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(90));

        // Hold minus from 90 -> 89 on press -> 85 on hold -> 80 on next repeat.
        reg.apply(&press(WheelButton::CruiseMinus), true, 82, t2);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(89));
        reg.tick(true, t2 + HOLD_DELAY);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(85));
        reg.tick(true, t2 + HOLD_DELAY + HOLD_REPEAT);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(80));

        // Tick with ignition off immediately clears hold.
        reg.tick(false, t2 + HOLD_DELAY + HOLD_REPEAT * 2);
        assert_eq!(reg.deadline(), None);

        // Hold up near 180 stops scheduling repeats once 180 is reached.
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Off), true, 0, t2);
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), true, 176, t2);
        reg.apply(&press(WheelButton::CruisePlus), true, 176, t2);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(176));
        assert!(reg.deadline().is_some());
        reg.tick(true, t2 + HOLD_DELAY);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(180));
        assert_eq!(reg.deadline(), None, "hold timer must stop once upper bound 180 is reached");
    }

    #[test]
    fn mem_cycles_presets_pause_recalls_mode_last_speed_and_ignition_off_clears_it() {
        let t0 = Instant::now();
        let mut reg = SpeedRegulation::default();

        // Cruise presets omit 30 km/h (below 40 km/h cruise minimum).
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), true, 0, t0);
        for expected in [50, 70, 90, 110, 130, 50] {
            reg.apply(&press(WheelButton::CruiseMemory), true, 0, t0);
            assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(expected));
        }

        // Switching Cruise -> Off -> Cruise resets to Selected, and `II` recalls last Cruise (50).
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Off), true, 0, t0);
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Selected);
        reg.apply(&press(WheelButton::CruisePause), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(50));

        // Switching to Limit does NOT recall Cruise's 50; `II` falls back to Limit min (30).
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Limit), true, 0, t0);
        reg.apply(&press(WheelButton::CruisePause), true, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(30));

        // Limit presets include 30 km/h.
        for expected in [50, 70, 90, 110, 130, 30] {
            reg.apply(&press(WheelButton::CruiseMemory), true, 0, t0);
            assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(expected));
        }

        // Ignition off disengages setpoint, clears remembered speeds and hold, keeping physical latch.
        reg.apply(&press(WheelButton::CruisePlus), true, 0, t0);
        assert!(reg.deadline().is_some());
        reg.on_ignition_off();
        assert_eq!(reg.deadline(), None);
        assert_eq!(
            reg.display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Limit,
                status: RegulationStatus::Selected,
            })
        );
        // After ignition off, `II` does not recall pre-off speed; uses current speed clamped.
        reg.apply(&press(WheelButton::CruisePause), true, 65, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Active(65));

        // Button presses while ignition is off are ignored; moving the physical latch still works.
        reg.on_ignition_off();
        reg.apply(&press(WheelButton::CruisePlus), false, 0, t0);
        assert_eq!(reg.display().unwrap().status, RegulationStatus::Selected);
        reg.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), false, 0, t0);
        assert_eq!(
            reg.display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Selected,
            })
        );
    }
}
