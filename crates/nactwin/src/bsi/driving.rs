//! [`Bsi`]'s driving-loop orchestration: gear shifts, non-gear controls, cruise/limiter coupling,
//! and fixed-tick stepping of [`VehicleDynamics`].
//!
//! Only the fixed tick (`step_driving_if_due`) advances simulation time; commands (`shift` and
//! `apply_driving`) only mutate inputs and schedule the clock in one place.

use std::time::Instant;

use nac_vuc::can::Gear;
use nac_vuc::protocol::HostMessage;

use super::dynamics::{
    DRIVING_TICK, DrivingCommand, GearSelector, ShiftRejected, VehicleDynamics, WheelGeometry,
};
use super::regulation::CRUISE_MIN_KMH;
use super::{Bsi, BsiUpdate, RegulationDisplay, RegulationMode, RegulationStatus};

/// Coupled stepping clock so a stale `last_step` without an active `next_tick` is unrepresentable.
#[derive(Clone, Copy, Debug)]
pub(super) struct DrivingClock {
    pub(super) last_step: Instant,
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

    /// Checks whether shifting to `to` is allowed right now.
    pub fn can_shift(&self, to: GearSelector) -> Result<(), ShiftRejected> {
        if !self.battery_connected {
            return Err(ShiftRejected::BatteryDisconnected);
        }
        if !self.can.is_ignition_on() {
            return Err(ShiftRejected::IgnitionOff);
        }
        self.dynamics.check_shift(to)
    }

    /// Applies a gear change requested with the cockpit lever.
    /// A refused or no-op shift changes nothing (and preserves untouched parked CAN state).
    pub fn shift(&mut self, to: GearSelector, now: Instant) -> Result<BsiUpdate, ShiftRejected> {
        self.can_shift(to)?;
        if to == self.dynamics.inputs().gear_selector {
            return Ok(BsiUpdate::default());
        }
        self.dynamics.shift(to)?;
        if !to.is_forward() {
            self.regulation.pause_cruise();
        }
        Ok(BsiUpdate { messages: self.sync_driving_to_can(now, true), demand: None })
    }

    /// Applies one non-gear driving control or CAN `0x1A9` trip reset at `now`.
    /// Trip resets while in the untouched parked baseline leave `can.driving == None`.
    pub fn apply_driving(&mut self, cmd: DrivingCommand, now: Instant) -> BsiUpdate {
        self.when_powered(|bsi| {
            let needs_ignition = matches!(
                cmd,
                DrivingCommand::TargetSpeed(_) | DrivingCommand::Stop | DrivingCommand::Steering(_)
            );
            if needs_ignition && !bsi.can.is_ignition_on() {
                return BsiUpdate::default();
            }
            if matches!(cmd, DrivingCommand::TargetSpeed(_) | DrivingCommand::Stop) {
                bsi.regulation.pause_cruise();
            }
            bsi.dynamics.apply_command(cmd);
            if matches!(cmd, DrivingCommand::ResetTrip(_)) && bsi.can.driving.is_none() {
                return BsiUpdate::default();
            }
            BsiUpdate { messages: bsi.sync_driving_to_can(now, true), demand: None }
        })
    }

    /// Returns moving vehicle state cleanly to parked while preserving car-owned cumulative
    /// counters (odometer, Trip 1/2, wheel ticks, fuel level, and range average) across unit
    /// sleep, stop, restart, VUC link drop, or battery disconnect.
    pub fn reset_driving_motion(&mut self) {
        self.dynamics.reset_motion_to_parked();
        self.regulation.pause_cruise();
        self.driving_clock = None;
        if self.can.driving.is_some() {
            let state = self.dynamics.can_state(self.can.is_ignition_on(), self.battery_connected);
            self.can.apply_driving(state);
        } else {
            self.can.speed = 0;
            self.can.gear = Gear::Park;
            self.can.handbrake = true;
        }
    }

    /// Target speed after applying cruise control (only once already at or above `CRUISE_MIN_KMH`
    /// in a forward gear, so parked cruise never drives the car off) and speed limiter cap.
    pub(super) fn effective_target_kmh(&self) -> f32 {
        let inputs = self.dynamics.inputs();
        if !inputs.gear_selector.is_forward() {
            return inputs.target_speed_kmh;
        }
        let current_kmh = self.dynamics.speed_mps() * 3.6;
        match self.regulation.display() {
            Some(RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Active(set),
            }) if current_kmh >= f64::from(CRUISE_MIN_KMH) - 0.5 => f32::from(set),
            Some(RegulationDisplay {
                mode: RegulationMode::Limit,
                status: RegulationStatus::Active(limit),
            }) => inputs.target_speed_kmh.min(f32::from(limit)),
            _ => inputs.target_speed_kmh,
        }
    }

    /// Single owner of `self.driving_clock`: arms or preserves the clock while ticks are needed,
    /// clears it otherwise.
    pub(super) fn update_driving_clock(&mut self, now: Instant, reset_period: bool) {
        let active = self.can.driving.is_some()
            && self.battery_connected
            && self.dynamics.needs_tick(self.effective_target_kmh(), self.can.aids.stop_start);
        if !active {
            self.driving_clock = None;
        } else if reset_period || self.driving_clock.is_none() {
            self.driving_clock = Some(DrivingClock {
                last_step: now,
                next_tick: now + DRIVING_TICK,
                pending_emit: false,
            });
        }
    }

    pub(super) fn step_driving_if_due(&mut self, now: Instant, out: &mut Vec<HostMessage>) {
        if self.can.driving.is_none() || !self.battery_connected {
            self.driving_clock = None;
            return;
        }
        let Some(clock) = self.driving_clock else {
            return;
        };
        if now < clock.next_tick {
            return;
        }
        let dt = now.saturating_duration_since(clock.last_step);
        let target = self.effective_target_kmh();
        self.dynamics.step(
            dt,
            self.can.is_ignition_on(),
            self.battery_connected,
            self.can.aids.stop_start,
            target,
        );
        self.update_driving_clock(now, true);
        out.extend(self.project_driving_to_can(clock.pending_emit));
    }

    fn sync_driving_to_can(&mut self, now: Instant, force_emit: bool) -> Vec<HostMessage> {
        if self.driving_clock.is_some() {
            let state = self.dynamics.can_state(self.can.is_ignition_on(), self.battery_connected);
            self.can.trip = self.dynamics.trip_tenths_km();
            let changed = self.can.driving_state() != Some(state);
            self.can.apply_driving(state);
            self.update_driving_clock(now, false);
            if let Some(clock) = &mut self.driving_clock {
                clock.pending_emit |= changed;
                return Vec::new();
            }
            return if (force_emit || changed) && self.can.life_phase.is_awake() {
                vec![HostMessage::Driving(state)]
            } else {
                Vec::new()
            };
        }
        let msgs = self.project_driving_to_can(force_emit);
        self.update_driving_clock(now, false);
        msgs
    }

    fn project_driving_to_can(&mut self, force_emit: bool) -> Vec<HostMessage> {
        let state = self.dynamics.can_state(self.can.is_ignition_on(), self.battery_connected);
        self.can.trip = self.dynamics.trip_tenths_km();
        let changed = self.can.driving_state() != Some(state);
        self.can.apply_driving(state);
        if (force_emit || changed) && self.can.life_phase.is_awake() {
            vec![HostMessage::Driving(state)]
        } else {
            Vec::new()
        }
    }
}
