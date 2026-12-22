//! [`Bsi`]'s driving-loop orchestration: gear shifts, non-gear controls, cruise/limiter coupling,
//! and fixed-tick stepping of [`VehicleDynamics`].
//!
//! Only the fixed tick (`step_driving_if_due`) advances simulation time; commands (`shift` and
//! `apply_driving`) only mutate inputs and schedule the clock in one place.

use std::time::Instant;

use nac_vuc::protocol::HostMessage;

use super::dynamics::{
    DRIVING_TICK, DrivingCommand, GearSelector, LongitudinalInput, MAX_STEP_SECS, ShiftRejected,
    VehicleDynamics, WheelGeometry,
};
use super::regulation::CRUISE_MIN_KMH;
use super::{Bsi, BsiUpdate, RegulationDisplay, RegulationMode, RegulationStatus};

/// Coupled stepping clock so a stale timestamp without an active `next_tick` is unrepresentable.
#[derive(Clone, Copy, Debug)]
pub(super) struct DrivingClock {
    pub(super) next_tick: Instant,
    /// A command updated driving state while the clock was already ticking; emit it on the next
    /// tick instead of sending an out-of-band `HostMessage::Driving` with unchanged wheel ticks.
    pub(super) pending_emit: bool,
}

impl Bsi {
    /// Pure vehicle dynamics state (single source of truth for motion, ticks, and OBC).
    pub const fn dynamics(&self) -> &VehicleDynamics {
        &self.dynamics
    }

    /// Updates coded rear wheel geometry without mutating vehicle coding.
    pub fn set_wheel_geometry(&mut self, geometry: WheelGeometry) {
        self.dynamics.set_geometry(geometry);
    }

    /// Resets geographic pose to parked at `place` for a fresh boot.
    pub fn set_origin(&mut self, place: crate::settings::Place) {
        self.dynamics.set_origin(place.parked());
    }

    /// Applies a gear change requested with the cockpit lever.
    /// A refused or no-op shift changes nothing (and preserves untouched parked CAN state).
    pub fn shift(&mut self, to: GearSelector, now: Instant) -> Result<BsiUpdate, ShiftRejected> {
        if !self.battery_connected {
            return Err(ShiftRejected::BatteryDisconnected);
        }
        if !self.can.is_ignition_on() {
            return Err(ShiftRejected::IgnitionOff);
        }
        if to == self.dynamics.inputs().gear_selector {
            return Ok(BsiUpdate::default());
        }
        self.dynamics.shift(to)?;
        if !to.is_forward() {
            self.regulation.pause_cruise();
        }
        Ok(BsiUpdate { messages: self.sync_driving_to_can(now), demand: None })
    }

    /// Applies one non-gear driving control or CAN `0x1A9` trip reset at `now`.
    /// No-op commands preserve the untouched parked baseline.
    pub fn apply_driving(&mut self, cmd: DrivingCommand, now: Instant) -> BsiUpdate {
        self.when_powered(|bsi| {
            if cmd.needs_ignition() && !bsi.can.is_ignition_on() {
                return BsiUpdate::default();
            }
            if matches!(cmd, DrivingCommand::TargetSpeed(_))
                || matches!(cmd, DrivingCommand::Pedals { brake, .. } if brake > 0.0)
            {
                bsi.regulation.pause_cruise();
            }
            if !bsi.dynamics.apply_command(cmd) {
                return BsiUpdate::default();
            }
            BsiUpdate { messages: bsi.sync_driving_to_can(now), demand: None }
        })
    }

    /// Returns moving vehicle state cleanly to parked while preserving cumulative car counters
    /// (odometer, Trip 1/2, wheel ticks, fuel level, and range average) and held user pedals.
    pub fn reset_driving_motion(&mut self) {
        self.dynamics.reset_motion_to_parked();
        self.regulation.pause_cruise();
        self.driving_clock = None;
        self.can.apply_driving(
            self.dynamics.can_state(self.can.is_ignition_on(), self.battery_connected),
        );
    }

    /// Longitudinal demand priority: direct user pedals (with cruise floor / limiter gas cap) ->
    /// active cruise control (>= 40 km/h in D/M, coasting on overspeed) -> sidebar target speed
    /// (capped by limiter) -> nobody active (coasts in N, creeps gently in D/M/R).
    fn longitudinal_input(&self) -> LongitudinalInput {
        let (active_cruise, active_limit) = if self.dynamics.inputs().gear_selector.is_forward() {
            match self.regulation.display() {
                Some(RegulationDisplay {
                    mode: RegulationMode::Cruise,
                    status: RegulationStatus::Active(set),
                }) if self.dynamics.speed_mps() * 3.6 >= f64::from(CRUISE_MIN_KMH) - 0.5 => {
                    (Some(f32::from(set)), None)
                }
                Some(RegulationDisplay {
                    mode: RegulationMode::Limit,
                    status: RegulationStatus::Active(limit),
                }) => (None, Some(f32::from(limit))),
                _ => (None, None),
            }
        } else {
            (None, None)
        };

        if let Some((gas, brake)) = self.dynamics.user_pedals() {
            LongitudinalInput::Pedals {
                gas,
                brake,
                cruise_kmh: active_cruise,
                limit_kmh: active_limit,
            }
        } else if let Some(cruise) = active_cruise {
            LongitudinalInput::Cruise(cruise)
        } else if let Some(target) = self.dynamics.target_speed() {
            LongitudinalInput::TargetSpeed(active_limit.map_or(target, |limit| target.min(limit)))
        } else {
            LongitudinalInput::pedals(0.0, 0.0)
        }
    }

    fn needs_driving_tick(&self) -> bool {
        self.battery_connected
            && self.can.is_ignition_on()
            && self.dynamics.needs_tick(self.longitudinal_input(), self.can.aids.stop_start)
    }

    /// Single owner of `self.driving_clock`: arms or preserves the clock while ticks are needed,
    /// clears it otherwise.
    pub(super) fn update_driving_clock(&mut self, now: Instant) {
        if !self.needs_driving_tick() {
            self.driving_clock = None;
        } else if self.driving_clock.is_none() {
            self.driving_clock =
                Some(DrivingClock { next_tick: now + DRIVING_TICK, pending_emit: false });
        }
    }

    /// Advances simulation in whole [`DRIVING_TICK`] sub-steps (carrying any fractional remainder
    /// forward and capping total catch-up at [`MAX_STEP_SECS`]), emitting at most one
    /// [`HostMessage::Driving`] snapshot at the end.
    pub(super) fn step_driving_if_due(&mut self, now: Instant, out: &mut Vec<HostMessage>) {
        if !self.battery_connected || !self.can.is_ignition_on() {
            self.driving_clock = None;
            return;
        }
        let Some(clock) = self.driving_clock else {
            return;
        };
        if now < clock.next_tick {
            return;
        }
        let overdue = now.saturating_duration_since(clock.next_tick);
        let max_steps = ((MAX_STEP_SECS / DRIVING_TICK.as_secs_f64()).round() as u32).max(1);
        let steps =
            (overdue.as_nanos() / DRIVING_TICK.as_nanos() + 1).min(u128::from(max_steps)) as u32;
        for _ in 0..steps {
            let control = self.longitudinal_input();
            self.dynamics.step(DRIVING_TICK, self.can.aids.stop_start, control);
        }
        if !self.needs_driving_tick() {
            self.driving_clock = None;
        } else {
            let advanced = clock.next_tick + DRIVING_TICK * steps;
            let next_tick = if advanced > now { advanced } else { now + DRIVING_TICK };
            self.driving_clock = Some(DrivingClock { next_tick, pending_emit: false });
        }
        out.extend(self.flush_driving_to_can(clock.pending_emit, false));
    }

    fn sync_driving_to_can(&mut self, now: Instant) -> Vec<HostMessage> {
        let had_pending = self.driving_clock.is_some_and(|c| c.pending_emit);
        let was_ticking = self.driving_clock.is_some();
        self.update_driving_clock(now);
        self.flush_driving_to_can(had_pending, was_ticking)
    }

    fn flush_driving_to_can(
        &mut self,
        pending_emit: bool,
        defer_if_ticking: bool,
    ) -> Vec<HostMessage> {
        let state = self.dynamics.can_state(self.can.is_ignition_on(), self.battery_connected);
        self.can.trip = self.dynamics.trip_tenths_km();
        let changed = self.can.driving_state() != state;
        self.can.apply_driving(state);
        if defer_if_ticking && let Some(clock) = &mut self.driving_clock {
            clock.pending_emit |= changed;
            return Vec::new();
        }
        if (pending_emit || changed) && self.can.life_phase.is_awake() {
            vec![HostMessage::Driving(state)]
        } else {
            Vec::new()
        }
    }
}
