//! Pure, time-stepped vehicle kinematics and powertrain model (`state + inputs + dt -> state`).
//!
//! Single source of truth for speed, bicycle-model yaw/lateral acceleration, differential rear
//! wheel ticks, EAT6 gear/RPM, pedals, consumption, range, trips, Stop & Start, and 12 V supply.
//! Zero UI, zero I/O, and zero wall-clock (`Instant`) dependencies.

use std::num::NonZeroU8;
use std::time::Duration;

use nac_broadcast::geo::Position;
use nac_gnss::fix::Fix;
use nac_vuc::can::{
    DrivingState, DrivingTelemetry, Gear, IGNITION_OFF_VOLTAGE_DV, MAX_ACCEL_PEDAL,
    MAX_CONSO_TENTHS, MAX_ODOMETER_TENTHS, MAX_RANGE_KM, MAX_RPM, MAX_STT_SECS,
    MAX_TRIP_DISTANCE_KM, MAX_TRIP_SPEED_KMH, PARKED_IDLE_RPM, RUNNING_VOLTAGE_DV, TripReading,
    WHEEL_TICK_MODULUS,
};

/// Step cadence for active driving simulation (10 Hz keeps `0x0E6` tick deltas < 250 up to 210 km/h).
pub const DRIVING_TICK: Duration = Duration::from_millis(100);
pub const WHEELBASE_M: f64 = 2.840;
pub const STEERING_RATIO: f64 = 15.5;
pub const MAX_STEERING_DEG: f32 = 540.0;
pub const MAX_LATERAL_ACCEL_MPS2: f64 = 9.81;
/// Top speed of the Citroën Grand C4 Picasso II 2.0 BlueHDi 150 EAT6 (public spec: 210 km/h).
pub const MAX_FORWARD_KMH: f32 = 210.0;
pub const MAX_REVERSE_KMH: f32 = 30.0;
pub const INSTANT_CONSO_MIN_KMH: f64 = 30.0;
pub const DEFAULT_FUEL_PCT: u8 = 70;
/// Maximum single simulation step: covers 500 ms hidden-window heartbeats (and ~1 s macOS timer
/// stretch) at real-time speed while ensuring long pauses never jump vehicle state.
pub const MAX_STEP_SECS: f64 = 1.0;
/// Walking-pace speed threshold above which shifting into `P` or reversing direction is refused
/// (verify on the car).
pub const SHIFT_INTERLOCK_KMH: f64 = 5.0;
/// Synthetic duration for which CAN `0x3F0` brake switch pulses on during a selector shift.
pub const SHIFT_BRAKE_SECS: f64 = 0.4;

const INITIAL_ODOMETER_TENTHS: u32 = 100_000; // 10 000.0 km (matches Vehicle::default())
const TANK_LITERS: f64 = 55.0;
// 70% * 55 L / 8.75 * 100 = 440 km (matches the parked cluster artwork).
const BASELINE_AVG_CONSO_L100: f64 = 8.75;
/// Slow rolling distance window (~20 km) for autonomy/range average, independent of trip resets.
const RANGE_EMA_DIST_M: f64 = 20_000.0;
const MAX_LAUNCH_ACCEL_MPS2: f64 = 3.0;
const MAX_BRAKE_MPS2: f64 = 6.0;
const COAST_DECEL_MPS2: f64 = 0.6;
const SHIFT_INTERLOCK_MPS: f64 = SHIFT_INTERLOCK_KMH / 3.6;
const STOP_START_VOLTAGE_DV: u8 = 123;

/// Citroën Grand C4 Picasso II 2.0 BlueHDi 150 (110 kW / 370 Nm) EAT6 (Aisin AM6-III / TF-71SC)
/// gear table `(upper_kmh, rpm_per_kmh)`.
///
/// Public AM6-III internal ratios: 1st 4.043, 2nd 2.370, 3rd 1.555, 4th 1.159, 5th 0.852,
/// 6th 0.671, Reverse 3.192 (gearboxlist.com / auto-data.net). Combined with an estimated ~3.07
/// diesel final drive on 205/55R16 tyres (circumference ~1.985 m), giving ~2 250 rpm at 130 km/h
/// and ~3 630 rpm at 210 km/h (near peak power at 3 750–4 000 rpm). Exact final drive and shift
/// points are estimates.
const EAT6_GEARS: [(f64, f64); 6] =
    [(22.0, 104.2), (42.0, 61.1), (68.0, 40.1), (95.0, 29.9), (120.0, 22.0), (f64::INFINITY, 17.3)];
const REVERSE_RPM_PER_KMH: f64 = 82.3;

/// Rear axle geometry read from vehicle coding (`ERG_OVIP_ATT_DG_*`).
///
/// The default emulator car provides the reference car's values (`019D` = 413, `30` = 48, `0626` =
/// 1574 mm); `from_coding` falls back to those same values only if a key is absent or overridden to
/// zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WheelGeometry {
    pub diameter_mm: u16,
    pub ticks_per_rev: u8,
    pub track_mm: u16,
}

impl Default for WheelGeometry {
    fn default() -> Self {
        Self { diameter_mm: 413, ticks_per_rev: 48, track_mm: 1574 }
    }
}

impl WheelGeometry {
    pub fn from_coding(
        diameter: Option<u16>,
        ticks_per_rev: Option<u8>,
        track: Option<u16>,
    ) -> Self {
        let def = Self::default();
        Self {
            diameter_mm: diameter.filter(|&v| v > 0).unwrap_or(def.diameter_mm),
            ticks_per_rev: ticks_per_rev.filter(|&v| v > 0).unwrap_or(def.ticks_per_rev),
            track_mm: track.filter(|&v| v > 0).unwrap_or(def.track_mm),
        }
    }

    /// Distance per tick in metres (`DPP = D * pi / TICKS_REVOLUTION`, matching `libaccessLomo.so`).
    pub fn meters_per_tick(self) -> f64 {
        (f64::from(self.diameter_mm) * std::f64::consts::PI)
            / (f64::from(self.ticks_per_rev) * 1000.0)
    }

    pub fn track_m(self) -> f64 {
        f64::from(self.track_mm) / 1000.0
    }
}

/// Driver's transmission selector position (`P`, `R`, `N`, `D`, `M`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GearSelector {
    #[default]
    Park,
    Reverse,
    Neutral,
    Drive,
    Manual,
}

impl GearSelector {
    pub const ALL: [Self; 5] =
        [Self::Park, Self::Reverse, Self::Neutral, Self::Drive, Self::Manual];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Park => "P",
            Self::Reverse => "R",
            Self::Neutral => "N",
            Self::Drive => "D",
            Self::Manual => "M",
        }
    }

    pub const fn is_forward(self) -> bool {
        matches!(self, Self::Drive | Self::Manual)
    }

    pub const fn max_speed_kmh(self) -> f32 {
        match self {
            Self::Park | Self::Neutral => 0.0,
            Self::Reverse => MAX_REVERSE_KMH,
            Self::Drive | Self::Manual => MAX_FORWARD_KMH,
        }
    }
}

/// Reason a requested gear selector change via [`super::Bsi::shift`] was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShiftRejected {
    BatteryDisconnected,
    IgnitionOff,
    MovingIntoPark,
    DirectionChangeWhileMoving,
}

impl ShiftRejected {
    pub const fn reason(self) -> &'static str {
        match self {
            Self::BatteryDisconnected => "Battery is disconnected.",
            Self::IgnitionOff => "Switch the ignition on before shifting.",
            Self::MovingIntoPark => "Slow below 5 km/h before shifting to Park.",
            Self::DirectionChangeWhileMoving => "Slow below 5 km/h before reversing direction.",
        }
    }
}

/// Which onboard computer trip counter (`0x2A1` Trip 1 or `0x261` Trip 2) to reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Trip {
    One = 0,
    Two = 1,
}

/// Non-gear driving control change routed from the sidebar or CAN `0x1A9` trip reset.
/// Selector changes go through the single [`super::Bsi::shift`] entry point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrivingCommand {
    TargetSpeed(u16),
    Stop,
    Steering(i16),
    Fuel(u8),
    ResetTrip(Trip),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrivingInputs {
    pub gear_selector: GearSelector,
    pub target_speed_kmh: f32,
    pub steering_deg: f32,
    pub fuel_level_pct: u8,
}

impl Default for DrivingInputs {
    fn default() -> Self {
        Self {
            gear_selector: GearSelector::Park,
            target_speed_kmh: 0.0,
            steering_deg: 0.0,
            fuel_level_pct: DEFAULT_FUEL_PCT,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct WheelCounter {
    ticks: u16,
    frac: f64,
}

impl WheelCounter {
    fn advance(&mut self, ds_m: f64, dpp: f64) {
        self.frac += ds_m.max(0.0) / dpp;
        let whole = self.frac.floor();
        self.frac -= whole;
        let modulus = u64::from(WHEEL_TICK_MODULUS);
        self.ticks = ((u64::from(self.ticks) + (whole as u64) % modulus) % modulus) as u16;
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TripAccumulator {
    distance_m: f64,
    elapsed_s: f64,
    fuel_liters: f64,
}

impl TripAccumulator {
    fn record_if_active(&mut self, ds_m: f64, dt_s: f64, fuel_l: f64) {
        if ds_m > 0.0 || self.distance_m > 0.0 {
            self.distance_m += ds_m;
            self.elapsed_s += dt_s;
            self.fuel_liters += fuel_l;
        }
    }

    fn avg_l100(&self) -> Option<f64> {
        (self.distance_m >= 100.0).then(|| self.fuel_liters / (self.distance_m / 100_000.0))
    }

    fn reading(&self) -> TripReading {
        TripReading {
            distance_km: ((self.distance_m / 1000.0).floor() as u16).min(MAX_TRIP_DISTANCE_KM),
            avg_speed_kmh: (self.distance_m >= 50.0 && self.elapsed_s > 0.0).then(|| {
                (((self.distance_m / self.elapsed_s) * 3.6).round() as u8).min(MAX_TRIP_SPEED_KMH)
            }),
            avg_consumption_tenths: self
                .avg_l100()
                .map(|v| ((v * 10.0).round() as u16).min(MAX_CONSO_TENTHS)),
        }
    }
}

/// Wraps an angle in degrees strictly into `[0.0, 360.0)`, avoiding IEEE-754 `-0.0` and the
/// `(-2.84e-14, 0.0).rem_euclid(360.0) == 360.0` rounding corner case.
fn wrap_degrees(deg: f64) -> f64 {
    let wrapped = deg.rem_euclid(360.0);
    if wrapped == 0.0 || wrapped >= 360.0 { 0.0 } else { wrapped }
}

#[derive(Clone, Copy, Debug)]
struct GeoPose {
    position: Position,
    altitude_m: f64,
    heading_deg: f64,
}

impl Default for GeoPose {
    fn default() -> Self {
        Self::at(Fix::PARKED)
    }
}

impl GeoPose {
    fn at(origin: Fix) -> Self {
        Self {
            position: Position::new(origin.latitude, origin.longitude),
            altitude_m: origin.altitude,
            heading_deg: wrap_degrees(origin.course),
        }
    }

    fn advance(&mut self, ds_m: f64, omega: f64, dt_s: f64, reverse: bool) {
        let dir = if reverse { -1.0 } else { 1.0 };
        let d_heading_deg = -(omega * dir).to_degrees() * dt_s;
        let mid_heading = wrap_degrees(self.heading_deg + 0.5 * d_heading_deg);
        let bearing = if reverse { wrap_degrees(mid_heading + 180.0) } else { mid_heading };
        self.position = self.position.moved(bearing, ds_m / 1000.0);
        self.heading_deg = wrap_degrees(self.heading_deg + d_heading_deg);
    }

    fn fix(&self, speed_mps: f64, reverse: bool) -> Fix {
        let course =
            if reverse { wrap_degrees(self.heading_deg + 180.0) } else { self.heading_deg };
        Fix {
            latitude: self.position.latitude,
            longitude: self.position.longitude,
            altitude: self.altitude_m,
            speed: speed_mps,
            course,
        }
    }
}

/// Pure time-stepped vehicle dynamics state; derived outputs (gear, RPM, pedals, consumption,
/// lateral acceleration, yaw rate, GNSS fix) are pure functions of this state.
#[derive(Clone, Debug)]
pub struct VehicleDynamics {
    geometry: WheelGeometry,
    pose: GeoPose,
    inputs: DrivingInputs,
    speed_mps: f64,
    accel_mps2: f64,
    odometer_delta_m: f64,
    wheel_rl: WheelCounter,
    wheel_rr: WheelCounter,
    trips: [TripAccumulator; 2],
    range_avg_l100: f64,
    stt_secs: f64,
    stt_active: bool,
    has_driven: bool,
    moving_reverse: bool,
    shift_brake_remaining_s: f64,
}

impl Default for VehicleDynamics {
    fn default() -> Self {
        Self::new(WheelGeometry::default())
    }
}

impl VehicleDynamics {
    pub fn new(geometry: WheelGeometry) -> Self {
        Self {
            geometry,
            pose: GeoPose::default(),
            inputs: DrivingInputs::default(),
            speed_mps: 0.0,
            accel_mps2: 0.0,
            odometer_delta_m: 0.0,
            wheel_rl: WheelCounter::default(),
            wheel_rr: WheelCounter::default(),
            trips: [TripAccumulator::default(); 2],
            range_avg_l100: BASELINE_AVG_CONSO_L100,
            stt_secs: 0.0,
            stt_active: false,
            has_driven: false,
            moving_reverse: false,
            shift_brake_remaining_s: 0.0,
        }
    }

    pub const fn inputs(&self) -> DrivingInputs {
        self.inputs
    }

    pub const fn speed_mps(&self) -> f64 {
        self.speed_mps
    }

    pub fn set_geometry(&mut self, geometry: WheelGeometry) {
        self.geometry = geometry;
    }

    /// Resets geographic pose to parked at `origin` for a fresh boot.
    pub fn set_origin(&mut self, origin: Fix) {
        if origin.is_valid() {
            self.pose = GeoPose::at(origin);
        }
    }

    /// Current GNSS fix projected from the same motion state that drives wheel ticks and CAN speed.
    pub fn gnss_fix(&self) -> Fix {
        self.pose.fix(self.speed_mps, self.is_reverse())
    }

    /// True whenever the car is in Reverse or still rolling backward in Neutral.
    pub(super) fn is_reverse(&self) -> bool {
        self.moving_reverse || self.inputs.gear_selector == GearSelector::Reverse
    }

    fn lat_accel(&self, speed_mps: f64) -> f64 {
        let kappa =
            (f64::from(self.inputs.steering_deg).to_radians() / STEERING_RATIO).tan() / WHEELBASE_M;
        (speed_mps * speed_mps * kappa).clamp(-MAX_LATERAL_ACCEL_MPS2, MAX_LATERAL_ACCEL_MPS2)
    }

    /// Bicycle-model lateral acceleration clamped to tyre grip (~1 g).
    pub fn lateral_accel_mps2(&self) -> f64 {
        self.lat_accel(self.speed_mps)
    }

    /// Yaw rate in rad/s (positive left/CCW forward; sign flips in reverse).
    pub fn yaw_rate_rad_s(&self) -> f64 {
        if self.speed_mps <= 0.01 {
            return 0.0;
        }
        let dir = if self.is_reverse() { -1.0 } else { 1.0 };
        (self.lat_accel(self.speed_mps) / self.speed_mps) * dir
    }

    /// Checks whether shifting to `to` is allowed at the current speed and direction of travel.
    /// Above walking pace (`> 5 km/h`), `P` and forward/reverse reversals are refused while `N`
    /// and `D <-> M` remain permitted.
    pub fn check_shift(&self, to: GearSelector) -> Result<(), ShiftRejected> {
        if to == self.inputs.gear_selector
            || to == GearSelector::Neutral
            || self.speed_mps <= SHIFT_INTERLOCK_MPS
        {
            return Ok(());
        }
        if to == GearSelector::Park {
            return Err(ShiftRejected::MovingIntoPark);
        }
        let rolling_reverse = self.is_reverse();
        if (to == GearSelector::Reverse && !rolling_reverse) || (to.is_forward() && rolling_reverse)
        {
            return Err(ShiftRejected::DirectionChangeWhileMoving);
        }
        Ok(())
    }

    /// Single gear-shift entry point for the pure dynamics model: enforces the moving interlock,
    /// takes over current speed when re-engaging `D`/`M`/`R` from coasting `N`, and pulses the
    /// synthetic shift brake window on selector transitions.
    pub fn shift(&mut self, to: GearSelector) -> Result<(), ShiftRejected> {
        self.check_shift(to)?;
        let from = self.inputs.gear_selector;
        if to == from {
            return Ok(());
        }
        let coasting_takeover = from == GearSelector::Neutral
            && self.speed_mps > 0.1
            && ((to.is_forward() && !self.moving_reverse)
                || (to == GearSelector::Reverse && self.moving_reverse));
        let reversing_direction = (to == GearSelector::Reverse && !self.is_reverse())
            || (to.is_forward() && self.is_reverse());
        if reversing_direction {
            self.speed_mps = 0.0;
            self.accel_mps2 = 0.0;
            self.moving_reverse = false;
        }
        self.inputs.gear_selector = to;
        self.inputs.target_speed_kmh = if reversing_direction {
            0.0
        } else if coasting_takeover {
            ((self.speed_mps * 3.6).round() as f32).clamp(0.0, to.max_speed_kmh())
        } else {
            self.inputs.target_speed_kmh.clamp(0.0, to.max_speed_kmh())
        };
        if !to.is_forward() {
            self.stt_active = false;
        }
        self.shift_brake_remaining_s = SHIFT_BRAKE_SECS;
        Ok(())
    }

    pub fn apply_command(&mut self, cmd: DrivingCommand) {
        match cmd {
            DrivingCommand::TargetSpeed(kmh) => {
                self.inputs.target_speed_kmh =
                    f32::from(kmh).clamp(0.0, self.inputs.gear_selector.max_speed_kmh());
            }
            DrivingCommand::Stop => self.inputs.target_speed_kmh = 0.0,
            DrivingCommand::Steering(deg) => {
                self.inputs.steering_deg =
                    f32::from(deg).clamp(-MAX_STEERING_DEG, MAX_STEERING_DEG);
            }
            DrivingCommand::Fuel(pct) => self.inputs.fuel_level_pct = pct.min(100),
            DrivingCommand::ResetTrip(trip) => {
                self.trips[trip as usize] = TripAccumulator::default();
            }
        }
    }

    /// Returns motion and driver controls to parked while preserving cumulative car counters
    /// (odometer, trips, wheel ticks, STT time, fuel level, and range average).
    pub fn reset_motion_to_parked(&mut self) {
        self.inputs.gear_selector = GearSelector::Park;
        self.inputs.target_speed_kmh = 0.0;
        self.inputs.steering_deg = 0.0;
        self.speed_mps = 0.0;
        self.accel_mps2 = 0.0;
        self.stt_active = false;
        self.has_driven = false;
        self.moving_reverse = false;
        self.shift_brake_remaining_s = 0.0;
    }

    /// True while periodic simulation ticks are needed (moving, accelerating/braking, pulsing the
    /// shift brake, or Stop & Start actively counting below its saturation ceiling).
    pub fn needs_tick(&self, effective_target_kmh: f32, stt_enabled: bool) -> bool {
        self.speed_mps > 0.001
            || effective_target_kmh > 0.05
            || self.shift_brake_remaining_s > 0.0
            || (stt_enabled && self.stt_active && self.stt_secs < f64::from(MAX_STT_SECS))
    }

    pub fn trip_tenths_km(&self) -> u32 {
        (self.trips[0].distance_m / 100.0).floor() as u32
    }

    /// Advances vehicle kinematics and cumulative counters by `dt` (clamped to [`MAX_STEP_SECS`]).
    pub fn step(
        &mut self,
        dt: Duration,
        ignition_on: bool,
        battery_connected: bool,
        stt_enabled: bool,
        effective_target_kmh: f32,
    ) {
        if !battery_connected {
            self.reset_motion_to_parked();
            return;
        }
        let dt_s = dt.as_secs_f64().clamp(0.0, MAX_STEP_SECS);
        let target_kmh = if ignition_on {
            f64::from(effective_target_kmh.clamp(0.0, self.inputs.gear_selector.max_speed_kmh()))
        } else {
            0.0
        };
        let target_mps = target_kmh / 3.6;
        let prev_speed = self.speed_mps;
        if dt_s > 0.0 {
            self.shift_brake_remaining_s = (self.shift_brake_remaining_s - dt_s).max(0.0);
            let diff = target_mps - prev_speed;
            if diff > 0.05 && ignition_on {
                let max_accel = max_accel_mps2(prev_speed * 3.6);
                let rate = (diff / 0.5).clamp(0.15, max_accel);
                self.speed_mps = (prev_speed + rate * dt_s).min(target_mps);
            } else if diff < -0.05 {
                let decel = if self.inputs.gear_selector == GearSelector::Neutral {
                    COAST_DECEL_MPS2
                } else {
                    (-diff / 0.5).clamp(COAST_DECEL_MPS2, MAX_BRAKE_MPS2)
                };
                self.speed_mps = (prev_speed - decel * dt_s).max(target_mps).max(0.0);
            } else {
                self.speed_mps = target_mps.max(0.0);
            }
            if self.speed_mps <= 0.001 {
                self.speed_mps = 0.0;
                self.accel_mps2 = 0.0;
            } else {
                self.accel_mps2 = (self.speed_mps - prev_speed) / dt_s;
            }
        }
        let step_reverse = self.is_reverse();
        if self.speed_mps <= 0.01 {
            self.moving_reverse = false;
        } else if self.inputs.gear_selector == GearSelector::Reverse {
            self.moving_reverse = true;
        } else if self.inputs.gear_selector.is_forward() {
            self.moving_reverse = false;
        }
        if self.speed_mps > 0.5 {
            self.has_driven = true;
        }

        let avg_speed = 0.5 * (prev_speed + self.speed_mps);
        let ds_m = avg_speed * dt_s;
        if ds_m > 0.0 {
            let omega = if avg_speed > 0.01 { self.lat_accel(avg_speed) / avg_speed } else { 0.0 };
            let delta = omega * (self.geometry.track_m() * 0.5) * dt_s;
            let dpp = self.geometry.meters_per_tick();
            self.wheel_rl.advance(ds_m - delta, dpp);
            self.wheel_rr.advance(ds_m + delta, dpp);
            self.odometer_delta_m += ds_m;
            self.pose.advance(ds_m, omega, dt_s, step_reverse);
        }

        self.stt_active = ignition_on
            && stt_enabled
            && self.has_driven
            && self.inputs.gear_selector.is_forward()
            && self.speed_mps < 0.01
            && target_kmh < 0.1;
        if self.stt_active {
            self.stt_secs = (self.stt_secs + dt_s).min(f64::from(MAX_STT_SECS));
        }

        if ignition_on {
            let speed_kmh = self.speed_mps * 3.6;
            let inst_l100 = instant_l100(speed_kmh, self.accel_mps2);
            let fuel_l = if self.stt_active {
                0.0
            } else if speed_kmh < 0.5 {
                0.6 * (dt_s / 3600.0)
            } else {
                (inst_l100 / 100.0) * (ds_m / 1000.0)
            };
            if ds_m > 0.0 && !self.stt_active {
                let alpha = (ds_m / RANGE_EMA_DIST_M).min(0.05);
                self.range_avg_l100 += alpha * (inst_l100.clamp(2.5, 25.0) - self.range_avg_l100);
            }
            for trip in &mut self.trips {
                trip.record_if_active(ds_m, dt_s, fuel_l);
            }
        }
    }

    pub fn can_state(&self, ignition_on: bool, battery_connected: bool) -> DrivingState {
        let speed_kmh = self.speed_mps * 3.6;
        let running = battery_connected && ignition_on && !self.stt_active;
        let (gear_num, rpm_ratio) = eat6_gear(speed_kmh);
        let gear = match self.inputs.gear_selector {
            GearSelector::Park => Gear::Park,
            GearSelector::Reverse => Gear::Reverse,
            GearSelector::Neutral => Gear::Neutral,
            GearSelector::Drive => Gear::Drive(NonZeroU8::new(gear_num)),
            GearSelector::Manual => Gear::Manual(NonZeroU8::new(gear_num)),
        };
        let rpm = if !running {
            0
        } else {
            let raw = match self.inputs.gear_selector {
                GearSelector::Park | GearSelector::Neutral => f64::from(PARKED_IDLE_RPM),
                GearSelector::Reverse => speed_kmh * REVERSE_RPM_PER_KMH,
                GearSelector::Drive | GearSelector::Manual => speed_kmh * rpm_ratio,
            };
            (raw.round().clamp(f64::from(PARKED_IDLE_RPM), 4800.0) as u16).min(MAX_RPM)
        };
        let (accel_pedal, model_brake) = derive_pedals(
            battery_connected && ignition_on,
            self.inputs.gear_selector,
            self.speed_mps,
            self.accel_mps2,
        );
        let brake = model_brake || self.shift_brake_remaining_s > 0.0;
        let instant_consumption_tenths =
            (running && speed_kmh >= INSTANT_CONSO_MIN_KMH).then(|| {
                ((instant_l100(speed_kmh, self.accel_mps2) * 10.0).round() as u16)
                    .min(MAX_CONSO_TENTHS)
            });
        let range_km = (((f64::from(self.inputs.fuel_level_pct) / 100.0) * TANK_LITERS
            / self.range_avg_l100.clamp(3.0, 25.0)
            * 100.0)
            .round() as u16)
            .min(MAX_RANGE_KM);
        let battery_voltage_dv = match (battery_connected, ignition_on, self.stt_active) {
            (false, _, _) => 0,
            (true, false, _) => IGNITION_OFF_VOLTAGE_DV,
            (true, true, true) => STOP_START_VOLTAGE_DV,
            (true, true, false) => RUNNING_VOLTAGE_DV,
        };
        let odometer = INITIAL_ODOMETER_TENTHS
            .saturating_add((self.odometer_delta_m / 100.0).floor() as u32)
            .min(MAX_ODOMETER_TENTHS);
        DrivingState {
            speed: (self.speed_mps * 360.0).round() as u16,
            gear,
            handbrake: self.inputs.gear_selector == GearSelector::Park,
            odometer,
            telemetry: DrivingTelemetry {
                rpm,
                accel_pedal: accel_pedal.min(MAX_ACCEL_PEDAL),
                brake: battery_connected && brake,
                steering_decideg: (f64::from(self.inputs.steering_deg) * 10.0).round() as i16,
                wheel_ticks_rl: self.wheel_rl.ticks % WHEEL_TICK_MODULUS,
                wheel_ticks_rr: self.wheel_rr.ticks % WHEEL_TICK_MODULUS,
                fuel_level_pct: self.inputs.fuel_level_pct.min(100),
                instant_consumption_tenths,
                range_km,
                trip1: self.trips[0].reading(),
                trip2: self.trips[1].reading(),
                stt_secs: (self.stt_secs.floor() as u16).min(MAX_STT_SECS),
                battery_voltage_dv,
            },
        }
    }
}

/// Power-limited full-throttle acceleration estimate for the 150 hp / 1 550 kg diesel up to
/// 210 km/h (gives ~10–11 s 0–100 km/h and smooth roll-off near top speed).
fn max_accel_mps2(speed_kmh: f64) -> f64 {
    (MAX_LAUNCH_ACCEL_MPS2 * (1.0 - (speed_kmh / 235.0).powi(2))).clamp(0.45, MAX_LAUNCH_ACCEL_MPS2)
}

fn eat6_gear(speed_kmh: f64) -> (u8, f64) {
    EAT6_GEARS
        .iter()
        .enumerate()
        .find(|&(_, &(upper, _))| speed_kmh < upper)
        .map_or((6, EAT6_GEARS[5].1), |(i, &(_, ratio))| ((i + 1) as u8, ratio))
}

fn derive_pedals(powered: bool, sel: GearSelector, speed_mps: f64, accel: f64) -> (u8, bool) {
    let hold_brake = speed_mps < 0.05 && (sel.is_forward() || sel == GearSelector::Reverse);
    if !powered {
        return (0, hold_brake);
    }
    if accel > 0.05 {
        let max_a = max_accel_mps2(speed_mps * 3.6);
        (((accel / max_a).min(1.0) * 180.0 + 20.0).round() as u8, false)
    } else if accel < -COAST_DECEL_MPS2 - 0.05 {
        (0, true)
    } else if speed_mps > 0.1 {
        (((speed_mps * 3.6 / f64::from(MAX_FORWARD_KMH)) * 100.0 + 18.0).round() as u8, false)
    } else {
        (0, hold_brake)
    }
}

/// Simple steady-speed + load fuel consumption estimate (L/100 km) for the 2.0 BlueHDi 150 EAT6:
/// ~4.2 L/100 at 70 km/h, ~5.3 at 120 km/h, ~12.4 at 210 km/h, 0.0 on fuel-cut overrun.
fn instant_l100(speed_kmh: f64, accel_mps2: f64) -> f64 {
    if accel_mps2 < -0.35 && speed_kmh > 20.0 {
        0.0
    } else {
        (4.2 + 0.00042 * (speed_kmh - 70.0).powi(2) + accel_mps2.max(0.0) * 4.0).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use nac_vuc::protocol::HostMessage;

    use super::*;

    #[test]
    fn wheel_ticks_speed_and_distance_agree_for_any_coding_and_wrap_at_32767() {
        for geom in
            [WheelGeometry::default(), WheelGeometry::from_coding(Some(650), Some(96), Some(1600))]
        {
            let mut dyn_state = VehicleDynamics::new(geom);
            dyn_state.shift(GearSelector::Drive).unwrap();
            dyn_state.apply_command(DrivingCommand::TargetSpeed(90));
            dyn_state.apply_command(DrivingCommand::Steering(90));

            let dt = Duration::from_millis(100);
            let mut total_rl: u64 = 0;
            let mut total_rr: u64 = 0;
            let mut prev_rl: u16 = 0;
            let mut prev_rr: u16 = 0;
            let mut saw_wrap = false;
            let mut integrated_m = 0.0;

            for _ in 0..1400 {
                let prev_v = dyn_state.speed_mps();
                dyn_state.step(dt, true, true, true, 90.0);
                let next_v = dyn_state.speed_mps();
                integrated_m += 0.5 * (prev_v + next_v) * dt.as_secs_f64();

                let t = dyn_state.can_state(true, true).telemetry;
                assert!(t.wheel_ticks_rl < WHEEL_TICK_MODULUS);
                assert!(t.wheel_ticks_rr < WHEEL_TICK_MODULUS);
                if t.wheel_ticks_rl < prev_rl || t.wheel_ticks_rr < prev_rr {
                    saw_wrap = true;
                }
                total_rl += (u64::from(t.wheel_ticks_rl) + u64::from(WHEEL_TICK_MODULUS)
                    - u64::from(prev_rl))
                    % u64::from(WHEEL_TICK_MODULUS);
                total_rr += (u64::from(t.wheel_ticks_rr) + u64::from(WHEEL_TICK_MODULUS)
                    - u64::from(prev_rr))
                    % u64::from(WHEEL_TICK_MODULUS);
                prev_rl = t.wheel_ticks_rl;
                prev_rr = t.wheel_ticks_rr;
            }
            assert!(saw_wrap, "ticks must wrap cleanly modulo 32767 for {geom:?}");
            assert!(total_rr > total_rl, "left turn: outer RR wheel turns faster than inner RL");

            let avg_tick_dist_m = 0.5 * (total_rl + total_rr) as f64 * geom.meters_per_tick();
            assert!((avg_tick_dist_m - integrated_m).abs() < 0.2);
            let can = dyn_state.can_state(true, true);
            assert!((can.speed as f64 / 100.0 - 90.0).abs() < 0.5);
            assert!(can.odometer > 100_000 + 25);
        }
    }

    #[test]
    fn top_speed_210_clamps_lateral_accel_to_one_g_and_hides_conso_below_30() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(25));
        for _ in 0..80 {
            d.step(Duration::from_millis(100), true, true, true, 25.0);
        }
        assert_eq!(d.can_state(true, true).telemetry.instant_consumption_tenths, None);

        d.apply_command(DrivingCommand::TargetSpeed(210));
        d.apply_command(DrivingCommand::Steering(540));
        for _ in 0..600 {
            d.step(Duration::from_millis(100), true, true, true, 210.0);
        }
        let state = d.can_state(true, true);
        assert_eq!(state.speed, 21_000, "reaches 210.00 km/h top speed");
        assert_eq!(state.gear, Gear::Drive(NonZeroU8::new(6)));
        assert!(
            (3500..=3800).contains(&state.telemetry.rpm),
            "210 km/h in 6th sits near peak power (~3633 rpm), got {}",
            state.telemetry.rpm
        );
        assert!(d.lateral_accel_mps2().abs() <= MAX_LATERAL_ACCEL_MPS2 + 1e-6);
        assert!(d.yaw_rate_rad_s() > 0.0);
        assert!(state.telemetry.instant_consumption_tenths.is_some());
        assert_eq!(d.shift(GearSelector::Park), Err(ShiftRejected::MovingIntoPark));
        assert_eq!(d.shift(GearSelector::Reverse), Err(ShiftRejected::DirectionChangeWhileMoving));
        assert_eq!(d.inputs().gear_selector, GearSelector::Drive);
    }

    #[test]
    fn large_dt_gap_is_clamped_so_vehicle_never_jumps() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(120));
        d.step(Duration::from_secs(60), true, true, true, 120.0);
        assert!(
            d.speed_mps() <= MAX_LAUNCH_ACCEL_MPS2 * MAX_STEP_SECS + 1e-6,
            "60 s stall must clamp to MAX_STEP_SECS ({MAX_STEP_SECS} s), got {:.2} m/s",
            d.speed_mps()
        );
    }

    #[test]
    fn braking_to_standstill_in_neutral_clears_brake_and_coasting_reengage_keeps_speed() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(90));
        for _ in 0..120 {
            d.step(Duration::from_millis(100), true, true, true, 90.0);
        }
        assert!(d.speed_mps() * 3.6 > 85.0);

        // Shift D -> N while coasting, then N -> M takes over current speed as target.
        d.shift(GearSelector::Neutral).unwrap();
        for _ in 0..10 {
            d.step(Duration::from_millis(100), true, true, true, 0.0);
        }
        let coasting_kmh = d.speed_mps() * 3.6;
        assert!(coasting_kmh > 60.0);
        d.shift(GearSelector::Manual).unwrap();
        assert!(
            (f64::from(d.inputs().target_speed_kmh) - coasting_kmh).abs() <= 1.0,
            "N -> M must take over coasting speed ({coasting_kmh:.1}), got {}",
            d.inputs().target_speed_kmh
        );

        // Braking to a full stop in Neutral clears accel & brake (no stuck brake at standstill).
        d.shift(GearSelector::Neutral).unwrap();
        for _ in 0..500 {
            d.step(Duration::from_millis(100), true, true, true, 0.0);
        }
        assert_eq!(d.speed_mps(), 0.0);
        assert!(!d.can_state(true, true).telemetry.brake, "brake must clear at standstill in N");
    }

    #[test]
    fn range_evolves_smoothly_and_ignores_trip_resets() {
        let mut d = VehicleDynamics::default();
        assert_eq!(d.can_state(true, true).telemetry.range_km, 440);
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(100));
        for _ in 0..290 {
            d.step(Duration::from_millis(100), true, true, true, 100.0);
        }
        let range_after_29s = d.can_state(true, true).telemetry.range_km;
        assert!(
            (435..=465).contains(&range_after_29s),
            "29 s drive must not jump range abruptly, got {range_after_29s} km"
        );
        d.apply_command(DrivingCommand::ResetTrip(Trip::One));
        d.apply_command(DrivingCommand::ResetTrip(Trip::Two));
        assert_eq!(
            d.can_state(true, true).telemetry.range_km,
            range_after_29s,
            "resetting Trip 1/2 must not jump autonomy range"
        );
    }

    #[test]
    fn every_reachable_model_state_round_trips_through_host_message_driving() {
        let assert_round_trip = |state: DrivingState| {
            let line = HostMessage::Driving(state).line();
            assert_eq!(
                HostMessage::parse(line.trim_end()),
                Ok(Some(HostMessage::Driving(state))),
                "wire line must parse back cleanly: {line:?}"
            );
        };

        let mut d = VehicleDynamics::default();
        for fuel in [0, 50, 100] {
            d.apply_command(DrivingCommand::Fuel(fuel));
            assert_round_trip(d.can_state(false, false));
            assert_round_trip(d.can_state(false, true));
            assert_round_trip(d.can_state(true, true));
        }

        // Sweep full forward speed range including hard accel, 210 km/h cruise, and hard braking.
        d.shift(GearSelector::Drive).unwrap();
        for &(target, steer, steps) in
            &[(210u16, 540i16, 15usize), (210, -540, 600), (0, 0, 150), (40, 180, 60)]
        {
            d.apply_command(DrivingCommand::TargetSpeed(target));
            d.apply_command(DrivingCommand::Steering(steer));
            for _ in 0..steps {
                d.step(Duration::from_millis(100), true, true, true, f32::from(target));
                assert_round_trip(d.can_state(true, true));
            }
        }
        // Reverse & Manual modes.
        d.reset_motion_to_parked();
        d.shift(GearSelector::Reverse).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(30));
        d.apply_command(DrivingCommand::Steering(-360));
        for _ in 0..40 {
            d.step(Duration::from_millis(100), true, true, true, 30.0);
            assert_round_trip(d.can_state(true, true));
        }
        d.reset_motion_to_parked();
        d.shift(GearSelector::Manual).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(130));
        for _ in 0..100 {
            d.step(Duration::from_millis(100), true, true, true, 130.0);
            assert_round_trip(d.can_state(true, true));
        }
    }

    #[test]
    fn reverse_flips_yaw_sign_and_stt_stops_ticking_when_disabled() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Reverse).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(20));
        d.apply_command(DrivingCommand::Steering(180));
        for _ in 0..40 {
            d.step(Duration::from_millis(100), true, true, true, 20.0);
        }
        assert!(d.yaw_rate_rad_s() < 0.0, "left lock in reverse flips yaw sign");

        d.reset_motion_to_parked();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(40));
        for _ in 0..60 {
            d.step(Duration::from_millis(100), true, true, true, 40.0);
        }
        d.apply_command(DrivingCommand::Stop);
        for _ in 0..80 {
            d.step(Duration::from_millis(100), true, true, true, 0.0);
        }
        assert!(d.needs_tick(0.0, true));
        assert_eq!(d.can_state(true, true).telemetry.rpm, 0);
        assert!(!d.needs_tick(0.0, false), "STT disabled does not spin 10 Hz timer");
    }

    #[test]
    fn parked_defaults_match_static_dials_and_fuel_slider_updates_range() {
        let mut d = VehicleDynamics::default();
        let parked = d.can_state(true, true).telemetry;
        assert_eq!(parked.rpm, PARKED_IDLE_RPM);
        assert_eq!(parked.battery_voltage_dv, RUNNING_VOLTAGE_DV);
        assert_eq!(parked.fuel_level_pct, DEFAULT_FUEL_PCT);
        assert_eq!(parked.range_km, 440);
        assert_eq!(parked.instant_consumption_tenths, None);

        d.apply_command(DrivingCommand::Fuel(35));
        assert_eq!(d.can_state(true, true).telemetry.range_km, 220);
        assert_eq!(d.can_state(false, true).telemetry.battery_voltage_dv, IGNITION_OFF_VOLTAGE_DV);
        assert_eq!(d.can_state(false, false).telemetry.battery_voltage_dv, 0);
    }

    #[test]
    fn parked_gnss_fix_matches_fix_parked_and_set_origin_resets_pose() {
        let mut d = VehicleDynamics::default();
        assert_eq!(d.gnss_fix(), Fix::PARKED);
        let mut imu = nac_gnss::motion::Motion::default();
        assert_eq!(imu.update(0.0, &d.gnss_fix()), nac_gnss::motion::Inertia::AT_REST);

        let munich =
            Fix { latitude: 48.1351, longitude: 11.5820, altitude: 519.0, speed: 0.0, course: 0.0 };
        d.set_origin(munich);
        assert_eq!(d.gnss_fix(), munich);
        // Invalid origin is ignored.
        d.set_origin(Fix { latitude: 95.0, ..munich });
        assert_eq!(d.gnss_fix(), munich);
    }

    #[test]
    fn gnss_distance_wheel_ticks_and_imu_agree_across_straight_curve_and_reverse() {
        use nac_gnss::motion::{Inertia, Motion};

        let mut d = VehicleDynamics::default();
        let munich =
            Fix { latitude: 48.1351, longitude: 11.5820, altitude: 519.0, speed: 0.0, course: 0.0 };
        d.set_origin(munich);
        let dt = Duration::from_millis(100);

        // 1. Straight drive north at 90 km/h: GNSS path matches rear wheel ticks.
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(90));
        let mut prev_pos = Position::new(munich.latitude, munich.longitude);
        let mut gnss_path_m = 0.0;
        let mut total_rl: u64 = 0;
        let mut total_rr: u64 = 0;
        let mut prev_rl: u16 = 0;
        let mut prev_rr: u16 = 0;
        let mut imu = Motion::default();
        let mut t_s = 0.0;
        for step in 0..300 {
            d.step(dt, true, true, true, 90.0);
            t_s += 0.1;
            let fix = d.gnss_fix();
            let pos = Position::new(fix.latitude, fix.longitude);
            gnss_path_m += prev_pos.distance_km(&pos) * 1000.0;
            prev_pos = pos;
            let t = d.can_state(true, true).telemetry;
            total_rl += (u64::from(t.wheel_ticks_rl) + u64::from(WHEEL_TICK_MODULUS)
                - u64::from(prev_rl))
                % u64::from(WHEEL_TICK_MODULUS);
            total_rr += (u64::from(t.wheel_ticks_rr) + u64::from(WHEEL_TICK_MODULUS)
                - u64::from(prev_rr))
                % u64::from(WHEEL_TICK_MODULUS);
            prev_rl = t.wheel_ticks_rl;
            prev_rr = t.wheel_ticks_rr;
            if step % 10 == 0 {
                imu.update(t_s, &fix);
            }
        }
        let tick_dist_m =
            0.5 * (total_rl + total_rr) as f64 * WheelGeometry::default().meters_per_tick();
        assert!(
            (gnss_path_m - tick_dist_m).abs() < 0.5,
            "straight GNSS {gnss_path_m} vs ticks {tick_dist_m}"
        );
        let straight_end = d.gnss_fix();
        assert!((straight_end.speed - 25.0).abs() < 0.05);
        assert_eq!(straight_end.course, 0.0);
        assert!(straight_end.latitude > munich.latitude);

        // 2. Curved drive (72 km/h, 180 deg left): GNSS arc, wheel ticks, and 1 Hz IMU match.
        d.apply_command(DrivingCommand::TargetSpeed(72));
        d.apply_command(DrivingCommand::Steering(180));
        let mut curve_gnss_m = 0.0;
        let mut curve_rl: u64 = 0;
        let mut curve_rr: u64 = 0;
        let mut last_inertia = Inertia::AT_REST;
        for step in 0..200 {
            d.step(dt, true, true, true, 72.0);
            t_s += 0.1;
            let fix = d.gnss_fix();
            let pos = Position::new(fix.latitude, fix.longitude);
            curve_gnss_m += prev_pos.distance_km(&pos) * 1000.0;
            prev_pos = pos;
            let t = d.can_state(true, true).telemetry;
            curve_rl += (u64::from(t.wheel_ticks_rl) + u64::from(WHEEL_TICK_MODULUS)
                - u64::from(prev_rl))
                % u64::from(WHEEL_TICK_MODULUS);
            curve_rr += (u64::from(t.wheel_ticks_rr) + u64::from(WHEEL_TICK_MODULUS)
                - u64::from(prev_rr))
                % u64::from(WHEEL_TICK_MODULUS);
            prev_rl = t.wheel_ticks_rl;
            prev_rr = t.wheel_ticks_rr;
            if step % 10 == 0 {
                last_inertia = imu.update(t_s, &fix);
            }
        }
        let curve_ticks_m =
            0.5 * (curve_rl + curve_rr) as f64 * WheelGeometry::default().meters_per_tick();
        assert!(
            (curve_gnss_m - curve_ticks_m).abs() < 0.5,
            "curved GNSS {curve_gnss_m} vs ticks {curve_ticks_m}"
        );
        let expected_yaw_dps = d.yaw_rate_rad_s().to_degrees();
        assert!(
            (last_inertia.rate[2] - expected_yaw_dps).abs() < 0.25,
            "1 Hz IMU yaw {:.2} vs bicycle {:.2}",
            last_inertia.rate[2],
            expected_yaw_dps
        );
        assert!(
            (last_inertia.acceleration[1] - d.lateral_accel_mps2()).abs() < 0.25
                && last_inertia.acceleration[1].abs() <= MAX_LATERAL_ACCEL_MPS2 + 0.05,
            "1 Hz IMU lat accel {:.2} vs bicycle {:.2}",
            last_inertia.acceleration[1],
            d.lateral_accel_mps2()
        );

        // 3. Continuous single-Motion D -> stop -> R transition: zero 180 deg gyro spike and
        //    exact negative (CW) yaw rate when reversing with left lock.
        d.apply_command(DrivingCommand::Stop);
        for step in 0..60 {
            d.step(dt, true, true, true, 0.0);
            t_s += 0.1;
            if step % 10 == 0 {
                imu.update(t_s, &d.gnss_fix());
            }
        }
        assert_eq!(d.gnss_fix().speed, 0.0);
        d.shift(GearSelector::Reverse).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(20));
        d.apply_command(DrivingCommand::Steering(180));
        let mut rev_inertia = Inertia::AT_REST;
        for step in 1..=40 {
            d.step(dt, true, true, true, 20.0);
            t_s += 0.1;
            if step % 10 == 0 {
                rev_inertia = imu.update(t_s, &d.gnss_fix());
                assert!(
                    rev_inertia.rate[2].abs() < 45.0,
                    "no 180 deg transition spike in reverse, got {:.2}",
                    rev_inertia.rate[2]
                );
            }
        }
        assert!(rev_inertia.rate[2] < -5.0, "left lock in reverse produces CW (negative) yaw");
        assert!(
            (rev_inertia.rate[2] - d.yaw_rate_rad_s().to_degrees()).abs() < 0.5,
            "reverse IMU yaw {:.2} vs bicycle {:.2}",
            rev_inertia.rate[2],
            d.yaw_rate_rad_s().to_degrees()
        );

        // 4. Low-speed (<= 5 km/h) R -> D reversal zeros both speed and target speed so the car
        //    stays stopped and 1 Hz IMU sees zero 180 deg yaw spike.
        d.apply_command(DrivingCommand::TargetSpeed(4));
        for _ in 0..30 {
            d.step(dt, true, true, true, 4.0);
        }
        assert!(d.speed_mps() > 0.5 && d.speed_mps() <= SHIFT_INTERLOCK_MPS);
        d.shift(GearSelector::Drive).unwrap();
        assert_eq!(d.speed_mps(), 0.0);
        assert_eq!(d.inputs().target_speed_kmh, 0.0);
        assert_eq!(d.gnss_fix().speed, 0.0);
        for step in 1..=20 {
            d.step(dt, true, true, true, d.inputs().target_speed_kmh);
            t_s += 0.1;
            if step % 10 == 0 {
                let inertia = imu.update(t_s, &d.gnss_fix());
                assert!(
                    inertia.rate[2].abs() < 1.0,
                    "low-speed R -> D must stay stopped with zero yaw spike, got {:.2}",
                    inertia.rate[2]
                );
            }
        }
        assert_eq!(d.speed_mps(), 0.0);

        // 5. Final stopping tick of a backward coast in Neutral still integrates backward.
        d.shift(GearSelector::Reverse).unwrap();
        d.apply_command(DrivingCommand::Steering(0));
        d.apply_command(DrivingCommand::TargetSpeed(2));
        for _ in 0..20 {
            d.step(dt, true, true, true, 2.0);
        }
        d.shift(GearSelector::Neutral).unwrap();
        let before_stop = d.gnss_fix();
        d.step(Duration::from_secs(1), true, true, true, 0.0);
        let after_stop = d.gnss_fix();
        assert_eq!(after_stop.speed, 0.0);
        let travel_bearing = Position::new(before_stop.latitude, before_stop.longitude)
            .bearing_to(&Position::new(after_stop.latitude, after_stop.longitude));
        let rev_bearing = wrap_degrees(d.pose.heading_deg + 180.0);
        let diff = (travel_bearing - rev_bearing + 540.0).rem_euclid(360.0) - 180.0;
        assert!(diff.abs() < 1.0, "final reverse coast tick must move backward, diff={diff:.2}");
    }

    #[test]
    fn wrap_degrees_never_emits_360_or_negative_zero() {
        for raw in [-1e-15, -1e-20, -0.0, 0.0, 360.0, -360.0, 720.0] {
            let w = wrap_degrees(raw);
            assert_eq!(w, 0.0);
            assert!(!w.is_sign_negative());
        }
        assert!((wrap_degrees(-0.5) - 359.5).abs() < 1e-12);
    }

    #[test]
    fn coded_car_wheel_geometry_matches_firmware_dpp_formula() {
        use std::io::Write;

        let table = serde_json::json!({"resources": {
            "ERG_OVIP_ATT_DG_WHEEL_DIAMETER": {"permission": "RW", "max_size": "2"},
            "ERG_OVIP_ATT_DG_TICKS_REVOLUTION": {"permission": "RW", "max_size": "1"},
            "ERG_OVIP_ATT_DG_VHL_WIDTH": {"permission": "RW", "max_size": "2"},
        }});
        let factory = serde_json::json!({"resources": {
            "ERG_OVIP_ATT_DG_WHEEL_DIAMETER": {"size": "2", "data": "0000"},
            "ERG_OVIP_ATT_DG_TICKS_REVOLUTION": {"size": "1", "data": "00"},
            "ERG_OVIP_ATT_DG_VHL_WIDTH": {"size": "2", "data": "0000"},
        }});
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        {
            let mut tar = tar::Builder::new(&mut gz);
            let mut add = |path: &str, body: &[u8]| {
                let mut hdr = tar::Header::new_gnu();
                hdr.set_size(body.len() as u64);
                hdr.set_mode(0o644);
                hdr.set_cksum();
                tar.append_data(&mut hdr, path, body).unwrap();
            };
            add(
                "resource/public/installRules.json",
                br#"{"public":"PersAdminCfgInstallRules_NewInstall"}"#,
            );
            add("resource/public/public/resourceconfiguration.json", table.to_string().as_bytes());
            add(
                "resource/public/public/key/factoryDefaultData.json",
                factory.to_string().as_bytes(),
            );
            add("resource/public/public/key/configurableDefaultData.json", br#"{"resources":{}}"#);
            tar.finish().unwrap();
        }
        gz.flush().unwrap();
        let archive = gz.finish().unwrap();
        let (_out, report) = nac_image::factory::vehicle_calibration(
            archive.as_slice(),
            &nac_image::factory::Coding::new(),
        )
        .unwrap();
        assert!(report.ignored.is_empty());
        let hex = |key: &str| report.catalogue[key].car.as_str();
        let diameter = u16::from_str_radix(hex("ERG_OVIP_ATT_DG_WHEEL_DIAMETER"), 16).unwrap();
        let ticks = u8::from_str_radix(hex("ERG_OVIP_ATT_DG_TICKS_REVOLUTION"), 16).unwrap();
        let track = u16::from_str_radix(hex("ERG_OVIP_ATT_DG_VHL_WIDTH"), 16).unwrap();
        let geom = WheelGeometry::from_coding(Some(diameter), Some(ticks), Some(track));
        assert_eq!(geom, WheelGeometry::default());
        assert_eq!((geom.diameter_mm, geom.ticks_per_rev, geom.track_mm), (413, 48, 1574));
        // Firmware computes distance-per-pulse in mm/tick as `D * pi / TICKS_REVOLUTION`, which
        // divided by millisecond intervals yields m/s; host meters_per_tick divides by 1000.
        let firmware_dpp_mm =
            (f64::from(geom.diameter_mm) * std::f64::consts::PI) / f64::from(geom.ticks_per_rev);
        assert!((geom.meters_per_tick() * 1000.0 - firmware_dpp_mm).abs() < 1e-12);
    }
}
