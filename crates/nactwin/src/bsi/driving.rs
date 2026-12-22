//! [`Bsi`]'s driving-loop orchestration: gear shifts, non-gear controls, cruise/limiter coupling,
//! route following, and fixed-tick stepping of [`VehicleDynamics`].
//!
//! Only the fixed tick (`step_driving_if_due`) advances simulation time and, while the ignition is
//! on, reports the car's state, standing or not: the navigation's dead reckoning takes up its old
//! place again when the wheel ticks pause and return.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nac_vuc::can::DrivingState;
use nac_vuc::protocol::HostMessage;

use super::dynamics::{
    DRIVING_TICK, DrivingCommand, GearSelector, LongitudinalInput, MAX_STEP_SECS, ShiftRejected,
    VehicleDynamics, WheelGeometry,
};
use super::regulation::CRUISE_MIN_KMH;
use super::{Bsi, BsiUpdate, RegulationDisplay, RegulationMode, RegulationStatus};
use crate::route::{Follower, Mood, Route};

/// Active route autopilot state owned by [`Bsi`].
#[derive(Clone, Debug)]
pub(super) struct RouteDriver {
    follower: Follower,
    mood: Mood,
    in_tunnel: bool,
}

impl RouteDriver {
    fn new(route: Arc<Route>, position: nac_broadcast::geo::Position) -> Self {
        let in_tunnel = route.in_tunnel(position);
        Self { follower: Follower::new(route), mood: Mood::default(), in_tunnel }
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

    /// Parks the car at the start of `route`, with the autopilot off.
    pub fn set_route(&mut self, route: Arc<Route>) -> BsiUpdate {
        self.reset_to_origin(route.start_fix());
        self.route_driver = Some(RouteDriver::new(route, self.dynamics.pose().position));
        self.project_driving()
    }

    /// Hands the car to the autopilot, which drives the route from where the car is, or back to
    /// the user. Taking over, it lifts the user's feet off the pedals and shifts a standing car
    /// to `D`. It stays off where [`Self::autopilot_refusal`] has a reason.
    pub fn set_autopilot(&mut self, on: bool) -> BsiUpdate {
        if !on {
            self.end_autopilot();
        } else if !self.autopilot && self.autopilot_refusal().is_none() {
            log::info!("driving: autopilot on");
            self.autopilot = true;
            self.dynamics.apply_command(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 });
            if !self.dynamics.inputs().gear_selector.is_forward() {
                self.dynamics.shift(GearSelector::Drive);
            }
            self.route_driver_takes_over();
        }
        self.project_driving()
    }

    /// Whether the autopilot drives the car. Leaving `D` and `M`, switching the ignition off and
    /// moving the car to another place end that.
    pub const fn autopilot(&self) -> bool {
        self.autopilot
    }

    /// Why the autopilot can't take over now.
    pub fn autopilot_refusal(&self) -> Option<&'static str> {
        if self.route_driver.is_none() {
            Some("Enter a destination or choose the Hamburg loop first.")
        } else if !self.runs() {
            Some("Start the car first.")
        } else if self.dynamics.speed_mps() > 0.0
            && !self.dynamics.inputs().gear_selector.is_forward()
        {
            Some("Stop the car first.")
        } else {
            None
        }
    }

    fn end_autopilot(&mut self) {
        if std::mem::take(&mut self.autopilot) {
            log::info!("driving: autopilot off");
        }
    }

    /// The autopilot's hands take the wheel at its present angle.
    fn route_driver_takes_over(&mut self) {
        if let Some(driver) = &mut self.route_driver {
            driver.follower.take_over(f64::from(self.dynamics.inputs().steering_deg));
        }
    }

    /// Parks the car at `place` for free driving, without a route.
    pub fn set_free_driving_place(&mut self, place: crate::settings::Place) -> BsiUpdate {
        self.reset_to_origin(place.parked());
        self.route_driver = None;
        self.project_driving()
    }

    /// Parks the car at `origin` with no foot on the pedals.
    fn reset_to_origin(&mut self, origin: nac_gnss::fix::Fix) {
        log::info!("driving: the car moves to {:.5}, {:.5}", origin.latitude, origin.longitude);
        self.dynamics.apply_command(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 });
        self.reset_driving_motion();
        self.dynamics.set_origin(origin);
    }

    /// Whether there is a route for the autopilot.
    pub fn has_route(&self) -> bool {
        self.route_driver.is_some()
    }

    /// Whether the car is currently inside a tunnel on its active route (no GNSS sky view).
    pub fn in_tunnel(&self) -> bool {
        self.route_driver.as_ref().is_some_and(|driver| driver.in_tunnel)
    }

    /// Moves the lever as the driver asks. As in the car, it is locked while the car rolls and
    /// until the brake is pressed; only between `D` and `M` it moves freely.
    pub fn shift(&mut self, to: GearSelector) -> Result<BsiUpdate, ShiftRejected> {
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
        if !(from.is_forward() && to.is_forward()) {
            if self.dynamics.speed_mps() > 0.0 {
                return Err(ShiftRejected::Rolling);
            }
            if !self.brake_pressed() {
                return Err(ShiftRejected::BrakeReleased);
            }
        }
        self.dynamics.shift(to);
        if !to.is_forward() {
            self.regulation.pause_cruise();
            self.end_autopilot();
        }
        log::info!("driving: {from:?} -> {to:?}");
        Ok(self.project_driving())
    }

    /// Shifts with a foot on the brake for just as long.
    #[cfg(test)]
    pub(crate) fn brake_and_shift(&mut self, to: GearSelector) -> BsiUpdate {
        let (gas, brake) = self.dynamics.user_pedals().unwrap_or_default();
        self.dynamics.apply_command(DrivingCommand::Pedals { gas: 0.0, brake: 20.0 });
        let update = self.shift(to).unwrap();
        self.dynamics.apply_command(DrivingCommand::Pedals { gas, brake });
        update
    }

    /// Applies one non-gear driving control or CAN `0x1A9` trip reset.
    /// The pedals and letting go of the wheel work regardless of battery and ignition.
    pub fn apply_driving(&mut self, cmd: DrivingCommand) -> BsiUpdate {
        let powered =
            self.battery_connected && (!cmd.needs_ignition() || self.can.is_ignition_on());
        if !powered && !cmd.is_mechanical() {
            return BsiUpdate::default();
        }
        if matches!(cmd, DrivingCommand::Pedals { brake, .. } if brake > 0.0) {
            self.regulation.pause_cruise();
        }
        let (was_held, foot_was) =
            (self.dynamics.steering_wheel_held(), self.dynamics.user_pedals().is_some());
        if !self.dynamics.apply_command(cmd) {
            return BsiUpdate::default();
        }
        let (held, foot) =
            (self.dynamics.steering_wheel_held(), self.dynamics.user_pedals().is_some());
        if held != was_held {
            log::info!("driving: steering wheel {}", if held { "held" } else { "let go" });
        }
        if foot != foot_was {
            log::info!("driving: pedals {}", if foot { "pressed" } else { "released" });
        }
        if was_held && !held && self.autopilot {
            self.route_driver_takes_over();
        }
        self.when_powered(Self::project_driving)
    }

    /// Returns moving vehicle state cleanly to parked while preserving cumulative car counters
    /// (odometer, Trip 1/2, wheel ticks, fuel level, and range average) and held user pedals. The
    /// autopilot ends.
    pub fn reset_driving_motion(&mut self) {
        self.end_autopilot();
        self.dynamics.reset_motion_to_parked();
        self.regulation.pause_cruise();
        self.driving_tick_at = None;
        self.project_driving_state();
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
    /// control without a route (>= 40 km/h in D/M, coasting on overspeed) -> nobody active
    /// (coasts in N, creeps gently in D/M/R).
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
        } else {
            LongitudinalInput::pedals(0.0, 0.0)
        }
    }

    /// Whether the user's foot is on the brake.
    pub(super) fn brake_pressed(&self) -> bool {
        self.dynamics.user_pedals().is_some_and(|(_, brake)| brake > 0.0)
    }

    /// Whether the car's electronics and engine run.
    fn runs(&self) -> bool {
        self.can.is_ignition_on() && self.battery_connected
    }

    /// Advances simulation in whole [`DRIVING_TICK`] sub-steps (carrying any fractional remainder
    /// forward and capping total catch-up at [`MAX_STEP_SECS`]), emitting one
    /// [`HostMessage::Driving`] snapshot at the end.
    pub(super) fn step_driving_if_due(&mut self, now: Instant, out: &mut Vec<HostMessage>) {
        if !self.runs() {
            self.driving_tick_at = None;
            return;
        }
        let due = *self.driving_tick_at.get_or_insert(now + DRIVING_TICK);
        if now < due {
            return;
        }
        let overdue = now.saturating_duration_since(due);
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
        let next = due + DRIVING_TICK * steps;
        self.driving_tick_at = Some(if next > now { next } else { now + DRIVING_TICK });
        self.log_trip(now);
        out.push(HostMessage::Driving(self.project_driving_state()));
    }

    /// Writes down where the moving car is, to compare with what the navigation shows.
    fn log_trip(&mut self, now: Instant) {
        const EVERY: Duration = Duration::from_secs(10);
        let car = &self.dynamics;
        if car.speed_mps() == 0.0 || self.trip_logged_at.is_some_and(|at| now < at + EVERY) {
            return;
        }
        self.trip_logged_at = Some(now);
        let pose = car.pose();
        log::info!(
            "driving: at {:.5}, {:.5}, heading {:.0}, {:.0} km/h, {:?}, wheel {:.0}{}, pedals {:?}, \
             autopilot {}",
            pose.position.latitude,
            pose.position.longitude,
            pose.heading_deg,
            pose.speed_mps * 3.6,
            car.inputs().gear_selector,
            car.inputs().steering_deg,
            if car.steering_wheel_held() { " held" } else { "" },
            car.user_pedals(),
            self.autopilot,
        );
    }

    /// Computes longitudinal demand and optional route-driver steering for one [`DRIVING_TICK`].
    ///
    /// Hands and feet are independent: while the autopilot drives, holding the steering wheel
    /// takes only steering (the route driver keeps the road's speed), pressing a pedal takes only
    /// speed (the route driver keeps steering), and releasing either hands it back.
    fn step_route_and_control(&mut self) -> (LongitudinalInput, Option<i16>) {
        if self.autopilot {
            let pose = self.dynamics.pose();
            let wheel_held = self.dynamics.steering_wheel_held();
            if let Some(driver) = self.route_driver.as_mut() {
                driver.mood.tick();
                let drive = driver.follower.drive(&pose, |limit| driver.mood.take(limit));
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

    /// Shows the car's state on its bus.
    fn project_driving_state(&mut self) -> DrivingState {
        let state = self.dynamics.can_state(self.can.is_ignition_on(), self.battery_connected);
        self.can.trip = self.dynamics.trip_tenths_km();
        self.can.apply_driving(state);
        state
    }

    /// Shows a control's effect on the bus. The VUC learns of it with the next tick, as wheel
    /// ticks between two of them would look like a car changing its speed; without the ignition
    /// there is none, so it is told at once.
    fn project_driving(&mut self) -> BsiUpdate {
        let before = self.can.driving_state();
        let state = self.project_driving_state();
        let tell = !self.runs() && state != before && self.can.life_phase.is_awake();
        let messages = if tell { vec![HostMessage::Driving(state)] } else { Vec::new() };
        BsiUpdate { messages, demand: None }
    }
}

#[cfg(test)]
mod tests {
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
    fn the_lever_needs_the_brake_and_a_standing_car_except_between_d_and_m() {
        use GearSelector::*;
        let mut now = Instant::now();
        let mut bsi = Bsi::default();
        assert_eq!(bsi.shift(Drive), Err(ShiftRejected::IgnitionOff));
        bsi.disconnect_battery();
        assert_eq!(bsi.shift(Drive), Err(ShiftRejected::BatteryDisconnected));
        bsi.reconnect_battery();
        bsi.switch_ignition(true, now);

        let brake = DrivingCommand::Pedals { gas: 0.0, brake: 20.0 };
        for to in [Reverse, Neutral, Drive, Manual] {
            assert_eq!(bsi.shift(to), Err(ShiftRejected::BrakeReleased));
        }
        bsi.apply_driving(brake);
        for to in [Reverse, Neutral, Drive, Neutral, Reverse, Park, Drive] {
            bsi.shift(to).unwrap();
        }

        bsi.apply_driving(DrivingCommand::Pedals { gas: 50.0, brake: 0.0 });
        for _ in 0..40 {
            now += DRIVING_TICK;
            bsi.tick(now);
        }
        bsi.apply_driving(brake);
        for to in [Park, Reverse, Neutral] {
            assert_eq!(bsi.shift(to), Err(ShiftRejected::Rolling));
        }
        bsi.apply_driving(DrivingCommand::Pedals { gas: 50.0, brake: 0.0 });
        bsi.shift(Manual).unwrap();
        bsi.shift(Drive).unwrap();
    }

    #[test]
    fn the_autopilot_drives_off_even_if_the_brake_was_still_pressed() {
        let mut now = Instant::now();
        let mut bsi = Bsi::default();
        bsi.set_route(Route::hamburg_loop());
        bsi.switch_ignition(true, now);
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 20.0 });
        bsi.set_autopilot(true);
        for _ in 0..50 {
            now += DRIVING_TICK;
            bsi.tick(now);
        }
        assert!(bsi.can().speed_kmh() > 20, "{} km/h", bsi.can().speed_kmh());
    }

    #[test]
    fn the_autopilot_is_only_on_while_it_can_drive() {
        let mut now = Instant::now();
        let mut bsi = Bsi::default();
        bsi.set_route(Route::hamburg_loop());
        bsi.set_autopilot(true);
        assert!(!bsi.autopilot(), "the ignition is off");
        bsi.switch_ignition(true, now);
        bsi.set_autopilot(true);
        assert!(bsi.autopilot());
        bsi.switch_ignition(false, now);
        bsi.switch_ignition(true, now);
        assert!(!bsi.autopilot(), "the ignition was off");

        bsi.brake_and_shift(GearSelector::Reverse);
        for _ in 0..30 {
            now += DRIVING_TICK;
            bsi.tick(now);
        }
        assert!(bsi.dynamics().speed_mps() > 0.0);
        bsi.set_autopilot(true);
        assert!(!bsi.autopilot(), "the car rolls backwards");

        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 50.0 });
        for _ in 0..30 {
            now += DRIVING_TICK;
            bsi.tick(now);
        }
        bsi.set_autopilot(true);
        assert!(bsi.autopilot());
        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 50.0 });
        bsi.shift(GearSelector::Park).unwrap();
        assert!(!bsi.autopilot(), "P stops it");
    }

    #[test]
    fn switched_off_the_autopilot_leaves_the_car_where_it_is_and_on_it_drives_on() {
        let mut now = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, now);
        bsi.set_autopilot(true);
        assert!(!bsi.autopilot(), "there is no route");
        bsi.set_route(Route::hamburg_loop());
        bsi.brake_and_shift(GearSelector::Drive);
        let mut drive = |bsi: &mut Bsi, seconds: u32| {
            for _ in 0..seconds * 10 {
                now += DRIVING_TICK;
                bsi.tick(now);
            }
            bsi.can().speed_kmh()
        };
        assert!(drive(&mut bsi, 10) < 10, "off, the car only creeps");
        bsi.set_autopilot(true);
        assert!(drive(&mut bsi, 20) > 40);
        let place = bsi.dynamics().pose().position;
        bsi.set_autopilot(false);
        assert_eq!(bsi.dynamics().pose().position, place);
        assert!(drive(&mut bsi, 60) < 10, "nobody presses the accelerator");
        bsi.set_autopilot(true);
        assert!(drive(&mut bsi, 40) > 40);
    }

    #[test]
    fn a_standing_car_keeps_sending_its_wheel_ticks_while_the_ignition_is_on() {
        let mut now = Instant::now();
        let mut bsi = Bsi::default();
        bsi.switch_ignition(true, now);
        bsi.tick(now);
        for _ in 0..20 {
            now += DRIVING_TICK;
            let messages = bsi.tick(now).messages;
            assert!(matches!(messages[..], [HostMessage::Driving(state)] if state.speed == 0));
        }
        bsi.switch_ignition(false, now);
        assert!(bsi.tick(now + DRIVING_TICK).messages.is_empty());
    }

    #[test]
    fn route_driver_keeps_speed_while_wheel_held_and_hands_back_steering_on_release() {
        let mut bsi = Bsi::default();
        let mut now = Instant::now();
        bsi.switch_ignition(true, now);
        let _ = bsi.set_route(short_tunnel_route());
        bsi.set_autopilot(true);

        // The car drives off by itself at 50 km/h.
        for _ in 0..80 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
        }
        let kmh = bsi.dynamics().speed_mps() * 3.6;
        assert!(kmh > 30.0 && kmh <= 70.0, "expected about 50 km/h, got {kmh}");

        // Pressing a pedal takes ONLY speed; route driver keeps steering.
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 60.0 });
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
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 });
        let _ = bsi.apply_driving(DrivingCommand::Steering(Some(5)));
        let mut saw_gas = false;
        for _ in 0..50 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
            saw_gas |= bsi.dynamics().gas_pedal() > 0.0;
        }
        assert_eq!(bsi.dynamics().inputs().steering_deg.round() as i16, 5);
        let kmh_while_held = bsi.dynamics().speed_mps() * 3.6;
        assert!(
            kmh_while_held > kmh_after_brake + 5.0 && kmh_while_held <= 70.0,
            "route driver must actively accelerate back to road speed while wheel is held: \
             after brake {kmh_after_brake}, while held {kmh_while_held}"
        );
        assert!(saw_gas, "route driver must apply gas while wheel is held");

        // Holding a larger angle then releasing hands steering back smoothly (<= 45°/tick) and
        // actively steers back toward the route.
        let _ = bsi.apply_driving(DrivingCommand::Steering(Some(60)));
        let _ = bsi.apply_driving(DrivingCommand::Steering(None));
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
        assert!(update.messages.is_empty(), "the next tick tells the VUC");
        assert_eq!(bsi.can().speed, 0);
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
        bsi.set_autopilot(true);
        bsi.brake_and_shift(GearSelector::Drive);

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
        bsi.brake_and_shift(GearSelector::Drive);

        // Hold gas pedal and steering wheel, then switch ignition off and release both.
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 40.0, brake: 0.0 });
        let _ = bsi.apply_driving(DrivingCommand::Steering(Some(30)));
        assert_eq!(bsi.dynamics().user_pedals(), Some((40.0, 0.0)));
        assert!(bsi.dynamics().steering_wheel_held());

        let _ = bsi.switch_ignition(false, now);
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 });
        let _ = bsi.apply_driving(DrivingCommand::Steering(None));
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
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 50.0 });
        let _ = bsi.apply_driving(DrivingCommand::Steering(Some(-25)));
        bsi.disconnect_battery();
        let _ = bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 });
        let _ = bsi.apply_driving(DrivingCommand::Steering(None));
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
    fn the_brake_moves_without_ignition_and_start_needs_it() {
        use crate::events::{InputEvent, Key, KeyAction, PanelKey};
        let now = Instant::now();
        let mut bsi = Bsi::default();
        let start =
            InputEvent::Key { key: Key::Panel(PanelKey::StartStop), action: KeyAction::Press };
        bsi.set_locked(false, now);
        assert_eq!(bsi.apply(&start, now), BsiUpdate::default());
        bsi.apply_driving(DrivingCommand::Pedals { gas: 20.0, brake: 0.0 });
        bsi.apply(&start, now);
        assert!(!bsi.can().is_ignition_on(), "the accelerator isn't the brake");

        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 20.0 });
        bsi.apply(&start, now);
        assert!(bsi.can().is_ignition_on());
        bsi.shift(GearSelector::Drive).unwrap();

        bsi.apply_driving(DrivingCommand::Pedals { gas: 0.0, brake: 0.0 });
        bsi.apply(&start, now);
        assert!(!bsi.can().is_ignition_on(), "switching off needs no brake");
    }

    #[test]
    fn free_driving_in_d_creeps_from_start() {
        let mut bsi = Bsi::default();
        let mut now = Instant::now();
        bsi.switch_ignition(true, now);
        bsi.brake_and_shift(GearSelector::Drive);

        // Without a route, shifting to D creeps gently from the start instead of holding 25% brake.
        for _ in 0..40 {
            now += DRIVING_TICK;
            let _ = bsi.tick(now);
            assert_eq!(bsi.dynamics().brake_pedal(), 0.0, "free driving in D must not hold brake");
        }
        let creep_kmh = bsi.dynamics().speed_mps() * 3.6;
        assert!(
            (4.0..=8.0).contains(&creep_kmh),
            "free driving in D must creep from the start, got {creep_kmh:.2} km/h"
        );
    }
}
