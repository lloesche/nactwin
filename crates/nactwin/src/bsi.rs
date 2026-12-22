//! The simulated vehicle body controller (BSI): ignition (`START/STOP`), driver's door, central
//! locking, power save (30-minute cumulative engine-off budget for `ETAT_RESEAU_ELEC`), and BSI
//! bus-sleep scheduling.
//!
//! Unlike the emulated VUC in `nac-vuc`, which reacts exclusively to comfort-CAN signals and SoC
//! `/dev/vuc_sys` reports, the BSI owns the car's physical switches and timers and synthesizes
//! them into [`nac_vuc::can::Vehicle`] (the single source of truth shared with the panoramic
//! instrument cluster) and [`HostMessage`] updates for the VUC link. It does not read the head
//! unit's application mode or own VUC options.

mod driving;
mod dynamics;
mod powertrain;
mod regulation;
mod switches;
use driving::{DrivingClock, RouteDriver};
pub use dynamics::{
    DRIVING_TICK, DrivingCommand, DrivingInputs, GearSelector, LongitudinalInput, MAX_STEERING_DEG,
    SHIFT_BRAKE_SECS, SHIFT_INTERLOCK_KMH, STEERING_RATIO, ShiftRejected, Trip, VehicleDynamics,
    WHEELBASE_M, WheelGeometry,
};
pub(crate) use regulation::{LIMIT_MIN_KMH, REGULATION_MAX_KMH};
pub use regulation::{RegulationDisplay, RegulationMode, RegulationStatus, SpeedRegulation};
pub(crate) use switches::ButtonInput;

use std::time::{Duration, Instant, SystemTime};

use nac_vuc::can::{
    CLOCK_PERIOD, DateTime, ElectricalNetwork, Ignition, Language, LifePhase, Vehicle as CanVehicle,
};
use nac_vuc::protocol::HostMessage;

use crate::dashboard::UpperDisplay;
use crate::events::{InputEvent, Key, KeyAction, KeyFobButton, PanelKey, Unit, WheelButton};

/// Cumulative power-save allowance with the ignition off (30 minutes). Reset when the ignition is
/// switched on.
pub const ECONOMY_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// BSI bus-sleep delay with ignition off and car unlocked (inferred / emulator choice: ~3 minutes
/// from PSA workshop BSI sleep guidance).
pub const SLEEP_DELAY_UNLOCKED: Duration = Duration::from_secs(3 * 60);
/// BSI bus-sleep delay with ignition off and car centrally locked (inferred / emulator choice:
/// ~1 minute from PSA locking sleep guidance).
pub const SLEEP_DELAY_LOCKED: Duration = Duration::from_secs(60);
/// Duration of `PHASE_VIE = Wakeup` before transitioning to `Normal` (emulator choice: 1 s).
pub const WAKEUP_PULSE: Duration = Duration::from_secs(1);
/// Duration of `PHASE_VIE = SwitchToStandby` before `Standby` (emulator choice: 1 s).
pub const SWITCH_TO_STANDBY_PULSE: Duration = Duration::from_secs(1);

/// Host-side power reaction emitted by a [`Bsi`] transition or timer tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerDemand {
    /// Ignition switched on or the parked comfort CAN bus woke up: power on / boot the unit.
    Boot,
    /// Ignition switched off or the comfort CAN bus entered standby: cancel any queued boot if
    /// the unit is not yet running (leaving a running unit to handle the CAN messages).
    CancelUnstarted { sleep_bus: bool },
}

/// Outputs produced by a [`Bsi`] interaction or timer tick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BsiUpdate {
    /// Comfort-CAN signal updates to forward over the VUC link.
    pub messages: Vec<HostMessage>,
    /// Power reaction for the host emulator session, if an edge occurred.
    pub demand: Option<PowerDemand>,
}

/// The simulated vehicle's BSI state.
#[derive(Debug)]
pub struct Bsi {
    /// Canonical vehicle CAN state shared with the instrument cluster and CAN frames.
    can: CanVehicle,
    /// Whether the car's 12 V battery is connected (false when disconnected via the sidebar switch).
    battery_connected: bool,
    hazard: bool,
    driver_door_open: bool,
    locked: bool,
    /// End of the `PHASE_VIE = Wakeup` pulse -> `Normal`.
    wakeup_at: Option<Instant>,
    /// End of the `PHASE_VIE = SwitchToStandby` pulse -> `Standby`.
    standby_at: Option<Instant>,
    /// Remaining cumulative power-save budget while ignition is off.
    economy_budget: Duration,
    /// When the cumulative economy budget began ticking in the current ignition-off awake window.
    economy_started_at: Option<Instant>,
    /// When the BSI will transition `Normal -> SwitchToStandby -> Standby`.
    sleep_at: Option<Instant>,
    /// Next clock broadcast on the awake comfort bus.
    clock_at: Option<Instant>,
    /// Whole minutes relative to the PC's local clock, the resolution of CAN `0x276`.
    clock_offset_minutes: i32,
    /// Repeating the same `0x39b` must not keep setting the clock back.
    last_requested_minute: Option<i64>,
    /// Simulated engine-ECU cruise control / speed limiter state.
    regulation: SpeedRegulation,
    /// Pure vehicle kinematics & powertrain simulation (never persisted to settings.json).
    dynamics: VehicleDynamics,
    /// Coupled stepping clock while moving, accelerating/braking, or counting Stop & Start.
    driving_clock: Option<DrivingClock>,
    /// Active route autopilot state (optional; active only in forward gear `D` / `M`).
    route_driver: Option<RouteDriver>,
}

impl Default for Bsi {
    fn default() -> Self {
        let mut can = CanVehicle::default();
        can.set_ignition(Ignition::Off);
        can.life_phase = LifePhase::Standby;
        Self {
            can,
            battery_connected: true,
            hazard: false,
            driver_door_open: false,
            locked: true,
            wakeup_at: None,
            standby_at: None,
            economy_budget: ECONOMY_TIMEOUT,
            economy_started_at: None,
            sleep_at: None,
            clock_at: None,
            clock_offset_minutes: 0,
            last_requested_minute: None,
            regulation: SpeedRegulation::default(),
            dynamics: VehicleDynamics::default(),
            driving_clock: None,
            route_driver: None,
        }
    }
}

impl Bsi {
    /// Canonical vehicle CAN state shared with the instrument cluster and CAN frames.
    pub const fn can(&self) -> &CanVehicle {
        &self.can
    }

    /// Simulated cruise-control and speed-limiter state shared with the instrument cluster.
    pub const fn regulation(&self) -> &SpeedRegulation {
        &self.regulation
    }

    /// Updates the outside sensor shared by the cluster and the head unit.
    pub fn set_outside_temperature(&mut self, value: i8) {
        self.can.outside_temperature = value;
    }

    /// Sets the display language shared by the instrument cluster and the head unit.
    pub fn set_language(&mut self, language: Language) {
        self.can.language = language;
    }

    /// Sets the parking brake lamp (`FRPK`) on the CAN state.
    pub fn set_handbrake(&mut self, engaged: bool) {
        self.can.handbrake = engaged;
    }

    /// Whether the car's 12 V battery is connected.
    pub const fn battery_connected(&self) -> bool {
        self.battery_connected
    }

    /// Whether the hazard warning lights switch is active.
    pub const fn hazard(&self) -> bool {
        self.hazard
    }

    /// Whether the driver's door is open.
    pub const fn driver_door_open(&self) -> bool {
        self.driver_door_open
    }

    /// Whether the car is centrally locked.
    pub const fn locked(&self) -> bool {
        self.locked
    }

    /// Whether the car wants the head unit powered on (ignition on, or the comfort CAN bus is in
    /// `Wakeup` or `Normal` — excluding `SwitchToStandby` and `Standby`).
    pub const fn wants_unit(&self) -> bool {
        self.can.is_ignition_on()
            || matches!(self.can.life_phase, LifePhase::Wakeup | LifePhase::Normal)
    }

    /// Which view the 12" upper instrument panel currently shows.
    ///
    /// Ignition ON shows the full instrument cluster. With ignition off, the pre-start prompt is
    /// shown while the comfort CAN bus is awake (`PHASE_VIE != Standby`: door/unlock wake,
    /// after-run, entering standby); once the bus is in `Standby` or the battery is disconnected,
    /// the upper panel is dark.
    pub const fn upper_display(&self) -> UpperDisplay {
        if self.can.is_ignition_on() {
            UpperDisplay::Cluster
        } else if self.can.life_phase.is_awake() {
            UpperDisplay::PreStart
        } else {
            UpperDisplay::Dark
        }
    }

    /// Disconnects the car's 12 V battery immediately: kills all electrical state, resets volatile
    /// BSI/cluster timers, and leaves the car dead until [`reconnect_battery`](Self::reconnect_battery).
    pub fn disconnect_battery(&mut self) {
        self.battery_connected = false;
        self.can.set_ignition(Ignition::Off);
        self.can.shutdown_media = false;
        self.can.electrical_network = ElectricalNetwork::Normal;
        self.hazard = false;
        self.economy_budget = ECONOMY_TIMEOUT;
        self.economy_started_at = None;
        self.last_requested_minute = None;
        self.reset_bus_to_standby();
        self.can.driving.battery_voltage_dv = 0;
    }

    /// Reconnects the car's 12 V battery into parked `Standby` so the car and head unit can
    /// cold-start normally on the next START/STOP, unlock, door open, or volume-knob press.
    pub fn reconnect_battery(&mut self) {
        self.battery_connected = true;
        self.can.driving.battery_voltage_dv = nac_vuc::can::IGNITION_OFF_VOLTAGE_DV;
    }

    /// Remaining cumulative time until power save activates automatically, if ticking.
    pub fn economy_remaining(&self, now: Instant) -> Option<Duration> {
        let started = self.economy_started_at?;
        Some(self.economy_budget.saturating_sub(now.saturating_duration_since(started)))
    }

    /// Remaining time until the BSI puts the comfort CAN bus to sleep, if armed.
    pub fn sleep_remaining(&self, now: Instant) -> Option<Duration> {
        self.sleep_at.map(|at| at.saturating_duration_since(now))
    }

    /// Sets the initial ignition state directly (e.g., at startup or `--vnc` attach) without
    /// emitting link messages.
    pub fn set_ignition(&mut self, on: bool) {
        self.can.aids.stop_start = true;
        self.can.set_ignition(if on { Ignition::On } else { Ignition::Off });
        self.can.shutdown_media = false;
        self.economy_started_at = None;
        if on {
            self.can.life_phase = LifePhase::Normal;
            self.can.black_panel = false;
            self.clock_at = None;
            self.wakeup_at = None;
            self.standby_at = None;
            self.sleep_at = None;
            self.locked = false;
            self.can.electrical_network = ElectricalNetwork::Normal;
            self.economy_budget = ECONOMY_TIMEOUT;
        } else {
            self.reset_bus_to_standby();
        }
    }

    /// Runs an electrical BSI mutation only while the 12 V battery is connected; returns an empty
    /// [`BsiUpdate`] while disconnected. Mechanical controls (driver's door latch and
    /// `LIMIT / 0 / CRUISE` roller) update their physical state before calling this gate.
    fn when_powered(&mut self, f: impl FnOnce(&mut Self) -> BsiUpdate) -> BsiUpdate {
        if self.battery_connected { f(self) } else { BsiUpdate::default() }
    }

    /// Switches ignition on or off at `now`, returning VUC-link messages and any power demand.
    pub fn switch_ignition(&mut self, on: bool, now: Instant) -> BsiUpdate {
        self.when_powered(|bsi| {
            let mut update = BsiUpdate::default();
            if on {
                let needs_boot = !bsi.can.is_ignition_on() || !bsi.can.life_phase.is_awake();
                bsi.locked = false;
                bsi.wakeup_at = None;
                bsi.standby_at = None;
                bsi.sleep_at = None;
                bsi.economy_started_at = None;
                bsi.economy_budget = ECONOMY_TIMEOUT;
                bsi.set_life_phase(LifePhase::Normal, &mut update.messages);
                bsi.set_shutdown_media(false, &mut update.messages);
                bsi.set_electrical_network(ElectricalNetwork::Normal, &mut update.messages);
                bsi.set_can_ignition(Ignition::On, &mut update.messages);
                // Reset `radio_toggle` after `Ignition::On` so a running VUC updates its level
                // without treating it as an ignition-off toggle, and any fresh VUC boot starts
                // aligned with `Vehicle::default()` (`radio_toggle == false`).
                bsi.set_radio_toggle(false, &mut update.messages);
                if needs_boot {
                    update.demand = Some(PowerDemand::Boot);
                }
            } else {
                let was_on = bsi.can.is_ignition_on();
                bsi.regulation.on_ignition_off();
                bsi.set_black_panel(false, &mut update.messages);
                bsi.set_can_ignition(Ignition::Off, &mut update.messages);
                bsi.reset_driving_motion();
                if bsi.can.life_phase.is_awake() {
                    bsi.resume_economy_budget(now, &mut update.messages);
                    bsi.arm_sleep_timer(now);
                }
                if was_on {
                    update.demand = Some(PowerDemand::CancelUnstarted { sleep_bus: true });
                }
            }
            update
        })
    }

    /// Opens or closes the driver's door at `now`, returning VUC-link messages and any power demand.
    ///
    /// The mechanical door latch moves even without 12 V power; waking the bus and asserting
    /// `DMD_EXTINCTION_MEDIA` (latched until the next ignition on) run only while powered.
    pub fn set_driver_door(&mut self, open: bool, now: Instant) -> BsiUpdate {
        if open == self.driver_door_open {
            return BsiUpdate::default();
        }
        self.driver_door_open = open;
        self.when_powered(|bsi| {
            let mut update = BsiUpdate::default();
            if open && !bsi.wake_or_cancel_standby(now, &mut update) && !bsi.can.is_ignition_on() {
                bsi.set_shutdown_media(true, &mut update.messages);
                bsi.arm_sleep_timer(now);
            }
            update
        })
    }

    /// Centrally locks or unlocks the car at `now`, returning VUC-link messages and any power demand.
    ///
    /// Locking while the ignition is on does nothing, as on the car. Unlocking an already-unlocked
    /// car whose bus has fallen asleep (or is entering standby) still wakes the bus into silent
    /// `VisualOff` pre-wake.
    pub fn set_locked(&mut self, locked: bool, now: Instant) -> BsiUpdate {
        self.when_powered(|bsi| {
            let mut update = BsiUpdate::default();
            if locked {
                if bsi.can.is_ignition_on() || bsi.locked {
                    return update;
                }
                bsi.locked = true;
                if bsi.can.life_phase.is_awake() {
                    bsi.set_shutdown_media(true, &mut update.messages);
                    bsi.arm_sleep_timer(now);
                }
            } else {
                let was_locked = bsi.locked;
                bsi.locked = false;
                if !bsi.wake_or_cancel_standby(now, &mut update)
                    && was_locked
                    && !bsi.can.is_ignition_on()
                {
                    bsi.arm_sleep_timer(now);
                }
            }
            update
        })
    }

    /// Manually activates or clears power save (`ETAT_RESEAU_ELEC`) at `now`.
    pub fn set_economy_mode(&mut self, on: bool, now: Instant) -> BsiUpdate {
        self.when_powered(|bsi| {
            let mut update = BsiUpdate::default();
            if on {
                bsi.economy_started_at = None;
                bsi.economy_budget = Duration::ZERO;
                bsi.set_electrical_network(ElectricalNetwork::Economy, &mut update.messages);
            } else {
                bsi.set_electrical_network(ElectricalNetwork::Normal, &mut update.messages);
                bsi.economy_budget = ECONOMY_TIMEOUT;
                bsi.economy_started_at = None;
                if !bsi.can.is_ignition_on() && bsi.can.life_phase.is_awake() {
                    bsi.economy_started_at = Some(now);
                }
            }
            update
        })
    }

    /// Handles a press of the head unit's power/volume knob. With ignition off, flips
    /// `CDE_M_A_RADIO` (waking a parked bus if asleep); with ignition on, the knob is a Linux
    /// key event (`Key::Standby`) and does not flip `CDE_M_A_RADIO`.
    pub fn press_power_knob(&mut self, now: Instant) -> BsiUpdate {
        self.when_powered(|bsi| {
            if bsi.can.is_ignition_on() {
                return BsiUpdate::default();
            }
            let mut update = BsiUpdate::default();
            if !bsi.wake_or_cancel_standby(now, &mut update) {
                bsi.arm_sleep_timer(now);
            }
            bsi.set_radio_toggle(!bsi.can.radio_toggle, &mut update.messages);
            update
        })
    }

    /// Triggers BSI sleep immediately (`PHASE_VIE = SwitchToStandby` for 1 s, then `Standby`)
    /// when ignition is off and the bus is awake.
    pub fn sleep_bus_now(&mut self, now: Instant) -> BsiUpdate {
        self.when_powered(|bsi| {
            if bsi.can.is_ignition_on()
                || matches!(bsi.can.life_phase, LifePhase::Standby | LifePhase::SwitchToStandby)
            {
                return BsiUpdate::default();
            }
            let mut update = BsiUpdate::default();
            bsi.wakeup_at = None;
            bsi.sleep_at = None;
            bsi.standby_at = Some(now + SWITCH_TO_STANDBY_PULSE);
            bsi.set_life_phase(LifePhase::SwitchToStandby, &mut update.messages);
            update
        })
    }

    /// Resets transient bus/sleep state after the head unit has powered off cleanly, pausing the
    /// cumulative economy budget until the next parked wake.
    pub fn on_power_off(&mut self, now: Instant) {
        self.pause_economy_budget(now);
        self.reset_bus_to_standby();
    }

    fn reset_bus_to_standby(&mut self) {
        self.reset_driving_motion();
        self.can.life_phase = LifePhase::Standby;
        self.can.black_panel = false;
        self.can.radio_toggle = false;
        self.regulation.on_ignition_off();
        self.clock_at = None;
        self.wakeup_at = None;
        self.standby_at = None;
        self.sleep_at = None;
    }

    /// Handles the emulator machine stopping without a restart: returns any moving vehicle state
    /// cleanly to parked, and puts the comfort CAN bus to sleep when ignition is off so door/knob
    /// wakes can boot again and the upper display goes Dark.
    pub fn on_machine_stopped(&mut self, now: Instant) -> BsiUpdate {
        self.reset_driving_motion();
        if !self.can.is_ignition_on() {
            self.on_power_off(now);
        }
        BsiUpdate::default()
    }

    /// Complete BSI comfort-CAN snapshot to synchronize a freshly connected VUC link in one
    /// message.
    pub const fn sync_message(&self) -> HostMessage {
        HostMessage::Bsi {
            life_phase: self.can.life_phase,
            ignition: self.can.ignition,
            shutdown_media: self.can.shutdown_media,
            electrical_network: self.can.electrical_network,
            radio_toggle: self.can.radio_toggle,
        }
    }

    /// Reacts to cockpit controls owned by the vehicle (`START/STOP`, `Hazard`, key fob lock and
    /// unlock, display blackout) and engine ECU (`LIMIT`/`0`/`CRUISE` roller and `+`/`−`/`II`/
    /// `MEM`) at `now`, returning any VUC-link messages and power demand produced.
    pub fn apply(&mut self, event: &InputEvent, now: Instant) -> BsiUpdate {
        // Explicit mechanical exception: `LIMIT / 0 / CRUISE` latch moves even without 12 V power
        // (`SpeedRegulation` already gates powered `+`/`−`/`II`/`MEM` buttons on `ignition_on`).
        if event.owner() == Unit::Engine {
            self.regulation.apply(event, self.can.is_ignition_on(), self.can.speed_kmh(), now);
            self.update_driving_clock(now);
            return BsiUpdate::default();
        }
        let InputEvent::Key { key, action } = event else {
            return BsiUpdate::default();
        };
        self.when_powered(|bsi| match (key, action) {
            (Key::Panel(PanelKey::StartStop), KeyAction::Press) => {
                let next_on = !bsi.can.is_ignition_on();
                bsi.switch_ignition(next_on, now)
            }
            (Key::Panel(PanelKey::Hazard), KeyAction::Press) => {
                bsi.hazard = !bsi.hazard;
                BsiUpdate::default()
            }
            (Key::KeyFob(KeyFobButton::Lock), KeyAction::Press) => bsi.set_locked(true, now),
            (Key::KeyFob(KeyFobButton::Unlock), KeyAction::Press) => bsi.set_locked(false, now),
            (Key::Wheel(WheelButton::Display), KeyAction::Press) => bsi.toggle_black_panel(),
            _ => BsiUpdate::default(),
        })
    }

    /// Next deadline for vehicle state or the periodic clock.
    pub fn deadline(&self) -> Option<Instant> {
        let economy_at = self.economy_started_at.map(|started| started + self.economy_budget);
        [
            self.wakeup_at,
            self.standby_at,
            economy_at,
            self.sleep_at,
            self.clock_at,
            self.driving_clock.map(|c| c.next_tick),
            self.regulation.deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Restores the saved adjustment at startup or resets to PC time with zero.
    pub fn set_clock_offset(&mut self, minutes: i32) {
        self.clock_offset_minutes = minutes;
        self.clock_at = None;
    }

    /// Returns the adjustment for a new `0x39b`. GPS sync can
    /// straddle a minute boundary, so ignore discrepancies of at most one minute.
    pub fn requested_offset(&mut self, requested: i64, utc: SystemTime, zone: i32) -> Option<i32> {
        if !self.can.life_phase.is_awake() || self.last_requested_minute == Some(requested) {
            return None;
        }
        let seconds = utc.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
        let local = i64::try_from(seconds).ok()?.checked_add(i64::from(zone))?.div_euclid(60);
        let offset = i32::try_from(requested.checked_sub(local)?).ok()?;
        self.last_requested_minute = Some(requested);
        if self.clock_offset_minutes.abs_diff(offset) <= 1 {
            return None;
        }
        Some(offset)
    }

    /// Broadcasts the local time at 1 Hz. Sample the wall clock only when due, skipping
    /// missed ticks after a pause or an unrepresentable date.
    pub fn clock(
        &mut self,
        now: Instant,
        sample: impl FnOnce() -> (SystemTime, i32),
    ) -> Option<HostMessage> {
        if !self.can.life_phase.is_awake() || self.clock_at.is_some_and(|at| now < at) {
            return None;
        }
        self.clock_at = Some(now + CLOCK_PERIOD);
        let (utc, offset) = sample();
        let adjusted = i64::from(offset) + i64::from(self.clock_offset_minutes) * 60;
        DateTime::from_utc(utc, adjusted, true)?.encode().map(HostMessage::Clock)
    }

    /// Advances BSI timers to `now`, returning any CAN signal updates and host power demand.
    pub fn tick(&mut self, now: Instant) -> BsiUpdate {
        let mut update = BsiUpdate::default();
        self.regulation.tick(self.can.is_ignition_on(), now);
        self.step_driving_if_due(now, &mut update.messages);
        if self.wakeup_at.is_some_and(|at| now >= at) {
            self.wakeup_at = None;
            if self.can.life_phase == LifePhase::Wakeup {
                self.set_life_phase(LifePhase::Normal, &mut update.messages);
            }
        }
        if let Some(started) = self.economy_started_at
            && now >= started + self.economy_budget
        {
            self.economy_started_at = None;
            self.economy_budget = Duration::ZERO;
            if self.can.life_phase.is_awake() && !self.can.is_ignition_on() {
                self.set_electrical_network(ElectricalNetwork::Economy, &mut update.messages);
            }
        }
        if self.sleep_at.is_some_and(|at| now >= at) {
            self.sleep_at = None;
            if !self.can.is_ignition_on() && self.can.life_phase == LifePhase::Normal {
                self.standby_at = Some(now + SWITCH_TO_STANDBY_PULSE);
                self.set_life_phase(LifePhase::SwitchToStandby, &mut update.messages);
            }
        }
        if self.standby_at.is_some_and(|at| now >= at) {
            self.standby_at = None;
            if self.can.life_phase == LifePhase::SwitchToStandby {
                self.pause_economy_budget(now);
                self.set_life_phase(LifePhase::Standby, &mut update.messages);
                self.set_radio_toggle(false, &mut update.messages);
                update.demand = Some(PowerDemand::CancelUnstarted { sleep_bus: false });
            }
        }
        update
    }

    fn sleep_delay(&self) -> Duration {
        if self.locked { SLEEP_DELAY_LOCKED } else { SLEEP_DELAY_UNLOCKED }
    }

    fn arm_sleep_timer(&mut self, now: Instant) {
        if !self.can.is_ignition_on()
            && !matches!(self.can.life_phase, LifePhase::Standby | LifePhase::SwitchToStandby)
        {
            self.sleep_at = Some(now + self.sleep_delay());
        }
    }

    /// Wakes a sleeping bus (`Standby -> Wakeup`) or aborts an imminent sleep
    /// (`SwitchToStandby -> Normal`). Returns `true` if a state transition occurred.
    fn wake_or_cancel_standby(&mut self, now: Instant, update: &mut BsiUpdate) -> bool {
        match self.can.life_phase {
            LifePhase::Standby => {
                self.wake_bus_idle(now, update);
                true
            }
            LifePhase::SwitchToStandby => {
                self.standby_at = None;
                self.set_life_phase(LifePhase::Normal, &mut update.messages);
                self.resume_economy_budget(now, &mut update.messages);
                self.arm_sleep_timer(now);
                true
            }
            _ => false,
        }
    }

    fn wake_bus_idle(&mut self, now: Instant, update: &mut BsiUpdate) {
        self.standby_at = None;
        self.wakeup_at = Some(now + WAKEUP_PULSE);
        self.sleep_at = Some(now + self.sleep_delay());
        self.set_life_phase(LifePhase::Wakeup, &mut update.messages);
        self.resume_economy_budget(now, &mut update.messages);
        update.demand = Some(PowerDemand::Boot);
    }

    fn resume_economy_budget(&mut self, now: Instant, out: &mut Vec<HostMessage>) {
        if self.can.is_ignition_on()
            || self.can.electrical_network.is_economy()
            || self.economy_started_at.is_some()
        {
            return;
        }
        if self.economy_budget.is_zero() {
            self.set_electrical_network(ElectricalNetwork::Economy, out);
        } else {
            self.economy_started_at = Some(now);
        }
    }

    fn pause_economy_budget(&mut self, now: Instant) {
        if let Some(started) = self.economy_started_at.take() {
            let elapsed = now.saturating_duration_since(started);
            self.economy_budget = self.economy_budget.saturating_sub(elapsed);
        }
    }

    fn set_life_phase(&mut self, phase: LifePhase, out: &mut Vec<HostMessage>) {
        if self.can.life_phase != phase {
            self.can.life_phase = phase;
            if !phase.is_awake() {
                self.clock_at = None;
            }
            out.push(HostMessage::LifePhase(phase));
        }
    }

    fn set_can_ignition(&mut self, ignition: Ignition, out: &mut Vec<HostMessage>) {
        if self.can.ignition != ignition {
            if ignition.is_on() && !self.can.aids.stop_start {
                self.can.aids.stop_start = true;
                out.push(self.aid_message());
            }
            self.can.set_ignition(ignition);
            out.push(HostMessage::Ignition(ignition));
        }
    }

    fn set_shutdown_media(&mut self, active: bool, out: &mut Vec<HostMessage>) {
        if self.can.shutdown_media != active {
            self.can.shutdown_media = active;
            out.push(HostMessage::ShutdownMedia { active });
        }
    }

    fn set_electrical_network(&mut self, net: ElectricalNetwork, out: &mut Vec<HostMessage>) {
        if self.can.electrical_network != net {
            self.can.electrical_network = net;
            out.push(HostMessage::ElectricalNetwork(net));
        }
    }

    /// Toggles the BSI's display blackout request (`BLACK_PANEL` in CAN `0x036` bit 27) when
    /// ignition is on. Pressing once blanks the touchscreen; pressing again clears the bit and
    /// wakes the touchscreen, matching the car's steering-wheel dark-screen button.
    pub fn toggle_black_panel(&mut self) -> BsiUpdate {
        if !self.can.is_ignition_on() {
            return BsiUpdate::default();
        }
        let mut update = BsiUpdate::default();
        self.set_black_panel(!self.can.black_panel, &mut update.messages);
        update
    }

    fn set_black_panel(&mut self, active: bool, out: &mut Vec<HostMessage>) {
        if self.can.black_panel != active {
            self.can.black_panel = active;
            out.push(HostMessage::BlackPanel { active });
        }
    }

    fn set_radio_toggle(&mut self, active: bool, out: &mut Vec<HostMessage>) {
        if self.can.radio_toggle != active {
            self.can.radio_toggle = active;
            out.push(HostMessage::RadioToggle { active });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::LimitCruise;

    #[test]
    fn clock_follows_bus_wake_and_sleep_without_replaying_missed_ticks() {
        let mut bsi = Bsi::default();
        let now = Instant::now();
        let utc = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        let sample = || (utc, 3600);
        assert_eq!(bsi.clock(now, sample), None);
        bsi.switch_ignition(true, now);
        assert_eq!(bsi.clock(now, sample), Some(HostMessage::Clock([0x9b, 1, 1, 0, 59, 0, 0, 0])));
        assert_eq!(bsi.deadline(), Some(now + CLOCK_PERIOD));
        assert_eq!(bsi.clock(now, sample), None);
        let later = now + Duration::from_secs(5);
        assert_eq!(
            bsi.clock(later, || (utc + CLOCK_PERIOD, 3600)),
            Some(HostMessage::Clock([0x9b, 1, 1, 1, 0, 0, 0, 0]))
        );
        assert_eq!(bsi.deadline(), Some(later + CLOCK_PERIOD));
        bsi.on_power_off(later);
        assert_eq!(bsi.deadline(), None);
        assert_eq!(bsi.clock(later + CLOCK_PERIOD, sample), None);
    }

    #[test]
    fn summer_and_winter_requests_survive_sync_repeats() {
        let mut bsi = Bsi::default();
        bsi.set_ignition(true);
        let now = Instant::now();
        let utc = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        let winter = [0x9b, 1, 1, 0, 59, 0, 0, 0];
        let summer = [0x9b, 1, 1, 1, 59, 0, 0, 0];
        let minute = DateTime::requested_minutes(&summer).unwrap();
        assert_eq!(bsi.requested_offset(minute, utc, 3600), Some(60));
        bsi.set_clock_offset(60);
        assert_eq!(bsi.clock(now, || (utc, 3600)), Some(HostMessage::Clock(summer)));
        assert_eq!(bsi.requested_offset(minute, utc + Duration::from_secs(180), 3600), None);
        for skew in [-1, 1] {
            assert_eq!(bsi.requested_offset(minute + skew, utc, 3600), None);
        }
        assert_eq!(bsi.requested_offset(minute - 60, utc, 3600), Some(0));
        bsi.set_clock_offset(0);
        assert_eq!(bsi.clock(now, || (utc, 3600)), Some(HostMessage::Clock(winter)));
    }

    #[test]
    fn reset_rejects_replayed_settings_but_accepts_a_new_time() {
        let mut bsi = Bsi::default();
        bsi.set_ignition(true);
        let utc = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        let minute = DateTime::requested_minutes(&[0x9b, 1, 1, 0, 59, 0, 0, 0]).unwrap();
        assert_eq!(bsi.requested_offset(minute, utc, 0), Some(60));
        bsi.set_clock_offset(60);
        bsi.set_clock_offset(0);
        assert_eq!(bsi.requested_offset(minute, utc, 0), None);
        assert_eq!(bsi.requested_offset(minute + 5, utc, 0), Some(65));
    }

    #[test]
    fn invalid_clock_retries_on_the_next_second() {
        let mut bsi = Bsi::default();
        bsi.set_ignition(true);
        let now = Instant::now();
        assert_eq!(bsi.clock(now, || (SystemTime::UNIX_EPOCH, 0)), None);
        assert_eq!(bsi.deadline(), Some(now + CLOCK_PERIOD));
    }

    fn panel(key: PanelKey, action: KeyAction) -> InputEvent {
        InputEvent::Key { key: Key::Panel(key), action }
    }

    #[test]
    fn ignition_off_arms_sleep_timer_from_bsi_inputs_alone() {
        let t0 = Instant::now();
        let mut bsi = Bsi::default();
        assert!(!bsi.can().is_ignition_on());
        assert!(!bsi.can().life_phase.is_awake());

        assert_eq!(
            bsi.switch_ignition(true, t0),
            BsiUpdate {
                messages: vec![
                    HostMessage::LifePhase(LifePhase::Normal),
                    HostMessage::Ignition(Ignition::On),
                ],
                demand: Some(PowerDemand::Boot),
            }
        );
        assert!(bsi.can().is_ignition_on() && bsi.can().life_phase.is_awake());

        assert_eq!(
            bsi.switch_ignition(false, t0),
            BsiUpdate {
                messages: vec![HostMessage::Ignition(Ignition::Off)],
                demand: Some(PowerDemand::CancelUnstarted { sleep_bus: true }),
            }
        );
        assert_eq!(bsi.sleep_remaining(t0), Some(SLEEP_DELAY_UNLOCKED));
        assert_eq!(bsi.economy_remaining(t0), Some(ECONOMY_TIMEOUT));

        let t_sleep = t0 + SLEEP_DELAY_UNLOCKED;
        assert!(bsi.wants_unit());
        assert_eq!(
            bsi.tick(t_sleep),
            BsiUpdate {
                messages: vec![HostMessage::LifePhase(LifePhase::SwitchToStandby)],
                demand: None,
            }
        );
        assert!(bsi.can().life_phase.is_awake());
        assert!(!bsi.wants_unit());
        assert_eq!(
            bsi.tick(t_sleep + SWITCH_TO_STANDBY_PULSE),
            BsiUpdate {
                messages: vec![HostMessage::LifePhase(LifePhase::Standby)],
                demand: Some(PowerDemand::CancelUnstarted { sleep_bus: false }),
            }
        );
        assert!(!bsi.wants_unit());
    }

    #[test]
    fn door_and_central_lock_assert_dmd_extinction_media_and_shorten_sleep_delay() {
        let t0 = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t0);
        bsi.switch_ignition(false, t0);

        assert_eq!(
            bsi.set_driver_door(true, t0 + Duration::from_secs(5)).messages,
            [HostMessage::ShutdownMedia { active: true }]
        );
        assert!(bsi.set_driver_door(false, t0 + Duration::from_secs(10)).messages.is_empty());
        assert!(bsi.can().shutdown_media);

        let t_lock = t0 + Duration::from_secs(15);
        assert!(bsi.set_locked(true, t_lock).messages.is_empty());
        assert!(bsi.can().shutdown_media);
        assert_eq!(bsi.sleep_remaining(t_lock), Some(SLEEP_DELAY_LOCKED));

        let t_asleep = t_lock + SLEEP_DELAY_LOCKED + SWITCH_TO_STANDBY_PULSE;
        bsi.tick(t_lock + SLEEP_DELAY_LOCKED);
        bsi.tick(t_asleep);
        assert!(!bsi.can().life_phase.is_awake());
        assert_eq!(
            bsi.set_driver_door(true, t_asleep),
            BsiUpdate {
                messages: vec![HostMessage::LifePhase(LifePhase::Wakeup)],
                demand: Some(PowerDemand::Boot),
            }
        );
        assert_eq!(
            bsi.tick(t_asleep + WAKEUP_PULSE).messages,
            [HostMessage::LifePhase(LifePhase::Normal)]
        );
        assert_eq!(
            bsi.switch_ignition(true, t_asleep + Duration::from_secs(2)).messages,
            [HostMessage::ShutdownMedia { active: false }, HostMessage::Ignition(Ignition::On)]
        );
        assert!(!bsi.can().shutdown_media);
    }

    #[test]
    fn economy_budget_is_cumulative_across_parked_wakes_and_resets_on_ignition() {
        let t0 = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t0);
        bsi.switch_ignition(false, t0);

        let t_sleep = t0 + Duration::from_secs(28 * 60);
        bsi.on_power_off(t_sleep);
        assert_eq!(bsi.economy_remaining(t_sleep), None);
        assert!(bsi.tick(t_sleep + ECONOMY_TIMEOUT).messages.is_empty());

        let t_wake = t_sleep + Duration::from_secs(3600);
        bsi.set_driver_door(true, t_wake);
        assert_eq!(bsi.economy_remaining(t_wake), Some(Duration::from_secs(2 * 60)));

        let t_eco = t_wake + Duration::from_secs(2 * 60);
        assert_eq!(
            bsi.tick(t_eco).messages,
            [
                HostMessage::LifePhase(LifePhase::Normal),
                HostMessage::ElectricalNetwork(ElectricalNetwork::Economy),
            ]
        );
        assert!(bsi.can().electrical_network.is_economy());

        assert_eq!(
            bsi.switch_ignition(true, t_eco + Duration::from_secs(5)).messages,
            [
                HostMessage::ElectricalNetwork(ElectricalNetwork::Normal),
                HostMessage::Ignition(Ignition::On),
            ]
        );
        assert!(!bsi.can().electrical_network.is_economy());
        let t_off2 = t_eco + Duration::from_secs(10);
        bsi.switch_ignition(false, t_off2);
        assert_eq!(bsi.economy_remaining(t_off2), Some(ECONOMY_TIMEOUT));
    }

    #[test]
    fn power_save_triggers_after_thirty_minutes_of_accessory_use_and_clears_on_ignition() {
        use nac_vuc::controller::{Action, Vuc};
        use nac_vuc::cuse_device::DeviceEvent;
        use nac_vuc::devices::VucDevice;
        use nac_vuc::power::POPUP_DURATION;
        use nac_vuc::protocol::GuestMessage;
        use nac_vuc::sys::{AppMode, Popup};

        let t0 = Instant::now();
        let mut bsi = Bsi::default();
        let mut vuc = Vuc::new(t0);
        let ready = DeviceEvent::Wrote { handle: 1, frame: vec![0xc1, 0x00, 0, 0, 0, 0] };
        let reached =
            |mode: AppMode| DeviceEvent::Wrote { handle: 1, frame: vec![0xc1, 0x03, mode.code()] };
        let hmi_ready = DeviceEvent::Wrote { handle: 1, frame: vec![0xc1, 0x0f, 0x01] };

        // Start engine and bring VUC into UserOn with HMI ready.
        bsi.switch_ignition(true, t0);
        vuc.host_message(&bsi.sync_message(), t0);
        vuc.device_event(VucDevice::Sys, &ready, t0);
        vuc.device_event(VucDevice::Sys, &reached(AppMode::UserOn), t0);
        vuc.device_event(VucDevice::Sys, &hmi_ready, t0);

        // Switch ignition off and keep radio active via knob/after-run while re-arming bus sleep
        // periodically so the bus stays awake for the full 30-minute accessory window.
        for msg in bsi.switch_ignition(false, t0).messages {
            vuc.host_message(&msg, t0);
        }
        vuc.device_event(VucDevice::Sys, &reached(AppMode::VisualOff), t0);
        for msg in bsi.press_power_knob(t0).messages {
            vuc.host_message(&msg, t0);
        }
        vuc.device_event(VucDevice::Sys, &reached(AppMode::UserOn), t0);

        for step in 1..15u64 {
            let t = t0 + Duration::from_secs(step * 120);
            assert!(bsi.tick(t).messages.is_empty());
            // Re-arm the bus sleep timer so the bus stays awake across the full 30-minute window.
            for msg in bsi.set_locked(true, t).messages {
                vuc.host_message(&msg, t);
            }
            for msg in bsi.set_locked(false, t).messages {
                vuc.host_message(&msg, t);
            }
            assert!(!bsi.can().electrical_network.is_economy());
        }

        // One second before 30 minutes: still normal.
        let t_before = t0 + ECONOMY_TIMEOUT - Duration::from_secs(1);
        assert!(bsi.tick(t_before).messages.is_empty());
        assert!(!bsi.can().electrical_network.is_economy());
        assert_eq!(bsi.economy_remaining(t_before), Some(Duration::from_secs(1)));

        // At 30 minutes: BSI enters power save automatically, VUC shows pop-up then VisualOff.
        let t_limit = t0 + ECONOMY_TIMEOUT;
        let msgs = bsi.tick(t_limit).messages;
        assert_eq!(msgs, [HostMessage::ElectricalNetwork(ElectricalNetwork::Economy)]);
        assert!(bsi.can().electrical_network.is_economy());
        assert_eq!(bsi.economy_remaining(t_limit), None);

        let actions = vuc.host_message(&msgs[0], t_limit);
        assert!(
            actions
                .contains(&Action::Host(GuestMessage::Popup { popup: Popup::ModeEco, open: true }))
        );
        let after_popup = vuc.timer(t_limit + POPUP_DURATION);
        assert!(
            after_popup.contains(&Action::Host(GuestMessage::Popup {
                popup: Popup::ModeEco,
                open: false
            }))
        );
        assert!(after_popup.contains(&Action::Host(GuestMessage::Mode(AppMode::VisualOff))));
        vuc.device_event(VucDevice::Sys, &reached(AppMode::VisualOff), t_limit + POPUP_DURATION);

        // Starting the engine leaves power save, resets the 30-minute budget, and wakes UserOn.
        let t_start = t_limit + POPUP_DURATION + Duration::from_secs(5);
        let wake_msgs = bsi.switch_ignition(true, t_start).messages;
        assert!(wake_msgs.contains(&HostMessage::ElectricalNetwork(ElectricalNetwork::Normal)));
        assert!(!bsi.can().electrical_network.is_economy());
        let mut wake_actions = Vec::new();
        for msg in wake_msgs {
            wake_actions.extend(vuc.host_message(&msg, t_start));
        }
        assert!(wake_actions.contains(&Action::Host(GuestMessage::Mode(AppMode::UserOn))));

        // Manual override still enters and clears power save immediately for testing.
        let t_manual = t_start + Duration::from_secs(1);
        assert_eq!(
            bsi.set_economy_mode(true, t_manual).messages,
            [HostMessage::ElectricalNetwork(ElectricalNetwork::Economy)]
        );
        assert!(bsi.can().electrical_network.is_economy());
        assert_eq!(
            bsi.set_economy_mode(false, t_manual).messages,
            [HostMessage::ElectricalNetwork(ElectricalNetwork::Normal)]
        );
        assert!(!bsi.can().electrical_network.is_economy());
    }

    #[test]
    fn power_knob_wakes_parked_bus_and_carries_radio_toggle_level_in_snapshot() {
        let t0 = Instant::now();
        let mut bsi = Bsi::default();
        assert!(!bsi.can().radio_toggle);
        assert_eq!(
            bsi.press_power_knob(t0),
            BsiUpdate {
                messages: vec![
                    HostMessage::LifePhase(LifePhase::Wakeup),
                    HostMessage::RadioToggle { active: true },
                ],
                demand: Some(PowerDemand::Boot),
            }
        );
        assert!(bsi.can().radio_toggle);
        assert_eq!(bsi.can().life_phase, LifePhase::Wakeup);
        assert_eq!(bsi.sleep_remaining(t0), Some(SLEEP_DELAY_LOCKED));
        assert_eq!(bsi.economy_remaining(t0), Some(ECONOMY_TIMEOUT));
        // Unlocking extends the sleep delay from locked (60 s) to unlocked (180 s).
        bsi.set_locked(false, t0);
        assert_eq!(bsi.sleep_remaining(t0), Some(SLEEP_DELAY_UNLOCKED));

        assert_eq!(
            bsi.sync_message(),
            HostMessage::Bsi {
                life_phase: LifePhase::Wakeup,
                ignition: Ignition::Off,
                shutdown_media: false,
                electrical_network: ElectricalNetwork::Normal,
                radio_toggle: true,
            }
        );
        assert_eq!(
            bsi.press_power_knob(t0),
            BsiUpdate { messages: vec![HostMessage::RadioToggle { active: false }], demand: None }
        );
        assert_eq!(
            bsi.tick(t0 + WAKEUP_PULSE).messages,
            [HostMessage::LifePhase(LifePhase::Normal)]
        );
    }

    #[test]
    fn radio_toggle_ignores_ignition_on_presses_and_resets_after_ignition_on() {
        let t0 = Instant::now();
        let mut bsi = Bsi::default();

        // Parked knob wake flips radio_toggle to true.
        bsi.press_power_knob(t0);
        assert!(bsi.can().radio_toggle);

        // Turning ignition ON clears radio_toggle after Ignition::On.
        assert_eq!(
            bsi.switch_ignition(true, t0).messages,
            [
                HostMessage::LifePhase(LifePhase::Normal),
                HostMessage::Ignition(Ignition::On),
                HostMessage::RadioToggle { active: false },
            ]
        );
        assert!(!bsi.can().radio_toggle);

        // Pressing the power knob while ignition is ON does not flip radio_toggle.
        assert_eq!(bsi.press_power_knob(t0), BsiUpdate::default());
        assert!(!bsi.can().radio_toggle);
    }

    #[test]
    fn parked_wake_polarity_survives_sleep_and_power_off_cycles() {
        use nac_vuc::controller::{Action, Vuc};
        use nac_vuc::cuse_device::DeviceEvent;
        use nac_vuc::devices::VucDevice;
        use nac_vuc::protocol::GuestMessage;
        use nac_vuc::sys::AppMode;

        let boot_mode = |snapshot: HostMessage, now: Instant| {
            let mut vuc = Vuc::new(now);
            vuc.host_message(&snapshot, now);
            let ready = DeviceEvent::Wrote { handle: 1, frame: vec![0xc1, 0x00, 0, 0, 0, 0] };
            vuc.device_event(VucDevice::Sys, &ready, now)
                .into_iter()
                .find_map(|action| match action {
                    Action::Host(GuestMessage::Mode(mode)) => Some(mode),
                    _ => None,
                })
                .expect("VUC must request a mode on SocReady")
        };

        let t0 = Instant::now();
        let mut bsi = Bsi::default();

        // 1. Parked knob wake -> boots UserOn, then locked bus sleeps -> radio_toggle clears at Standby.
        bsi.press_power_knob(t0);
        assert_eq!(boot_mode(bsi.sync_message(), t0), AppMode::UserOn);
        let t1 = t0 + WAKEUP_PULSE;
        bsi.tick(t1);
        let t_sleep = t0 + SLEEP_DELAY_LOCKED;
        bsi.tick(t_sleep);
        let t_standby = t_sleep + SWITCH_TO_STANDBY_PULSE;
        bsi.tick(t_standby);
        assert!(!bsi.can().radio_toggle);

        // 2. Next parked door wake -> boots silently into VisualOff (not UserOn).
        bsi.set_driver_door(true, t_standby);
        assert_eq!(boot_mode(bsi.sync_message(), t_standby), AppMode::VisualOff);
        bsi.on_power_off(t_standby + Duration::from_secs(5));

        // 3. Another parked knob wake -> boots into UserOn, then hard power-off -> next knob wake
        //    still boots into UserOn (not VisualOff).
        let t2 = t_standby + Duration::from_secs(10);
        bsi.press_power_knob(t2);
        assert_eq!(boot_mode(bsi.sync_message(), t2), AppMode::UserOn);
        bsi.on_power_off(t2 + Duration::from_secs(5));
        let t3 = t2 + Duration::from_secs(10);
        bsi.press_power_knob(t3);
        assert_eq!(boot_mode(bsi.sync_message(), t3), AppMode::UserOn);
    }

    #[test]
    fn holding_start_stop_while_parked_never_cuts_power() {
        let (mut bsi, now) = (Bsi::default(), Instant::now());
        let later = |secs| now + Duration::from_secs(secs);
        let start_stop = |action| panel(PanelKey::StartStop, action);

        bsi.apply(&start_stop(KeyAction::Press), now);
        assert!(bsi.can().is_ignition_on());
        assert_eq!(bsi.tick(later(10)).demand, None);
        bsi.apply(&start_stop(KeyAction::Release), later(10));

        // Switching ignition off and holding START/STOP for 3 s or 10 s emits no power cut.
        let off = bsi.apply(&start_stop(KeyAction::Press), later(20));
        assert!(!bsi.can().is_ignition_on());
        assert_eq!(off.demand, Some(PowerDemand::CancelUnstarted { sleep_bus: true }));
        for held_secs in [3, 5, 10] {
            assert_eq!(bsi.tick(later(20 + held_secs)).demand, None);
        }
        bsi.apply(&start_stop(KeyAction::Release), later(30));
        assert!(bsi.can().life_phase.is_awake(), "comfort bus stays in normal after-run");
    }

    #[test]
    fn disconnecting_and_reconnecting_battery_kills_electrical_state_and_restores_cold_start() {
        let (mut bsi, now) = (Bsi::default(), Instant::now());
        assert!(bsi.battery_connected());

        bsi.switch_ignition(true, now);
        bsi.apply(&panel(PanelKey::Hazard, KeyAction::Press), now);
        bsi.toggle_black_panel();
        assert!(bsi.can().is_ignition_on());
        assert!(bsi.hazard());
        assert!(bsi.can().black_panel);
        assert_eq!(bsi.upper_display(), UpperDisplay::Cluster);

        // Disconnecting battery kills all electrical state immediately.
        bsi.disconnect_battery();
        assert!(!bsi.battery_connected());
        assert!(!bsi.can().is_ignition_on());
        assert_eq!(bsi.can().life_phase, LifePhase::Standby);
        assert!(!bsi.hazard());
        assert!(!bsi.can().black_panel);
        assert!(!bsi.wants_unit());
        assert_eq!(bsi.upper_display(), UpperDisplay::Dark);
        assert_eq!(bsi.deadline(), None);

        // All electrical controls are inert while disconnected; mechanical door and LIMIT/0/CRUISE
        // latch still move without waking the bus.
        let t1 = now + Duration::from_secs(5);
        assert_eq!(
            bsi.apply(&panel(PanelKey::StartStop, KeyAction::Press), t1),
            BsiUpdate::default()
        );
        assert_eq!(bsi.apply(&panel(PanelKey::Hazard, KeyAction::Press), t1), BsiUpdate::default());
        assert_eq!(bsi.set_locked(false, t1), BsiUpdate::default());
        assert_eq!(bsi.set_economy_mode(true, t1), BsiUpdate::default());
        assert_eq!(bsi.press_power_knob(t1), BsiUpdate::default());
        assert_eq!(bsi.set_driver_door(true, t1), BsiUpdate::default());
        assert!(bsi.driver_door_open(), "mechanical door latch still moves");
        assert_eq!(
            bsi.apply(&InputEvent::LimitCruise(crate::events::LimitCruise::Limit), t1),
            BsiUpdate::default()
        );
        assert_eq!(bsi.upper_display(), UpperDisplay::Dark);
        assert!(!bsi.can().is_ignition_on());

        // Reconnecting restores parked Standby so normal cold-start works via START/STOP, and the
        // mechanical LIMIT latch position moved while disconnected is reflected once ignition is on.
        bsi.reconnect_battery();
        assert!(bsi.battery_connected());
        assert_eq!(bsi.upper_display(), UpperDisplay::Dark);
        assert!(!bsi.wants_unit());
        let boot = bsi.apply(&panel(PanelKey::StartStop, KeyAction::Press), t1);
        assert_eq!(boot.demand, Some(PowerDemand::Boot));
        assert!(bsi.can().is_ignition_on());
        assert_eq!(bsi.upper_display(), UpperDisplay::Cluster);
        assert_eq!(
            bsi.regulation().display().map(|d| d.mode),
            Some(RegulationMode::Limit),
            "mechanical LIMIT roller position stays in sync across battery disconnect"
        );
    }

    #[test]
    fn key_fob_unlock_prewakes_silently_and_lock_is_ignored_with_ignition_on() {
        use nac_vuc::controller::{Action, Vuc};
        use nac_vuc::cuse_device::DeviceEvent;
        use nac_vuc::devices::VucDevice;
        use nac_vuc::protocol::GuestMessage;
        use nac_vuc::sys::AppMode;

        let t0 = Instant::now();
        let mut bsi = Bsi::default();
        assert!(bsi.locked(), "default session starts parked and centrally locked");
        assert!(!bsi.can().life_phase.is_awake());
        assert_eq!(bsi.upper_display(), UpperDisplay::Dark);

        let fob = |button, action| InputEvent::Key { key: Key::KeyFob(button), action };
        // Unlock wakes the bus, requests a boot, shows PreStart, and boots the VUC in VisualOff.
        let unlock = bsi.apply(&fob(KeyFobButton::Unlock, KeyAction::Press), t0);
        assert!(!bsi.locked());
        assert_eq!(unlock.demand, Some(PowerDemand::Boot));
        assert_eq!(unlock.messages, [HostMessage::LifePhase(LifePhase::Wakeup)]);
        assert_eq!(bsi.upper_display(), UpperDisplay::PreStart);

        let mut vuc = Vuc::new(t0);
        assert_eq!(
            vuc.host_message(&bsi.sync_message(), t0),
            [Action::Host(GuestMessage::Mode(AppMode::VisualOff))]
        );
        let ready = DeviceEvent::Wrote { handle: 1, frame: vec![0xc1, 0x00, 0, 0, 0, 0] };
        assert!(
            vuc.device_event(VucDevice::Sys, &ready, t0)
                .contains(&Action::Host(GuestMessage::Mode(AppMode::VisualOff)))
        );

        // Pressing START transitions cleanly to UserOn; pressing Lock while ignition is on is a
        // no-op (does not lock, emit CAN frames, or arm bus sleep).
        let t1 = t0 + Duration::from_secs(5);
        bsi.switch_ignition(true, t1);
        assert!(!bsi.locked());
        assert_eq!(bsi.apply(&fob(KeyFobButton::Lock, KeyAction::Press), t1), BsiUpdate::default());
        assert!(!bsi.locked(), "locking while ignition is on must do nothing");
        assert_eq!(bsi.sleep_remaining(t1), None);

        // Switching ignition off then pressing Lock locks the car, asserts DMD_EXTINCTION_MEDIA,
        // and schedules the 60 s locked bus sleep.
        let t2 = t1 + Duration::from_secs(5);
        bsi.switch_ignition(false, t2);
        let lock = bsi.apply(&fob(KeyFobButton::Lock, KeyAction::Press), t2);
        assert!(bsi.locked());
        assert_eq!(lock.messages, [HostMessage::ShutdownMedia { active: true }]);
        assert_eq!(bsi.sleep_remaining(t2), Some(SLEEP_DELAY_LOCKED));

        // Unlocking during SwitchToStandby (even if already unlocked) cancels standby back to Normal.
        let t_sw = t2 + SLEEP_DELAY_LOCKED;
        bsi.tick(t_sw);
        assert_eq!(bsi.can().life_phase, LifePhase::SwitchToStandby);
        let cancel = bsi.apply(&fob(KeyFobButton::Unlock, KeyAction::Press), t_sw);
        assert!(!bsi.locked());
        assert_eq!(bsi.can().life_phase, LifePhase::Normal);
        assert_eq!(cancel.messages, [HostMessage::LifePhase(LifePhase::Normal)]);
        assert_eq!(bsi.sleep_remaining(t_sw), Some(SLEEP_DELAY_UNLOCKED));
        let t_sw2 = t_sw + SLEEP_DELAY_UNLOCKED;
        bsi.tick(t_sw2);
        assert_eq!(bsi.can().life_phase, LifePhase::SwitchToStandby);
        let cancel_unlocked = bsi.apply(&fob(KeyFobButton::Unlock, KeyAction::Press), t_sw2);
        assert_eq!(bsi.can().life_phase, LifePhase::Normal);
        assert_eq!(cancel_unlocked.messages, [HostMessage::LifePhase(LifePhase::Normal)]);

        // After the bus sleeps while unlocked, pressing Unlock on the fob still wakes the sleeping
        // bus into silent pre-wake.
        let t_sleep2 = t_sw2 + SLEEP_DELAY_UNLOCKED + SWITCH_TO_STANDBY_PULSE;
        bsi.tick(t_sw2 + SLEEP_DELAY_UNLOCKED);
        bsi.tick(t_sleep2);
        assert!(!bsi.locked());
        assert!(!bsi.can().life_phase.is_awake());
        assert_eq!(bsi.upper_display(), UpperDisplay::Dark);
        let rewake = bsi.apply(&fob(KeyFobButton::Unlock, KeyAction::Press), t_sleep2);
        assert_eq!(rewake.demand, Some(PowerDemand::Boot));
        assert_eq!(rewake.messages, [HostMessage::LifePhase(LifePhase::Wakeup)]);
    }

    #[test]
    fn battery_disconnect_and_machine_stop_park_motion_while_preserving_car_counters() {
        let mut t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);
        bsi.apply_driving(DrivingCommand::Fuel(42), t);
        bsi.shift(GearSelector::Drive, t).unwrap();
        bsi.apply_driving(DrivingCommand::Pedals { gas: 60.0, brake: 0.0 }, t);
        bsi.apply_driving(DrivingCommand::Steering(Some(90)), t);
        for _ in 0..500 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert!(bsi.can().speed_kmh() > 80);
        let odo_before = bsi.can().odometer;
        let trip_before = bsi.can().trip;
        let state_before = bsi.can().driving_state();
        assert!(odo_before > 100_000);
        assert!(trip_before >= 10);

        // Machine stop returns moving car cleanly to parked while preserving car-owned counters.
        bsi.on_machine_stopped(t);
        assert_eq!(bsi.can().speed, 0);
        assert_eq!(bsi.can().gear, nac_vuc::can::Gear::Park);
        assert!(bsi.can().handbrake);
        assert_eq!(bsi.dynamics().inputs().gear_selector, GearSelector::Park);
        assert_eq!(bsi.dynamics().inputs().steering_deg, 0.0);
        assert_eq!(bsi.can().odometer, odo_before, "odometer belongs to the car across stop");
        assert_eq!(bsi.can().trip, trip_before, "trip belongs to the car across stop");
        let after_stop = bsi.can().driving_state();
        assert_eq!(after_stop.telemetry.fuel_level_pct, 42);
        assert_eq!(after_stop.telemetry.trip1, state_before.telemetry.trip1);
        assert_eq!(after_stop.telemetry.trip2, state_before.telemetry.trip2);

        // Drive again, then disconnect battery -> parks motion with 0 V / 0 rpm, keeps counters.
        bsi.shift(GearSelector::Drive, t).unwrap();
        bsi.apply_driving(DrivingCommand::Pedals { gas: 50.0, brake: 0.0 }, t);
        for _ in 0..50 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert!(bsi.can().speed_kmh() > 25);
        let odo_before_cut = bsi.can().odometer;
        bsi.disconnect_battery();
        assert_eq!(bsi.can().speed, 0);
        assert_eq!(bsi.can().gear, nac_vuc::can::Gear::Park);
        assert!(bsi.can().handbrake);
        assert_eq!(bsi.can().odometer, odo_before_cut);
        assert_eq!(bsi.can().driving_state().telemetry.fuel_level_pct, 42);
        assert_eq!(bsi.can().driving_state().telemetry.battery_voltage_dv, 0);
        assert_eq!(bsi.can().driving_state().telemetry.rpm, 0);
    }

    #[test]
    fn untouched_parked_state_survives_noop_park_shift_and_trip_resets() {
        let t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);
        let baseline = bsi.can().frames();
        assert!(!bsi.can().has_been_driven);

        // Pressing P while already in P changes nothing and keeps untouched parked frames.
        let noop = bsi.shift(GearSelector::Park, t).unwrap();
        assert!(noop.messages.is_empty());
        assert!(!bsi.can().has_been_driven);
        assert_eq!(bsi.can().frames(), baseline);

        // CAN 0x1A9 Trip 1/2 resets while untouched keep has_been_driven == false and exact baseline.
        let r1 = bsi.apply_driving(DrivingCommand::ResetTrip(Trip::One), t);
        let r2 = bsi.apply_driving(DrivingCommand::ResetTrip(Trip::Two), t);
        assert!(r1.messages.is_empty() && r2.messages.is_empty());
        assert!(!bsi.can().has_been_driven);
        assert_eq!(bsi.can().frames(), baseline);
    }

    #[test]
    fn refused_shifts_at_speed_never_advance_time_or_wheel_ticks() {
        let mut t = Instant::now();
        let mut clean = Bsi::default();
        let mut spammed = Bsi::default();
        for b in [&mut clean, &mut spammed] {
            b.switch_ignition(true, t);
            b.shift(GearSelector::Drive, t).unwrap();
            b.apply_driving(DrivingCommand::Pedals { gas: 100.0, brake: 0.0 }, t);
        }
        // Accelerate both to 100 km/h identically.
        for _ in 0..150 {
            t += DRIVING_TICK;
            clean.tick(t);
            spammed.tick(t);
        }
        assert!(clean.can().speed_kmh() >= 95);

        // Hammer refused Park shifts every 10 ms between normal 100 ms ticks on `spammed`.
        for _ in 0..20 {
            for sub in 1..10 {
                let sub_t = t + Duration::from_millis(sub * 10);
                assert_eq!(
                    spammed.shift(GearSelector::Park, sub_t),
                    Err(ShiftRejected::MovingIntoPark)
                );
            }
            t += DRIVING_TICK;
            clean.tick(t);
            spammed.tick(t);
        }
        assert_eq!(
            spammed.can().driving_state(),
            clean.can().driving_state(),
            "refused shifts must not double-count elapsed time or skew wheel ticks"
        );
    }

    #[test]
    fn cruise_and_limiter_never_drive_off_from_parked_and_regulate_when_moving() {
        let mut t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);

        // Set cruise to 90 km/h while parked, then shift to D: car must NOT drive off by itself.
        bsi.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), t);
        bsi.apply(
            &InputEvent::Key {
                key: Key::Wheel(WheelButton::CruiseMemory),
                action: KeyAction::Press,
            },
            t,
        );
        bsi.shift(GearSelector::Drive, t).unwrap();
        for _ in 0..50 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert!(
            bsi.can().speed_kmh() <= 10,
            "parked cruise must only allow D creep, never launch to 90 km/h (got {})",
            bsi.can().speed_kmh()
        );

        // Accelerate manually past 40 km/h -> release pedals; cruise takes over at its memorized
        // speed (50 km/h), and '+' five times steps it to 55 km/h.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 80.0, brake: 0.0 }, t);
        for _ in 0..60 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 }, t);
        assert!(bsi.can().speed_kmh() >= 45);
        for _ in 0..5 {
            bsi.apply(
                &InputEvent::Key {
                    key: Key::Wheel(WheelButton::CruisePlus),
                    action: KeyAction::Press,
                },
                t,
            );
            bsi.apply(
                &InputEvent::Key {
                    key: Key::Wheel(WheelButton::CruisePlus),
                    action: KeyAction::Release,
                },
                t,
            );
        }
        let target_cruise = match bsi.regulation().display() {
            Some(RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Active(v),
            }) => v,
            other => panic!("expected active cruise, got {other:?}"),
        };
        for _ in 0..80 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert_eq!(bsi.can().speed_kmh(), u16::from(target_cruise));

        // Pause -> resumes cleanly while >= 40 km/h.
        let pause_ev =
            InputEvent::Key { key: Key::Wheel(WheelButton::CruisePause), action: KeyAction::Press };
        bsi.apply(&pause_ev, t);
        assert!(matches!(
            bsi.regulation().display(),
            Some(RegulationDisplay { status: RegulationStatus::Paused(_), .. })
        ));
        bsi.apply(&pause_ev, t);
        assert!(matches!(
            bsi.regulation().display(),
            Some(RegulationDisplay { status: RegulationStatus::Active(_), .. })
        ));

        // Braking to 0 pauses cruise; pressing resume at 0 must NOT launch.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 50.0 }, t);
        for _ in 0..100 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert_eq!(bsi.can().speed, 0);
        bsi.apply(&pause_ev, t);
        for _ in 0..50 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert_eq!(bsi.can().speed, 0, "resuming cruise at standstill must not launch the car");

        // Speed limiter caps manual gas pedal cleanly.
        bsi.apply(&InputEvent::LimitCruise(LimitCruise::Limit), t);
        bsi.apply(
            &InputEvent::Key {
                key: Key::Wheel(WheelButton::CruiseMemory),
                action: KeyAction::Press,
            },
            t,
        ); // 30 km/h
        bsi.apply(
            &InputEvent::Key {
                key: Key::Wheel(WheelButton::CruiseMemory),
                action: KeyAction::Press,
            },
            t,
        ); // 50 km/h
        bsi.apply_driving(DrivingCommand::Pedals { gas: 80.0, brake: 0.0 }, t);
        for _ in 0..120 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert_eq!(bsi.can().speed_kmh(), 50, "active limiter must cap manual gas pedal");
    }

    #[test]
    fn shift_interlock_manual_mode_and_brake_pulse() {
        let mut t = Instant::now();
        let mut bsi = Bsi::default();

        // Ignition off and battery disconnected reject shifts with structured reasons.
        assert_eq!(bsi.shift(GearSelector::Drive, t), Err(ShiftRejected::IgnitionOff));
        bsi.disconnect_battery();
        assert_eq!(bsi.shift(GearSelector::Drive, t), Err(ShiftRejected::BatteryDisconnected));
        bsi.reconnect_battery();
        bsi.switch_ignition(true, t);

        // Stationary P -> N pulses CAN brake switch on, then releases once SHIFT_BRAKE_SECS elapses.
        bsi.shift(GearSelector::Neutral, t).unwrap();
        assert!(bsi.can().driving_state().telemetry.brake);
        for _ in 0..5 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert!(!bsi.can().driving_state().telemetry.brake);

        // Accelerate forward above 5 km/h: D <-> M and D -> N work; P and R are refused.
        bsi.shift(GearSelector::Drive, t).unwrap();
        bsi.apply_driving(DrivingCommand::Pedals { gas: 50.0, brake: 0.0 }, t);
        for _ in 0..40 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert!(bsi.can().speed_kmh() > 20);
        assert_eq!(bsi.shift(GearSelector::Park, t), Err(ShiftRejected::MovingIntoPark));
        assert_eq!(
            bsi.shift(GearSelector::Reverse, t),
            Err(ShiftRejected::DirectionChangeWhileMoving)
        );
        bsi.shift(GearSelector::Manual, t).unwrap();
        assert!(matches!(bsi.can().gear, nac_vuc::can::Gear::Manual(_)));
        assert!(bsi.can().driving_state().telemetry.brake);
        bsi.shift(GearSelector::Drive, t).unwrap();
        assert!(matches!(bsi.can().gear, nac_vuc::can::Gear::Drive(_)));

        // Coasting forward in N still blocks P and R, while allowing D or M.
        bsi.shift(GearSelector::Neutral, t).unwrap();
        assert_eq!(bsi.shift(GearSelector::Park, t), Err(ShiftRejected::MovingIntoPark));
        assert_eq!(
            bsi.shift(GearSelector::Reverse, t),
            Err(ShiftRejected::DirectionChangeWhileMoving)
        );
        bsi.shift(GearSelector::Manual, t).unwrap();

        // Slow below 5 km/h -> R is allowed, then rolling in R blocks D/M/P even via N.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 50.0 }, t);
        for _ in 0..80 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert_eq!(bsi.can().speed, 0);
        bsi.shift(GearSelector::Reverse, t).unwrap();
        bsi.apply_driving(DrivingCommand::Pedals { gas: 40.0, brake: 0.0 }, t);
        for _ in 0..50 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert_eq!(bsi.shift(GearSelector::Park, t), Err(ShiftRejected::MovingIntoPark));
        assert_eq!(
            bsi.shift(GearSelector::Drive, t),
            Err(ShiftRejected::DirectionChangeWhileMoving)
        );
        assert_eq!(
            bsi.shift(GearSelector::Manual, t),
            Err(ShiftRejected::DirectionChangeWhileMoving)
        );
        bsi.shift(GearSelector::Neutral, t).unwrap();
        assert_eq!(
            bsi.shift(GearSelector::Drive, t),
            Err(ShiftRejected::DirectionChangeWhileMoving)
        );
        bsi.shift(GearSelector::Reverse, t).unwrap();
    }

    #[test]
    fn trip_reset_clears_selected_trip_only_and_ignition_cycle_restores_idle() {
        let mut t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);
        bsi.shift(GearSelector::Drive, t).unwrap();
        bsi.apply_driving(DrivingCommand::Pedals { gas: 60.0, brake: 0.0 }, t);
        for _ in 0..500 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        let before = bsi.can().driving_state();
        assert!(before.telemetry.trip1.distance_km >= 1);
        assert_eq!(before.telemetry.trip1.distance_km, before.telemetry.trip2.distance_km);

        // Reset Trip 1 mid-drive (even with elapsed dt since last tick): Trip 1 zeros cleanly.
        t += Duration::from_millis(50);
        bsi.apply_driving(DrivingCommand::ResetTrip(Trip::One), t);
        let after = bsi.can().driving_state();
        assert_eq!(after.telemetry.trip1.distance_km, 0);
        assert_eq!(bsi.can().trip, 0);
        assert_eq!(after.telemetry.trip2.distance_km, before.telemetry.trip2.distance_km);

        // Ignition off drops RPM to 0 and voltage to 12.4 V; ignition back on restores 875 RPM /
        // 14.2 V both locally on Bsi and on the emulated VUC via HostMessage::Ignition.
        let mut vuc = nac_vuc::controller::Vuc::new(t);
        vuc.host_message(&HostMessage::Driving(after), t);
        let off = bsi.switch_ignition(false, t);
        let parked_off = bsi.can().driving_state();
        assert_eq!(parked_off.telemetry.rpm, 0);
        assert_eq!(parked_off.telemetry.battery_voltage_dv, nac_vuc::can::IGNITION_OFF_VOLTAGE_DV);
        for msg in &off.messages {
            vuc.host_message(msg, t);
        }
        assert_eq!(vuc.vehicle().driving.rpm, 0);
        assert_eq!(vuc.vehicle().driving.battery_voltage_dv, nac_vuc::can::IGNITION_OFF_VOLTAGE_DV);

        let on = bsi.switch_ignition(true, t);
        let parked_on = bsi.can().driving_state();
        assert_eq!(parked_on.telemetry.rpm, nac_vuc::can::PARKED_IDLE_RPM);
        assert_eq!(parked_on.telemetry.battery_voltage_dv, nac_vuc::can::RUNNING_VOLTAGE_DV);
        for msg in &on.messages {
            vuc.host_message(msg, t);
        }
        assert_eq!(vuc.vehicle().driving.rpm, nac_vuc::can::PARKED_IDLE_RPM);
        assert_eq!(vuc.vehicle().driving.battery_voltage_dv, nac_vuc::can::RUNNING_VOLTAGE_DV);
    }

    #[test]
    fn steering_and_temperature_between_driving_ticks_send_no_extra_wheel_ticks() {
        use nac_vuc::controller::{Action, Vuc};
        use nac_vuc::cuse_device::DeviceEvent;
        use nac_vuc::devices::VucDevice;

        let is_wheel_ticks = |action: &Action| match action {
            Action::Send { device: VucDevice::Can, frame }
            | Action::SendPeriodic { device: VucDevice::Can, frame } => {
                (frame.starts_with(&[0x02, 0x01]) && frame.get(2..4) == Some(&[0x00, 0xe6]))
                    || (frame.starts_with(&[0x02, 0x03]) && frame.get(6..8) == Some(&[0x00, 0xe6]))
            }
            _ => false,
        };

        let mut t = Instant::now();
        let mut bsi = Bsi::default();
        let mut vuc = Vuc::new(t);
        let ready = DeviceEvent::Wrote { handle: 1, frame: vec![0x42, 0x00, 0, 0, 0, 1] };
        vuc.device_event(VucDevice::Can, &ready, t);

        bsi.switch_ignition(true, t);
        let shift = bsi.shift(GearSelector::Drive, t).unwrap();
        for msg in &shift.messages {
            vuc.host_message(msg, t);
        }
        bsi.apply_driving(DrivingCommand::Pedals { gas: 50.0, brake: 0.0 }, t);

        // Drive up to speed so ticks advance on every 100 ms tick and the VUC is time-synced.
        for _ in 0..80 {
            t += DRIVING_TICK;
            for msg in bsi.tick(t).messages {
                vuc.host_message(&msg, t);
            }
        }
        let ticks_at_prev = bsi.can().driving_state().telemetry.wheel_ticks_rl;

        // Mid-tick steering command AND outside-temperature update must send zero 0x0E6 frames.
        let mid = t + Duration::from_millis(50);
        let steer_update = bsi.apply_driving(DrivingCommand::Steering(Some(180)), mid);
        assert!(steer_update.messages.is_empty(), "steering while ticking must wait for next tick");
        assert_eq!(
            bsi.can().driving_state().telemetry.steering_decideg,
            1800,
            "local CAN snapshot still updates immediately for the UI"
        );
        let temp_actions = vuc.host_message(&HostMessage::OutsideTemperature(14), mid);
        assert!(
            !temp_actions.iter().any(is_wheel_ticks),
            "temperature change while time-synced must send no 0x0E6 frame"
        );

        // Next scheduled tick carries both the stepped wheel ticks and the new steering angle once.
        t += DRIVING_TICK;
        let tick_msgs = bsi.tick(t).messages;
        assert_eq!(tick_msgs.len(), 1);
        let HostMessage::Driving(sent) = tick_msgs[0] else {
            panic!("expected HostMessage::Driving, got {:?}", tick_msgs[0]);
        };
        assert_eq!(sent.telemetry.steering_decideg, 1800);
        assert_ne!(sent.telemetry.wheel_ticks_rl, ticks_at_prev);
        let vuc_actions = vuc.host_message(&tick_msgs[0], t);
        assert_eq!(vuc_actions.iter().filter(|a| is_wheel_ticks(a)).count(), 1);
    }

    #[test]
    fn driving_tick_substeps_in_whole_ticks_carries_remainder_and_emits_once() {
        let t0 = Instant::now();
        let mut stepped = Bsi::default();
        let mut batched = Bsi::default();
        for b in [&mut stepped, &mut batched] {
            b.switch_ignition(true, t0);
            b.shift(GearSelector::Drive, t0).unwrap();
            b.apply_driving(DrivingCommand::Pedals { gas: 60.0, brake: 0.0 }, t0);
        }

        // Five 100 ms ticks vs one 500 ms hidden-window heartbeat must yield identical physics
        // state while the batched call emits only ONE HostMessage::Driving.
        for i in 1..=5 {
            stepped.tick(t0 + DRIVING_TICK * i);
        }
        let batched_update = batched.tick(t0 + DRIVING_TICK * 5);
        assert_eq!(batched_update.messages.len(), 1);
        assert_eq!(batched.can().driving_state(), stepped.can().driving_state());

        // Remainder carry-over: ticking at +150 ms then +50 ms (= +200 ms total) runs 1 + 1 = 2
        // whole 100 ms steps, matching two clean 100 ms ticks.
        stepped.tick(t0 + DRIVING_TICK * 6);
        stepped.tick(t0 + DRIVING_TICK * 7);
        batched.tick(t0 + Duration::from_millis(650));
        batched.tick(t0 + Duration::from_millis(700));
        assert_eq!(batched.can().driving_state(), stepped.can().driving_state());
    }

    #[test]
    fn pedals_release_hands_back_to_cruise_while_brake_pauses_and_nobody_creeps_in_d() {
        let mut t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);
        bsi.shift(GearSelector::Drive, t).unwrap();
        bsi.apply_driving(DrivingCommand::Pedals { gas: 100.0, brake: 0.0 }, t);
        for _ in 0..80 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 }, t);
        let cruise_set = bsi.can().speed_kmh() as u8;
        assert!(cruise_set >= 60);

        // Engage cruise at current speed.
        bsi.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), t);
        bsi.apply(
            &InputEvent::Key {
                key: Key::Wheel(WheelButton::CruisePause),
                action: KeyAction::Press,
            },
            t,
        );
        assert!(matches!(
            bsi.regulation().display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Active(v),
            }) if v == cruise_set
        ));

        // Pressing gas overrides cruise while held, without pausing it.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 100.0, brake: 0.0 }, t);
        assert_eq!(bsi.dynamics().user_pedals(), Some((100.0, 0.0)));
        for _ in 0..50 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert!(
            bsi.can().speed_kmh() > u16::from(cruise_set) + 10,
            "gas overrides cruise while held"
        );
        assert!(matches!(
            bsi.regulation().display(),
            Some(RegulationDisplay { status: RegulationStatus::Active(v), .. }) if v == cruise_set
        ));

        // Releasing both pedals clears user_pedals -> cruise coasts back down (zero brake) to setpoint.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 }, t);
        assert_eq!(bsi.dynamics().user_pedals(), None);
        for _ in 0..200 {
            t += DRIVING_TICK;
            bsi.tick(t);
            assert_eq!(
                bsi.dynamics().brake_pedal(),
                0.0,
                "cruise coasts back down without braking"
            );
        }
        assert_eq!(
            bsi.can().speed_kmh(),
            u16::from(cruise_set),
            "cruise resumes seamlessly after coasting back down"
        );

        // Pressing brake pauses cruise; releasing brake leaves nobody active -> coasts to D creep.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 30.0 }, t);
        assert!(matches!(
            bsi.regulation().display(),
            Some(RegulationDisplay { status: RegulationStatus::Paused(v), .. }) if v == cruise_set
        ));
        for _ in 0..100 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        assert_eq!(bsi.can().speed, 0, "brake stops the car");

        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 }, t);
        assert_eq!(bsi.dynamics().user_pedals(), None);
        for _ in 0..40 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        let creep_kmh = bsi.dynamics().speed_mps() * 3.6;
        assert!(
            (4.0..=8.0).contains(&creep_kmh),
            "with cruise paused and nobody active, releasing brake creeps in D: {creep_kmh:.2}"
        );
    }

    #[test]
    fn speed_limiter_respects_brake_pedal_and_caps_gas_without_braking() {
        let mut t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);
        bsi.shift(GearSelector::Drive, t).unwrap();
        // Activate 50 km/h speed limiter (two CruiseMemory presses: 30 -> 50 km/h).
        bsi.apply(&InputEvent::LimitCruise(LimitCruise::Limit), t);
        for _ in 0..2 {
            bsi.apply(
                &InputEvent::Key {
                    key: Key::Wheel(WheelButton::CruiseMemory),
                    action: KeyAction::Press,
                },
                t,
            );
        }
        assert!(matches!(
            bsi.regulation().display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Limit,
                status: RegulationStatus::Active(50),
            })
        ));

        // Flooring gas at 80% accelerates smoothly up to 50 km/h and caps without flashing brake.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 80.0, brake: 0.0 }, t);
        for _ in 0..100 {
            t += DRIVING_TICK;
            bsi.tick(t);
            assert_eq!(bsi.dynamics().brake_pedal(), 0.0, "limiter never brakes on its own");
        }
        let capped = bsi.dynamics().speed_mps() * 3.6;
        assert!(
            (48.0..=51.0).contains(&capped),
            "speed limiter caps gas near 50 km/h: {capped:.2}"
        );

        // Pressing the brake pedal stops the car cleanly (limiter must not add gas!).
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 40.0 }, t);
        for _ in 0..80 {
            t += DRIVING_TICK;
            bsi.tick(t);
            assert_eq!(bsi.dynamics().gas_pedal(), 0.0, "brake pedal must not trigger limiter gas");
        }
        assert_eq!(bsi.can().speed, 0, "car stops cleanly under limiter + brake");
    }

    #[test]
    fn cruise_with_light_gas_keeps_cruise_speed_without_dropping_out() {
        let mut t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);
        bsi.shift(GearSelector::Drive, t).unwrap();
        bsi.apply_driving(DrivingCommand::Pedals { gas: 100.0, brake: 0.0 }, t);
        for _ in 0..80 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 }, t);
        let cruise_set = f64::from(bsi.can().speed_kmh());
        assert!(cruise_set >= 60.0);
        bsi.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), t);
        bsi.apply(
            &InputEvent::Key {
                key: Key::Wheel(WheelButton::CruisePause),
                action: KeyAction::Press,
            },
            t,
        );
        // Resting foot lightly on gas (5%) must never drag speed below cruise setpoint.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 5.0, brake: 0.0 }, t);
        for _ in 0..60 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        let kmh = bsi.dynamics().speed_mps() * 3.6;
        assert!(
            (cruise_set - 2.0..=cruise_set + 2.0).contains(&kmh),
            "light gas while on cruise keeps cruise speed ({cruise_set}): {kmh:.2}"
        );
    }

    #[test]
    fn noop_commands_preserve_untouched_parked_baseline() {
        let t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);
        assert!(!bsi.can().has_been_driven);

        // No-op commands while parked must not flip `has_been_driven` or emit Driving messages.
        for cmd in [
            DrivingCommand::Pedals { gas: 0.0, brake: 0.0 },
            DrivingCommand::Steering(None),
            DrivingCommand::GearUp,
            DrivingCommand::GearDown,
            DrivingCommand::Fuel(70),
        ] {
            let upd = bsi.apply_driving(cmd, t);
            assert!(upd.messages.is_empty(), "no-op {cmd:?} should emit nothing");
            assert!(!bsi.can().has_been_driven, "no-op {cmd:?} must keep parked baseline");
        }
    }

    #[test]
    fn brake_increase_stopping_clock_still_flushes_pending_can_state() {
        let mut t = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, t);
        bsi.shift(GearSelector::Drive, t).unwrap();
        // Hold 25% brake until the 0.5 s shift-brake pulse expires and the clock stops cleanly.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 25.0 }, t);
        for _ in 0..6 {
            t += DRIVING_TICK;
            bsi.tick(t);
        }
        // Release to 10% brake in D -> below hold threshold (12%), so the clock starts for creep.
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 10.0 }, t);
        // A CAN-visible change while ticking is deferred onto `pending_emit`.
        let deferred = bsi.apply_driving(DrivingCommand::Fuel(50), t);
        assert!(deferred.messages.is_empty(), "change while ticking must wait for next tick");
        // Immediately press 25% brake before the next tick (while still at 0 speed): stops the
        // clock (`Some -> None`) and must flush the pending fuel update to CAN right away.
        let upd = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 25.0 }, t);
        assert!(
            upd.messages
                .iter()
                .any(|m| matches!(m, HostMessage::Driving(s) if s.telemetry.fuel_level_pct == 50)),
            "stopping the clock at standstill must flush pending_emit to CAN: {:?}",
            upd.messages
        );
        // Verify no further tick needed while held stopped.
        t += DRIVING_TICK;
        assert!(bsi.tick(t).messages.is_empty());
    }
}
