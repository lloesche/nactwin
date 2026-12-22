//! [`Bsi`]'s driving-loop orchestration: gear shifts, non-gear controls, cruise/limiter coupling,
//! route following, and fixed-tick stepping of [`VehicleDynamics`].
//!
//! Only the fixed tick (`step_driving_if_due`) advances simulation time; commands (`shift` and
//! `apply_driving`) only mutate inputs and schedule the clock in one place.

use std::sync::Arc;
use std::time::Instant;

use nac_vuc::protocol::HostMessage;

use super::dynamics::{
    DRIVING_TICK, DrivingCommand, GearSelector, LongitudinalInput, MAX_STEP_SECS, ShiftRejected,
    VehicleDynamics, WheelGeometry,
};
use super::regulation::CRUISE_MIN_KMH;
use super::{Bsi, BsiUpdate, RegulationDisplay, RegulationMode, RegulationStatus};
use crate::route::{Follower, Route};

/// Coupled stepping clock so a stale timestamp without an active `next_tick` is unrepresentable.
#[derive(Clone, Copy, Debug)]
pub(super) struct DrivingClock {
    pub(super) next_tick: Instant,
    /// A command updated driving state while the clock was already ticking; emit it on the next
    /// tick instead of sending an out-of-band `HostMessage::Driving` with unchanged wheel ticks.
    pub(super) pending_emit: bool,
}

/// Active route autopilot state owned by [`Bsi`].
#[derive(Clone, Debug)]
pub(super) struct RouteDriver {
    follower: Follower,
    in_tunnel: bool,
}

impl RouteDriver {
    fn new(route: Arc<Route>, position: nac_broadcast::geo::Position) -> Self {
        let in_tunnel = route.in_tunnel(position);
        Self { follower: Follower::new(route), in_tunnel }
    }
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

    /// Atomically parks the car, installs `route` at its start, and projects any active CAN
    /// driving state so dynamics, cruise, driving clock, and VUC stay consistent.
    pub fn set_route(&mut self, route: Arc<Route>) -> BsiUpdate {
        let start_fix = route.start_fix();
        self.reset_to_origin(start_fix, Some(route))
    }

    /// Atomically parks the car at `place`, clears any active route, and projects updated CAN
    /// driving state for free driving.
    pub fn set_free_driving_place(&mut self, place: crate::settings::Place) -> BsiUpdate {
        self.reset_to_origin(place.parked(), None)
    }

    fn reset_to_origin(
        &mut self,
        origin: nac_gnss::fix::Fix,
        route: Option<Arc<Route>>,
    ) -> BsiUpdate {
        let was_moving = self.dynamics.speed_mps() > 0.0
            || self.dynamics.inputs().gear_selector != GearSelector::Park;
        self.reset_driving_motion();
        self.dynamics.set_origin(origin);
        self.route_driver = route.map(|r| RouteDriver::new(r, self.dynamics.pose().position));
        let messages = if was_moving { self.flush_driving_to_can(true, false) } else { Vec::new() };
        BsiUpdate { messages, demand: None }
    }

    /// Whether a route autopilot is currently loaded.
    pub fn has_route(&self) -> bool {
        self.route_driver.is_some()
    }

    /// Whether the car is currently inside a tunnel on its active route (no GNSS sky view).
    pub fn in_tunnel(&self) -> bool {
        self.route_driver.as_ref().is_some_and(|driver| driver.in_tunnel)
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
        let from = self.dynamics.inputs().gear_selector;
        if to == from {
            return Ok(BsiUpdate::default());
        }
        self.dynamics.shift(to)?;
        if !to.is_forward() {
            self.regulation.pause_cruise();
        } else if !from.is_forward()
            && let Some(driver) = &mut self.route_driver
        {
            // Entering D/M from P/R/N (not D <-> M) takes over from the wheel's present angle.
            driver.follower.take_over(f64::from(self.dynamics.inputs().steering_deg));
        }
        Ok(BsiUpdate { messages: self.sync_driving_to_can(now), demand: None })
    }

    /// Applies one non-gear driving control or CAN `0x1A9` trip reset at `now`.
    /// No-op commands preserve the untouched parked baseline.
    /// Control releases (`Steering(None)` and `Pedals { gas <= 0, brake <= 0 }`) are accepted
    /// regardless of battery or ignition state so a held control never stays stuck across
    /// power-off or battery disconnect.
    pub fn apply_driving(&mut self, cmd: DrivingCommand, now: Instant) -> BsiUpdate {
        if !cmd.is_release() {
            if !self.battery_connected || (cmd.needs_ignition() && !self.can.is_ignition_on()) {
                return BsiUpdate::default();
            }
            if matches!(cmd, DrivingCommand::TargetSpeed(_))
                || matches!(cmd, DrivingCommand::Pedals { brake, .. } if brake > 0.0)
            {
                self.regulation.pause_cruise();
            }
        }
        let was_held = self.dynamics.steering_wheel_held();
        if !self.dynamics.apply_command(cmd) {
            return BsiUpdate::default();
        }
        if was_held
            && !self.dynamics.steering_wheel_held()
            && let Some(driver) = &mut self.route_driver
        {
            // Letting go of the wheel takes over steering from the wheel's present angle.
            driver.follower.take_over(f64::from(self.dynamics.inputs().steering_deg));
        }
        self.when_powered(|bsi| BsiUpdate { messages: bsi.sync_driving_to_can(now), demand: None })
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

    fn active_regulation(&self) -> (Option<f32>, Option<f32>) {
        if !self.dynamics.inputs().gear_selector.is_forward() {
            return (None, None);
        }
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
    }

    /// Longitudinal demand priority: direct user pedals (with cruise floor / limiter gas cap) ->
    /// route driver's road speed (lowered only by active cruise or limiter) -> active cruise
    /// control without a route (>= 40 km/h in D/M, coasting on overspeed) -> sidebar target speed
    /// (capped by limiter) -> nobody active (coasts in N, creeps gently in D/M/R).
    fn longitudinal_input(&self, route_speed_kmh: Option<f32>) -> LongitudinalInput {
        let (active_cruise, active_limit) = self.active_regulation();

        if let Some((gas, brake)) = self.dynamics.user_pedals() {
            LongitudinalInput::Pedals {
                gas,
                brake,
                cruise_kmh: active_cruise,
                limit_kmh: active_limit,
            }
        } else if let Some(speed) = route_speed_kmh {
            let cap = active_cruise.or(active_limit);
            LongitudinalInput::TargetSpeed(cap.map_or(speed, |c| speed.min(c)))
        } else if let Some(cruise) = active_cruise {
            LongitudinalInput::Cruise(cruise)
        } else if let Some(target) = self.dynamics.target_speed() {
            LongitudinalInput::TargetSpeed(active_limit.map_or(target, |limit| target.min(limit)))
        } else {
            LongitudinalInput::pedals(0.0, 0.0)
        }
    }

    /// Whether the route driver is active (route loaded, forward gear `D`/`M`, ignition on, and
    /// 12 V battery connected). Independent of whether the user is holding the steering wheel:
    /// holding the wheel takes only steering while the route driver keeps the speed.
    fn route_driving(&self) -> bool {
        self.route_driver.is_some()
            && self.dynamics.inputs().gear_selector.is_forward()
            && self.can.is_ignition_on()
            && self.battery_connected
    }

    fn needs_driving_tick(&self) -> bool {
        self.battery_connected
            && self.can.is_ignition_on()
            && (self.route_driving()
                || self
                    .dynamics
                    .needs_tick(self.longitudinal_input(None), self.can.aids.stop_start))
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
            let (control, route_steering) = self.step_route_and_control();
            self.dynamics.step_with_steering(
                DRIVING_TICK,
                self.can.aids.stop_start,
                control,
                route_steering,
            );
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

    /// Computes longitudinal demand and optional route-driver steering for one [`DRIVING_TICK`].
    ///
    /// Hands and feet are independent: in `D`/`M` with a route loaded, holding the steering wheel
    /// takes only steering (the route driver keeps the road's speed), pressing a pedal takes only
    /// speed (the route driver keeps steering), and releasing either hands it back.
    fn step_route_and_control(&mut self) -> (LongitudinalInput, Option<i16>) {
        if self.route_driving() {
            let pose = self.dynamics.pose();
            let wheel_held = self.dynamics.steering_wheel_held();
            if let Some(driver) = self.route_driver.as_mut() {
                let drive = driver.follower.drive(&pose);
                driver.in_tunnel = drive.in_tunnel;
                let steering = (!wheel_held).then_some(drive.steering_deg);
                return (self.longitudinal_input(Some(drive.speed_kmh)), steering);
            }
        }

        if self.dynamics.speed_mps() > 0.0
            && let Some(driver) = &mut self.route_driver
        {
            let pos = self.dynamics.pose().position;
            driver.in_tunnel = driver.follower.route().in_tunnel(pos);
        }
        (self.longitudinal_input(None), None)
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::route::RoutePoint;
    use nac_broadcast::geo::Position;

    fn short_tunnel_route() -> Arc<Route> {
        Arc::new(
            Route::from_points(&[
                RoutePoint {
                    position: Position::new(53.5400, 9.9500),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(false),
                },
                RoutePoint {
                    position: Position::new(53.5420, 9.9500),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(true),
                },
                RoutePoint {
                    position: Position::new(53.5450, 9.9500),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(false),
                },
                RoutePoint {
                    position: Position::new(53.5470, 9.9500),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(false),
                },
            ])
            .unwrap(),
        )
    }

    #[test]
    fn route_driver_keeps_speed_while_wheel_held_and_hands_back_steering_on_release() {
        let mut bsi = Bsi::default();
        let mut now = Instant::now();
        bsi.switch_ignition(true, now);
        let _ = bsi.set_route(short_tunnel_route());

        // In Park, ticking does not move the car even with a route loaded.
        let _ = bsi.tick(now + DRIVING_TICK);
        assert_eq!(bsi.dynamics().speed_mps(), 0.0);

        // Shift to Drive with NO target speed or pedal input: car drives off by itself at 50 km/h.
        bsi.shift(GearSelector::Drive, now).unwrap();
        for _ in 0..80 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
        }
        let kmh = bsi.dynamics().speed_mps() * 3.6;
        assert!(kmh > 30.0 && kmh <= 52.0, "expected ~50 km/h under road limit, got {kmh}");

        // Pressing a pedal takes ONLY speed; route driver keeps steering.
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 60.0 }, now);
        for _ in 0..15 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
        }
        let kmh_after_brake = bsi.dynamics().speed_mps() * 3.6;
        assert!(
            kmh_after_brake < kmh - 15.0,
            "brake pedal must override route speed: before {kmh}, after {kmh_after_brake}"
        );
        assert!(
            bsi.dynamics().inputs().steering_deg.abs() < 30.0,
            "route driver must keep steering while brake pedal is held, got {}°",
            bsi.dynamics().inputs().steering_deg
        );

        // Releasing pedals while holding the steering wheel: user owns steering (5°), and the
        // route driver actively accelerates back toward the 50 km/h road limit (not coasting).
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 }, now);
        let _ = bsi.apply_driving(DrivingCommand::Steering(Some(5)), now);
        let mut saw_gas = false;
        for _ in 0..50 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
            saw_gas |= bsi.dynamics().gas_pedal() > 0.0;
        }
        assert_eq!(bsi.dynamics().inputs().steering_deg.round() as i16, 5);
        let kmh_while_held = bsi.dynamics().speed_mps() * 3.6;
        assert!(
            kmh_while_held > kmh_after_brake + 5.0 && kmh_while_held <= 52.0,
            "route driver must actively accelerate back to road speed while wheel is held: \
             after brake {kmh_after_brake}, while held {kmh_while_held}"
        );
        assert!(saw_gas, "route driver must apply gas while wheel is held");

        // Holding a larger angle then releasing hands steering back smoothly (<= 45°/tick) and
        // actively steers back toward the route.
        let _ = bsi.apply_driving(DrivingCommand::Steering(Some(60)), now);
        let _ = bsi.apply_driving(DrivingCommand::Steering(None), now);
        now += DRIVING_TICK;
        let _ = bsi.tick(now);
        let after_release = bsi.dynamics().inputs().steering_deg.round() as i16;
        assert!(
            after_release < 60 && (60 - after_release) <= 45,
            "take_over must actively steer back smoothly from 60°, got {after_release}°"
        );

        // A huge sleep jump (e.g. 1 hour) advances at most MAX_STEP_SECS (1 s) of distance.
        let pos_before = bsi.dynamics().pose().position;
        now += Duration::from_secs(3600);
        let _ = bsi.tick(now);
        let jumped_m = pos_before.distance_km(&bsi.dynamics().pose().position) * 1000.0;
        assert!(jumped_m < 25.0, "1 hour sleep must cap catch-up to <= 1 s, moved {jumped_m} m");

        // Switching to free driving while moving atomically stops the car and emits CAN update.
        let update = bsi.set_free_driving_place(crate::settings::Place::DEFAULT);
        assert_eq!(bsi.dynamics().speed_mps(), 0.0);
        assert!(!bsi.has_route());
        assert!(!update.messages.is_empty(), "must project parked CAN update to VUC");
    }

    #[test]
    fn cruise_on_route_only_lowers_road_speed_and_stops_at_destination() {
        use crate::events::{InputEvent, Key, KeyAction, LimitCruise, WheelButton};

        let mut bsi = Bsi::default();
        let mut now = Instant::now();
        bsi.switch_ignition(true, now);
        // 500 m at 50 km/h, then a sharp 90° corner and a destination 120 m later.
        let route = Arc::new(
            Route::from_points(&[
                RoutePoint {
                    position: Position::new(53.5400, 9.9500),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(false),
                },
                RoutePoint {
                    position: Position::new(53.5445, 9.9500),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(false),
                },
                RoutePoint {
                    position: Position::new(53.5445, 9.9518),
                    limit_mps: Some(50.0 / 3.6),
                    tunnel: Some(false),
                },
            ])
            .unwrap(),
        );
        let _ = bsi.set_route(route);
        bsi.shift(GearSelector::Drive, now).unwrap();

        // Accelerate past 40 km/h so cruise can engage, then engage cruise at current speed (~45-50 km/h).
        for _ in 0..70 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
        }
        assert!(bsi.dynamics().speed_mps() * 3.6 >= 42.0);
        let _ = bsi.apply(&InputEvent::LimitCruise(LimitCruise::Cruise), now);
        let _ = bsi.apply(
            &InputEvent::Key {
                key: Key::Wheel(WheelButton::CruisePause),
                action: KeyAction::Press,
            },
            now,
        );
        assert!(matches!(
            bsi.regulation().display(),
            Some(RegulationDisplay {
                mode: RegulationMode::Cruise,
                status: RegulationStatus::Active(_),
            })
        ));

        // Even with cruise active, the route driver slows for the 90° corner and stops at the end.
        let mut stopped = false;
        for _ in 0..800 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
            if bsi.dynamics().speed_mps() == 0.0 {
                stopped = true;
                break;
            }
        }
        assert!(stopped, "active cruise must not prevent stopping at the route destination");
    }

    #[test]
    fn pedal_and_wheel_releases_apply_with_ignition_or_battery_off() {
        let mut bsi = Bsi::default();
        let now = Instant::now();
        bsi.switch_ignition(true, now);
        bsi.shift(GearSelector::Drive, now).unwrap();

        // Hold gas pedal and steering wheel, then switch ignition off and release both.
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 40.0, brake: 0.0 }, now);
        let _ = bsi.apply_driving(DrivingCommand::Steering(Some(30)), now);
        assert_eq!(bsi.dynamics().user_pedals(), Some((40.0, 0.0)));
        assert!(bsi.dynamics().steering_wheel_held());

        let _ = bsi.switch_ignition(false, now);
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 }, now);
        let _ = bsi.apply_driving(DrivingCommand::Steering(None), now);
        assert_eq!(
            bsi.dynamics().user_pedals(),
            None,
            "pedal release must apply even with ignition off"
        );
        assert!(
            !bsi.dynamics().steering_wheel_held(),
            "wheel release must apply even with ignition off"
        );

        // Repeat with 12 V battery disconnected.
        let _ = bsi.switch_ignition(true, now);
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 50.0 }, now);
        let _ = bsi.apply_driving(DrivingCommand::Steering(Some(-25)), now);
        bsi.disconnect_battery();
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 }, now);
        let _ = bsi.apply_driving(DrivingCommand::Steering(None), now);
        assert_eq!(
            bsi.dynamics().user_pedals(),
            None,
            "pedal release must apply even with battery disconnected"
        );
        assert!(
            !bsi.dynamics().steering_wheel_held(),
            "wheel release must apply even with battery disconnected"
        );
    }

    #[test]
    fn shifting_d_to_n_rolls_without_braking_and_re_engaging_takes_present_speed() {
        let mut bsi = Bsi::default();
        let mut now = Instant::now();
        bsi.switch_ignition(true, now);
        bsi.shift(GearSelector::Drive, now).unwrap();
        let _ = bsi.apply_driving(DrivingCommand::TargetSpeed(60), now);
        for _ in 0..100 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
        }
        let speed_before_n = bsi.dynamics().speed_mps() * 3.6;
        assert!(speed_before_n > 50.0, "expected > 50 km/h, got {speed_before_n}");

        // Shifting D -> N drops TargetSpeed to Idle so the car rolls without service braking.
        bsi.shift(GearSelector::Neutral, now).unwrap();
        assert_eq!(bsi.dynamics().target_speed(), None);
        for _ in 0..20 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
            assert_eq!(bsi.dynamics().brake_pedal(), 0.0, "D -> N must coast without braking");
        }
        let rolling_kmh = bsi.dynamics().speed_mps() * 3.6;
        assert!(
            rolling_kmh > speed_before_n - 10.0,
            "car should only lose drag in N: before {speed_before_n:.1}, after 2 s {rolling_kmh:.1}"
        );

        // Leaving N back into D while rolling takes the present speed.
        bsi.shift(GearSelector::Drive, now).unwrap();
        let taken = bsi.dynamics().target_speed().expect("N -> D while rolling must take speed");
        assert!(
            (f64::from(taken) - rolling_kmh).abs() <= 1.0,
            "N -> D must take present speed ({rolling_kmh:.1}), got {taken}"
        );
    }
}
