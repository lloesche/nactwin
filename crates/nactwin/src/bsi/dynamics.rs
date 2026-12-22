//! Pure, time-stepped vehicle kinematics and state (`state + inputs + dt -> state`).
//!
//! Single source of truth for speed, gas/brake pedals, EAT6 gear state, bicycle-model yaw/lateral
//! acceleration, differential rear wheel ticks, consumption, range, trips, Stop & Start, 12 V
//! supply, and geographic pose. Stateless powertrain tables and longitudinal physics live in
//! [`super::powertrain`]. Zero UI, zero I/O, and zero wall-clock (`Instant`) dependencies.

use std::time::Duration;

use nac_broadcast::geo::{Position, wrap_degrees};
use nac_gnss::fix::Fix;
use nac_vuc::can::{
    DEFAULT_FUEL_PCT, DrivingState, DrivingTelemetry, ForwardGear, Gear, IGNITION_OFF_VOLTAGE_DV,
    MAX_ACCEL_PEDAL, MAX_CONSO_TENTHS, MAX_ODOMETER_TENTHS, MAX_RANGE_KM, MAX_RPM, MAX_STT_SECS,
    MAX_TRIP_DISTANCE_KM, MAX_TRIP_SPEED_KMH, RUNNING_VOLTAGE_DV, TripReading, WHEEL_TICK_MODULUS,
};

use super::powertrain::{
    CREEP_HOLD_BRAKE_PCT, MANUAL_MAX_RPM, MANUAL_MIN_RPM, clamp_percent, control_pedals,
    cruising_gear_for_speed, engine_rpm, fuel_flow_lph, instant_l100, next_forward_gear,
    rpm_for_gear, step_longitudinal,
};
use crate::route::Pose;

/// Step cadence for active driving simulation (10 Hz keeps `0x0E6` tick deltas < 250 up to 210 km/h).
pub const DRIVING_TICK: Duration = Duration::from_millis(100);
pub const WHEELBASE_M: f64 = 2.840;
pub const STEERING_RATIO: f64 = 15.5;
/// Symmetric travel for the Grand C4 Picasso BlueHDi 150 EAT6, 3.1 turns lock to lock (±558°).
pub const MAX_STEERING_DEG: f32 = 558.0;
pub const MAX_LATERAL_ACCEL_MPS2: f64 = 9.81;
/// Top speed of the Citroën Grand C4 Picasso II 2.0 BlueHDi 150 EAT6 (public spec: 210 km/h).
pub const MAX_FORWARD_KMH: f32 = 210.0;
pub const MAX_REVERSE_KMH: f32 = 30.0;
pub const INSTANT_CONSO_MIN_KMH: f64 = 30.0;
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
const SHIFT_INTERLOCK_MPS: f64 = SHIFT_INTERLOCK_KMH / 3.6;
const STOP_START_VOLTAGE_DV: u8 = 123;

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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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

/// Which onboard computer trip counter (`0x2A1` Trip 1 or `0x261` Trip 2) to reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Trip {
    One = 0,
    Two = 1,
}

/// Longitudinal demand fed into [`VehicleDynamics::step`]: a wanted speed with service braking
/// (sidebar slider / route follower), non-adaptive cruise control (coasts when above setpoint), or
/// direct user pedal percentages (`0..=100`) with optional Cruise floor and Speed Limiter gas cap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LongitudinalInput {
    TargetSpeed(f32),
    Cruise(f32),
    Pedals { gas: f32, brake: f32, cruise_kmh: Option<f32>, limit_kmh: Option<f32> },
}

impl LongitudinalInput {
    /// Direct pedal input with no active cruise floor or speed limiter cap.
    pub const fn pedals(gas: f32, brake: f32) -> Self {
        Self::Pedals { gas, brake, cruise_kmh: None, limit_kmh: None }
    }
}

/// Non-gear driving control change routed from the sidebar, cockpit pedals/paddles/wheel, or
/// CAN `0x1A9` trip reset. Selector changes go through the single [`super::Bsi::shift`] entry point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DrivingCommand {
    TargetSpeed(u16),
    Pedals {
        gas: f32,
        brake: f32,
    },
    GearUp,
    GearDown,
    /// Steering angle (`+` left/CCW, `-` right/CW, clamped to `±558°`): `Some(deg)` holds the
    /// wheel at `deg` (sidebar slider or held cockpit rim); `None` releases the rim so it stays
    /// put at standstill and self-centers smoothly toward `0°` once rolling.
    Steering(Option<i16>),
    Fuel(u8),
    ResetTrip(Trip),
}

impl DrivingCommand {
    pub(super) const fn needs_ignition(self) -> bool {
        matches!(
            self,
            Self::TargetSpeed(_)
                | Self::Pedals { .. }
                | Self::GearUp
                | Self::GearDown
                | Self::Steering(_)
        )
    }

    pub(super) fn is_release(self) -> bool {
        match self {
            Self::Steering(None) => true,
            Self::Pedals { gas, brake } => clamp_percent(gas) <= 0.0 && clamp_percent(brake) <= 0.0,
            _ => false,
        }
    }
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
    fn is_zero(&self) -> bool {
        self.distance_m == 0.0 && self.elapsed_s == 0.0 && self.fuel_liters == 0.0
    }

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
}

/// Exclusive longitudinal driver demand so pedal hold, wanted-speed slider, and released
/// ("nobody active") states can never disagree.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DriverDemand {
    Pedals { gas: f32, brake: f32 },
    TargetSpeed(f32),
    Idle,
}

/// Pure time-stepped vehicle dynamics state.
#[derive(Clone, Debug)]
pub struct VehicleDynamics {
    geometry: WheelGeometry,
    pose: GeoPose,
    gear_selector: GearSelector,
    steering_deg: f32,
    fuel_level_pct: u8,
    demand: DriverDemand,
    steering_held: bool,
    forward_gear: ForwardGear,
    speed_mps: f64,
    gas_pedal_pct: f32,
    brake_pedal_pct: f32,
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
            gear_selector: GearSelector::Park,
            steering_deg: 0.0,
            fuel_level_pct: DEFAULT_FUEL_PCT,
            demand: DriverDemand::TargetSpeed(0.0),
            steering_held: false,
            forward_gear: ForwardGear::First,
            speed_mps: 0.0,
            gas_pedal_pct: 0.0,
            brake_pedal_pct: 0.0,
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

    /// Snapshot of driver control inputs projected directly from canonical state (zero drift).
    pub const fn inputs(&self) -> DrivingInputs {
        DrivingInputs {
            gear_selector: self.gear_selector,
            target_speed_kmh: match self.demand {
                DriverDemand::TargetSpeed(kmh) => kmh,
                DriverDemand::Pedals { .. } | DriverDemand::Idle => 0.0,
            },
            steering_deg: self.steering_deg,
            fuel_level_pct: self.fuel_level_pct,
        }
    }

    pub const fn speed_mps(&self) -> f64 {
        self.speed_mps
    }

    /// Currently engaged EAT6 forward gear (`1..=6`).
    pub const fn forward_gear(&self) -> ForwardGear {
        self.forward_gear
    }

    /// Actual applied gas pedal travel (`0.0..=100.0`%), whether driven by direct pedals, the
    /// sidebar speed slider, cruise control, or the route follower.
    pub const fn gas_pedal(&self) -> f32 {
        self.gas_pedal_pct
    }

    /// Actual physical brake pedal travel (`0.0..=100.0`%), including the hold brake against `D`
    /// creep (does not include the synthetic CAN-only shift brake pulse).
    pub const fn brake_pedal(&self) -> f32 {
        self.brake_pedal_pct
    }

    /// Driver's foot on a pedal (`Some((gas, brake))`), or `None` when both pedals are released.
    pub const fn user_pedals(&self) -> Option<(f32, f32)> {
        match self.demand {
            DriverDemand::Pedals { gas, brake } => Some((gas, brake)),
            DriverDemand::TargetSpeed(_) | DriverDemand::Idle => None,
        }
    }

    /// Wanted-speed target set by the sidebar slider / `Stop`, or `None` when direct pedals or
    /// nobody is driving.
    pub const fn target_speed(&self) -> Option<f32> {
        match self.demand {
            DriverDemand::TargetSpeed(kmh) => Some(kmh),
            DriverDemand::Pedals { .. } | DriverDemand::Idle => None,
        }
    }

    /// True while steering is actively held (`DrivingCommand::Steering(Some(_))`), false once
    /// released (`DrivingCommand::Steering(None)`).
    pub const fn steering_wheel_held(&self) -> bool {
        self.steering_held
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

    /// Current car pose (position, true nose heading, and speed over ground).
    pub fn pose(&self) -> Pose {
        Pose {
            position: self.pose.position,
            heading_deg: self.pose.heading_deg,
            speed_mps: self.speed_mps,
        }
    }

    /// Current GNSS fix projected from [`pose`](Self::pose). Course flips by 180° only while
    /// actually rolling backwards, not merely because `R` is selected at a standstill.
    pub fn gnss_fix(&self) -> Fix {
        let pose = self.pose();
        let course = if self.rolling_reverse() {
            wrap_degrees(pose.heading_deg + 180.0)
        } else {
            pose.heading_deg
        };
        Fix {
            latitude: pose.position.latitude,
            longitude: pose.position.longitude,
            altitude: self.pose.altitude_m,
            speed: pose.speed_mps,
            course,
        }
    }

    fn rolling_reverse(&self) -> bool {
        self.moving_reverse && self.speed_mps > 0.01
    }

    fn is_reverse(&self) -> bool {
        self.moving_reverse || self.gear_selector == GearSelector::Reverse
    }

    fn lat_accel(&self, speed_mps: f64) -> f64 {
        let kappa =
            (f64::from(self.steering_deg).to_radians() / STEERING_RATIO).tan() / WHEELBASE_M;
        (speed_mps * speed_mps * kappa).clamp(-MAX_LATERAL_ACCEL_MPS2, MAX_LATERAL_ACCEL_MPS2)
    }

    /// Bicycle-model lateral acceleration clamped to tyre grip (~1 g).
    pub fn lateral_accel_mps2(&self) -> f64 {
        self.lat_accel(self.speed_mps)
    }

    /// Yaw rate in rad/s (positive left/CCW forward; sign flips while rolling in reverse).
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
        if to == self.gear_selector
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
    /// takes over current speed when re-engaging `D`/`M`/`R` from coasting `N` in target-speed
    /// mode, and pulses the synthetic shift brake window on selector transitions.
    pub fn shift(&mut self, to: GearSelector) -> Result<(), ShiftRejected> {
        self.check_shift(to)?;
        let from = self.gear_selector;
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
            self.moving_reverse = false;
        }
        self.gear_selector = to;
        if to.is_forward() && !from.is_forward() {
            self.forward_gear = cruising_gear_for_speed(self.speed_mps);
        } else if !to.is_forward() {
            self.forward_gear = ForwardGear::First;
            self.stt_active = false;
        }
        if matches!(to, GearSelector::Park | GearSelector::Neutral)
            && !matches!(self.demand, DriverDemand::Pedals { .. })
        {
            self.gas_pedal_pct = 0.0;
            self.brake_pedal_pct = 0.0;
        }
        if to == GearSelector::Neutral {
            if matches!(self.demand, DriverDemand::TargetSpeed(_)) {
                self.demand = DriverDemand::Idle;
            }
        } else if coasting_takeover && !matches!(self.demand, DriverDemand::Pedals { .. }) {
            let present_kmh =
                ((self.speed_mps * 3.6).round() as f32).clamp(0.0, to.max_speed_kmh());
            self.demand = DriverDemand::TargetSpeed(present_kmh);
        } else if let DriverDemand::TargetSpeed(cur) = self.demand {
            let next_target = if to == GearSelector::Park || reversing_direction {
                0.0
            } else {
                cur.clamp(0.0, to.max_speed_kmh())
            };
            self.demand = DriverDemand::TargetSpeed(next_target);
        }
        self.shift_brake_remaining_s = SHIFT_BRAKE_SECS;
        Ok(())
    }

    /// Applies a non-gear command, returning `true` only when dynamics state actually changed.
    /// No-op commands (e.g. `Steering(None)` when not held, `Pedals { 0, 0 }` when no pedal was
    /// pressed, paddles outside `M`, or resetting an already-zero trip) return `false` so callers
    /// preserve the untouched parked baseline.
    pub fn apply_command(&mut self, cmd: DrivingCommand) -> bool {
        match cmd {
            DrivingCommand::TargetSpeed(kmh) => {
                let clamped = f32::from(kmh).clamp(0.0, self.gear_selector.max_speed_kmh());
                let next = DriverDemand::TargetSpeed(clamped);
                if self.demand == next {
                    return false;
                }
                self.demand = next;
                true
            }
            DrivingCommand::Pedals { gas, brake } => {
                let gas = clamp_percent(gas);
                let brake = clamp_percent(brake);
                if gas <= 0.0 && brake <= 0.0 {
                    if self.user_pedals().is_none() {
                        return false;
                    }
                    self.demand = DriverDemand::Idle;
                    self.gas_pedal_pct = 0.0;
                    self.brake_pedal_pct = 0.0;
                    return true;
                }
                let next = DriverDemand::Pedals { gas, brake };
                if self.demand == next {
                    return false;
                }
                self.demand = next;
                self.gas_pedal_pct = gas;
                self.brake_pedal_pct = brake;
                true
            }
            DrivingCommand::GearUp => {
                if self.gear_selector == GearSelector::Manual
                    && let Some(next) = self.forward_gear.up()
                    && rpm_for_gear(self.speed_mps, next) >= MANUAL_MIN_RPM
                {
                    self.forward_gear = next;
                    true
                } else {
                    false
                }
            }
            DrivingCommand::GearDown => {
                if self.gear_selector == GearSelector::Manual
                    && let Some(prev) = self.forward_gear.down()
                    && rpm_for_gear(self.speed_mps, prev) <= MANUAL_MAX_RPM
                {
                    self.forward_gear = prev;
                    true
                } else {
                    false
                }
            }
            DrivingCommand::Steering(Some(deg)) => {
                let clamped = f32::from(deg).clamp(-MAX_STEERING_DEG, MAX_STEERING_DEG);
                let changed = self.steering_deg != clamped || !self.steering_held;
                self.steering_deg = clamped;
                self.steering_held = true;
                changed
            }
            DrivingCommand::Steering(None) => {
                if !self.steering_held {
                    return false;
                }
                self.steering_held = false;
                true
            }
            DrivingCommand::Fuel(pct) => {
                let clamped = pct.min(100);
                if self.fuel_level_pct == clamped {
                    return false;
                }
                self.fuel_level_pct = clamped;
                true
            }
            DrivingCommand::ResetTrip(trip) => {
                let slot = &mut self.trips[trip as usize];
                if slot.is_zero() {
                    return false;
                }
                *slot = TripAccumulator::default();
                true
            }
        }
    }

    /// Returns motion and wanted speed to parked while preserving cumulative car counters
    /// (odometer, trips, wheel ticks, STT time, fuel level, range average) and held user pedals.
    pub fn reset_motion_to_parked(&mut self) {
        self.gear_selector = GearSelector::Park;
        self.steering_deg = 0.0;
        self.steering_held = false;
        self.forward_gear = ForwardGear::First;
        self.speed_mps = 0.0;
        match self.demand {
            DriverDemand::Pedals { gas, brake } => {
                self.gas_pedal_pct = gas;
                self.brake_pedal_pct = brake;
            }
            DriverDemand::TargetSpeed(_) | DriverDemand::Idle => {
                self.demand = DriverDemand::TargetSpeed(0.0);
                self.gas_pedal_pct = 0.0;
                self.brake_pedal_pct = 0.0;
            }
        }
        self.stt_active = false;
        self.has_driven = false;
        self.moving_reverse = false;
        self.shift_brake_remaining_s = 0.0;
    }

    /// True while periodic simulation ticks are needed (moving, creeping, accelerating/braking,
    /// pulsing the shift brake, or Stop & Start actively counting below its saturation ceiling).
    pub fn needs_tick(&self, control: LongitudinalInput, stt_enabled: bool) -> bool {
        let in_drive_gear =
            self.gear_selector.is_forward() || self.gear_selector == GearSelector::Reverse;
        let demanding_drive = match control {
            LongitudinalInput::TargetSpeed(kmh) | LongitudinalInput::Cruise(kmh) => {
                kmh > 0.05 && in_drive_gear
            }
            LongitudinalInput::Pedals { gas, brake, cruise_kmh, .. } => {
                in_drive_gear
                    && (gas > 0.1
                        || cruise_kmh.is_some_and(|c| c > 0.05)
                        || (!self.stt_active && brake < CREEP_HOLD_BRAKE_PCT))
            }
        };
        self.speed_mps > 0.001
            || demanding_drive
            || self.shift_brake_remaining_s > 0.0
            || (stt_enabled && self.stt_active && self.stt_secs < f64::from(MAX_STT_SECS))
    }

    pub fn trip_tenths_km(&self) -> u32 {
        (self.trips[0].distance_m / 100.0).floor() as u32
    }

    /// Advances vehicle kinematics, EAT6 gearbox, and cumulative counters by `dt` (clamped to
    /// [`MAX_STEP_SECS`]). Callers gate ignition and 12 V battery state before stepping.
    pub fn step(&mut self, dt: Duration, stt_enabled: bool, control: LongitudinalInput) {
        self.step_with_steering(dt, stt_enabled, control, None);
    }

    /// Advances vehicle kinematics like [`Self::step`], optionally applying route-driver steering
    /// (`route_steering = Some(deg)`) without marking the rim user-held or letting self-centering
    /// fight it.
    pub(super) fn step_with_steering(
        &mut self,
        dt: Duration,
        stt_enabled: bool,
        control: LongitudinalInput,
        route_steering: Option<i16>,
    ) {
        if let Some(deg) = route_steering {
            self.steering_deg = f32::from(deg).clamp(-MAX_STEERING_DEG, MAX_STEERING_DEG);
        }
        let dt_s = dt.as_secs_f64().clamp(0.0, MAX_STEP_SECS);
        let sel = self.gear_selector;
        let (gas_pct, brake_pct) =
            control_pedals(sel, self.forward_gear, self.speed_mps, control, dt_s);
        self.gas_pedal_pct = gas_pct;
        self.brake_pedal_pct = brake_pct;

        let holding_stop = match control {
            LongitudinalInput::TargetSpeed(kmh) | LongitudinalInput::Cruise(kmh) => kmh < 0.1,
            LongitudinalInput::Pedals { gas, brake, .. } => {
                gas < 0.5 && brake >= CREEP_HOLD_BRAKE_PCT
            }
        };
        let engine_running = !self.stt_active || !holding_stop;

        let prev_speed = self.speed_mps;
        if dt_s > 0.0 {
            self.shift_brake_remaining_s = (self.shift_brake_remaining_s - dt_s).max(0.0);
            self.speed_mps = step_longitudinal(
                sel,
                self.forward_gear,
                prev_speed,
                f64::from(gas_pct) / 100.0,
                f64::from(self.brake_pedal_pct) / 100.0,
                engine_running,
                dt_s,
            );
            if self.speed_mps <= 0.001 {
                self.speed_mps = 0.0;
            }
        }

        let step_reverse = self.is_reverse();
        if self.speed_mps <= 0.01 {
            self.moving_reverse = false;
        } else if sel == GearSelector::Reverse {
            self.moving_reverse = true;
        } else if sel.is_forward() {
            self.moving_reverse = false;
        }
        if self.speed_mps > 0.5 {
            self.has_driven = true;
        }

        let gas_frac = f64::from(gas_pct) / 100.0;
        let allow_kickdown = matches!(control, LongitudinalInput::Pedals { .. });
        if sel.is_forward() {
            self.forward_gear =
                next_forward_gear(sel, self.forward_gear, self.speed_mps, gas_frac, allow_kickdown);
        }

        if !self.steering_held
            && route_steering.is_none()
            && self.speed_mps > 0.5
            && self.steering_deg != 0.0
            && dt_s > 0.0
        {
            let rate_deg_s = (self.speed_mps * 45.0).clamp(120.0, 420.0) as f32;
            let delta = rate_deg_s * dt_s as f32;
            if self.steering_deg.abs() <= delta {
                self.steering_deg = 0.0;
            } else {
                self.steering_deg -= self.steering_deg.signum() * delta;
            }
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

        self.stt_active = stt_enabled
            && self.has_driven
            && sel.is_forward()
            && self.speed_mps < 0.01
            && holding_stop;
        if self.stt_active {
            self.stt_secs = (self.stt_secs + dt_s).min(f64::from(MAX_STT_SECS));
        }

        let fuel_lph = if self.stt_active {
            0.0
        } else {
            fuel_flow_lph(sel, self.forward_gear, self.speed_mps, gas_frac)
        };
        let fuel_l = fuel_lph * (dt_s / 3600.0);
        if ds_m > 0.0 && !self.stt_active {
            let inst = instant_l100(sel, self.forward_gear, self.speed_mps, gas_frac);
            let alpha = (ds_m / RANGE_EMA_DIST_M).min(0.05);
            self.range_avg_l100 += alpha * (inst.clamp(2.5, 25.0) - self.range_avg_l100);
        }
        for trip in &mut self.trips {
            trip.record_if_active(ds_m, dt_s, fuel_l);
        }
    }

    pub fn can_state(&self, ignition_on: bool, battery_connected: bool) -> DrivingState {
        let speed_kmh = self.speed_mps * 3.6;
        let running = battery_connected && ignition_on && !self.stt_active;
        let gas_frac = f64::from(self.gas_pedal_pct) / 100.0;
        let gear = match self.gear_selector {
            GearSelector::Park => Gear::Park,
            GearSelector::Reverse => Gear::Reverse,
            GearSelector::Neutral => Gear::Neutral,
            GearSelector::Drive => Gear::Drive(self.forward_gear),
            GearSelector::Manual => Gear::Manual(self.forward_gear),
        };
        let rpm = if !running {
            0
        } else {
            (engine_rpm(self.gear_selector, self.forward_gear, self.speed_mps, gas_frac).round()
                as u16)
                .min(MAX_RPM)
        };
        let accel_pedal = if running {
            (f64::from(self.gas_pedal_pct) * 2.0).round().clamp(0.0, f64::from(MAX_ACCEL_PEDAL))
                as u8
        } else {
            0
        };
        let brake = battery_connected
            && (self.brake_pedal_pct >= 1.0 || self.shift_brake_remaining_s > 0.0);
        let instant_consumption_tenths =
            (running && speed_kmh >= INSTANT_CONSO_MIN_KMH).then(|| {
                ((instant_l100(self.gear_selector, self.forward_gear, self.speed_mps, gas_frac)
                    * 10.0)
                    .round() as u16)
                    .min(MAX_CONSO_TENTHS)
            });
        let range_km = (((f64::from(self.fuel_level_pct) / 100.0) * TANK_LITERS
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
            handbrake: self.gear_selector == GearSelector::Park,
            odometer,
            telemetry: DrivingTelemetry {
                rpm,
                accel_pedal,
                brake,
                steering_decideg: (f64::from(self.steering_deg) * 10.0).round() as i16,
                wheel_ticks_rl: self.wheel_rl.ticks % WHEEL_TICK_MODULUS,
                wheel_ticks_rr: self.wheel_rr.ticks % WHEEL_TICK_MODULUS,
                fuel_level_pct: self.fuel_level_pct.min(100),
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

#[cfg(test)]
mod tests {
    use nac_vuc::can::PARKED_IDLE_RPM;
    use nac_vuc::protocol::HostMessage;

    use super::super::powertrain::MAX_TRACTION_ACCEL_MPS2;
    use super::*;

    fn step_target(d: &mut VehicleDynamics, dt: Duration, stt: bool, kmh: f32) {
        d.step(dt, stt, LongitudinalInput::TargetSpeed(kmh));
    }

    fn step_pedals(d: &mut VehicleDynamics, dt: Duration, stt: bool, gas: f32, brake: f32) {
        d.step(dt, stt, LongitudinalInput::pedals(gas, brake));
    }

    #[test]
    fn wheel_ticks_speed_and_distance_agree_for_any_coding_and_wrap_at_32767() {
        for geom in
            [WheelGeometry::default(), WheelGeometry::from_coding(Some(650), Some(96), Some(1600))]
        {
            let mut dyn_state = VehicleDynamics::new(geom);
            dyn_state.shift(GearSelector::Drive).unwrap();
            dyn_state.apply_command(DrivingCommand::TargetSpeed(90));
            dyn_state.apply_command(DrivingCommand::Steering(Some(90)));

            let dt = Duration::from_millis(100);
            let mut total_rl: u64 = 0;
            let mut total_rr: u64 = 0;
            let mut prev_rl: u16 = 0;
            let mut prev_rr: u16 = 0;
            let mut saw_wrap = false;
            let mut integrated_m = 0.0;

            for _ in 0..1400 {
                let prev_v = dyn_state.speed_mps();
                step_target(&mut dyn_state, dt, true, 90.0);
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
    fn full_throttle_matches_bluehdi_150_zero_to_100_and_210_top_speed() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        let mut zero_to_100_s = None;
        for tick in 1..=1500 {
            step_pedals(&mut d, DRIVING_TICK, true, 100.0, 0.0);
            if zero_to_100_s.is_none() && d.speed_mps() * 3.6 >= 100.0 {
                zero_to_100_s = Some(tick as f64 * 0.1);
            }
        }
        let t100 = zero_to_100_s.expect("reaches 100 km/h");
        assert!((9.0..=12.0).contains(&t100), "0-100 km/h should be ~10-11 s, got {t100:.1} s");
        let top_kmh = d.speed_mps() * 3.6;
        assert!(
            (208.0..=214.0).contains(&top_kmh),
            "full-throttle aero top speed should sit near 210 km/h, got {top_kmh:.1} km/h"
        );
    }

    #[test]
    fn creep_in_drive_creeps_at_0_and_8_percent_brake_and_stops_at_20_percent() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        for _ in 0..40 {
            step_pedals(&mut d, DRIVING_TICK, false, 0.0, 0.0);
        }
        let creep_0 = d.speed_mps() * 3.6;
        assert!(
            (4.0..=8.0).contains(&creep_0),
            "0% brake in D should creep gently (~6.5 km/h), got {creep_0:.2}"
        );

        d.reset_motion_to_parked();
        d.shift(GearSelector::Drive).unwrap();
        for _ in 0..40 {
            step_pedals(&mut d, DRIVING_TICK, false, 0.0, 8.0);
        }
        let creep_8 = d.speed_mps() * 3.6;
        assert!(creep_8 > 1.0 && creep_8 < creep_0, "8% brake must still creep, got {creep_8:.2}");

        for _ in 0..40 {
            step_pedals(&mut d, DRIVING_TICK, false, 0.0, 20.0);
        }
        assert_eq!(d.speed_mps(), 0.0, "20% brake in D must stop cleanly and hold at 0");
        assert!(
            !d.needs_tick(LongitudinalInput::pedals(0.0, 15.0), false),
            "brake above creep-hold equilibrium does not spin 10 Hz tick"
        );
    }

    #[test]
    fn wanted_speed_controller_brakes_hard_settles_quickly_and_holds_zero_against_creep() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        for _ in 0..160 {
            step_target(&mut d, DRIVING_TICK, false, 80.0);
        }
        assert!((d.speed_mps() * 3.6 - 80.0).abs() < 0.2);

        let before = d.speed_mps();
        step_target(&mut d, DRIVING_TICK, false, 40.0);
        let decel = (before - d.speed_mps()) / 0.1;
        assert!(decel >= 1.5, "controller must brake >= 1.5 m/s², got {decel:.2}");

        for _ in 0..160 {
            step_target(&mut d, DRIVING_TICK, false, 80.0);
        }
        let mut peak_kmh = 0.0_f64;
        for _ in 0..15 {
            step_target(&mut d, DRIVING_TICK, false, 84.0);
            peak_kmh = peak_kmh.max(d.speed_mps() * 3.6);
        }
        assert!(peak_kmh <= 84.01, "must not overshoot target: {peak_kmh:.3}");
        assert!(d.speed_mps() * 3.6 > 83.0, "must settle quickly: {:.2}", d.speed_mps() * 3.6);

        for _ in 0..100 {
            step_target(&mut d, DRIVING_TICK, false, 0.0);
        }
        assert_eq!(d.speed_mps(), 0.0);
        assert!(d.brake_pedal() >= 20.0, "controller must hold brake against D creep");
        for _ in 0..50 {
            step_target(&mut d, DRIVING_TICK, false, 0.0);
            assert_eq!(d.speed_mps(), 0.0, "must stay at 0 against D creep");
        }
    }

    #[test]
    fn eat6_shifts_monotonically_never_hunts_on_wobble_and_kicks_down_when_floored() {
        // 1. Slow accel to 130 km/h: monotonic 1->2->3->4->5->6, reaching 6th well before 100 km/h.
        let mut slow_seq = vec![ForwardGear::First];
        let mut sixth_at_kmh = None;
        let mut slow = VehicleDynamics::default();
        slow.shift(GearSelector::Drive).unwrap();
        for tick in 1..=1000 {
            let ramp_kmh = (tick as f32 * 0.15).min(130.0);
            step_target(&mut slow, DRIVING_TICK, false, ramp_kmh);
            let g = slow.forward_gear();
            if Some(&g) != slow_seq.last() {
                assert!(g > *slow_seq.last().unwrap(), "slow accel hunted: {slow_seq:?} -> {g:?}");
                slow_seq.push(g);
                if g == ForwardGear::Sixth {
                    sixth_at_kmh = Some(slow.speed_mps() * 3.6);
                }
            }
            if slow.speed_mps() * 3.6 >= 129.5 {
                break;
            }
        }
        assert_eq!(slow_seq, ForwardGear::ALL.to_vec());
        assert!(
            sixth_at_kmh.is_some_and(|v| v < 90.0),
            "cruising must reach 6th well before 100 km/h, got {sixth_at_kmh:?}"
        );

        // 2. Hard accel to 130 km/h: monotonic upshifts, holding gears longer than slow accel.
        let mut hard_seq = vec![ForwardGear::First];
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        for _ in 0..250 {
            step_pedals(&mut d, DRIVING_TICK, false, 100.0, 0.0);
            let g = d.forward_gear();
            if Some(&g) != hard_seq.last() {
                assert!(g > *hard_seq.last().unwrap(), "hard accel hunted: {hard_seq:?} -> {g:?}");
                hard_seq.push(g);
            }
            if d.speed_mps() * 3.6 >= 130.0 {
                break;
            }
        }
        assert!(hard_seq.len() >= 5, "hard accel to 130 steps through 1..5: {hard_seq:?}");
        for _ in 0..60 {
            step_target(&mut d, DRIVING_TICK, false, 130.0);
        }
        assert_eq!(d.forward_gear(), ForwardGear::Sixth);

        // 3. Braking 130 -> 0: monotonic 6->5->4->3->2->1 without hunting.
        let mut brake_seq = vec![d.forward_gear()];
        for _ in 0..200 {
            step_pedals(&mut d, DRIVING_TICK, false, 0.0, 35.0);
            let g = d.forward_gear();
            if Some(&g) != brake_seq.last() {
                assert!(g < *brake_seq.last().unwrap(), "braking hunted: {brake_seq:?} -> {g:?}");
                brake_seq.push(g);
            }
            if d.speed_mps() == 0.0 {
                break;
            }
        }
        assert_eq!(brake_seq, ForwardGear::ALL.into_iter().rev().collect::<Vec<_>>());

        // 4. Holding 50, 80, 100, 120 km/h with fast ±2 km/h wobble and a +5 km/h step NEVER shifts.
        for steady in [50.0_f32, 80.0, 100.0, 120.0] {
            let mut c = VehicleDynamics::default();
            c.shift(GearSelector::Drive).unwrap();
            for _ in 0..250 {
                step_target(&mut c, DRIVING_TICK, false, steady);
            }
            let gear = c.forward_gear();
            for tick in 0..200 {
                let wobble = if (tick / 5) % 2 == 0 { 2.0 } else { -2.0 };
                step_target(&mut c, DRIVING_TICK, false, steady + wobble);
                assert_eq!(
                    c.forward_gear(),
                    gear,
                    "gear shifted during fast ±2 km/h wobble at {steady} km/h (tick {tick})"
                );
            }
            for tick in 0..80 {
                step_target(&mut c, DRIVING_TICK, false, steady + 5.0);
                assert_eq!(
                    c.forward_gear(),
                    gear,
                    "gear shifted on +5 km/h step from {steady} km/h (tick {tick})"
                );
            }
        }

        // 5. Flooring the user's gas pedal at 90 km/h in 6th triggers kickdown.
        let mut k = VehicleDynamics::default();
        k.shift(GearSelector::Drive).unwrap();
        for _ in 0..200 {
            step_target(&mut k, DRIVING_TICK, false, 90.0);
        }
        assert_eq!(k.forward_gear(), ForwardGear::Sixth);
        step_pedals(&mut k, DRIVING_TICK, false, 100.0, 0.0);
        assert!(
            k.forward_gear() <= ForwardGear::Fourth,
            "kickdown at 90 km/h must drop at least to 4th, got {:?}",
            k.forward_gear()
        );
    }

    #[test]
    fn shift_d_to_m_does_not_brake_wanted_drop_is_calm_and_neutral_stop_brakes() {
        // Point 2: shifting D -> M at 100 km/h pulses CAN brake without physically slowing the car.
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        for _ in 0..200 {
            step_target(&mut d, DRIVING_TICK, false, 100.0);
        }
        let before_kmh = d.speed_mps() * 3.6;
        d.shift(GearSelector::Manual).unwrap();
        assert!(d.can_state(true, true).telemetry.brake, "CAN brake switch pulses on shift");
        for _ in 0..5 {
            step_target(&mut d, DRIVING_TICK, false, 100.0);
            assert_eq!(d.brake_pedal(), 0.0, "shift pulse must not depress physical brake pedal");
        }
        assert!(
            (d.speed_mps() * 3.6 - before_kmh).abs() < 0.5,
            "shifting D -> M must not brake the car: before={before_kmh:.2}, after={:.2}",
            d.speed_mps() * 3.6
        );

        // Point 4: dropping target speed from 130 -> 30 brakes calmly (<= 2.6 m/s², never 8.5).
        d.shift(GearSelector::Drive).unwrap();
        for _ in 0..200 {
            step_target(&mut d, DRIVING_TICK, false, 130.0);
        }
        let mut max_decel = 0.0_f64;
        for _ in 0..100 {
            let prev = d.speed_mps();
            step_target(&mut d, DRIVING_TICK, false, 30.0);
            max_decel = max_decel.max((prev - d.speed_mps()) / DRIVING_TICK.as_secs_f64());
        }
        assert!(
            (1.5..=2.7).contains(&max_decel),
            "target-speed braking should be comfortable (~2.5 m/s²), got {max_decel:.2}"
        );

        // Point 6: rolling in N with TargetSpeed(0) applies service brake and stops promptly.
        for _ in 0..150 {
            step_target(&mut d, DRIVING_TICK, false, 50.0);
        }
        d.shift(GearSelector::Neutral).unwrap();
        let mut saw_brake = false;
        for _ in 0..80 {
            step_target(&mut d, DRIVING_TICK, false, 0.0);
            saw_brake |= d.brake_pedal() > 5.0;
        }
        assert!(saw_brake, "wanted speed 0 in N must apply service brake");
        assert_eq!(d.speed_mps(), 0.0, "wanted speed 0 in N must stop promptly");
    }

    #[test]
    fn held_user_pedals_survive_shift_to_park_and_motion_reset() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::Pedals { gas: 0.0, brake: 40.0 });
        d.shift(GearSelector::Park).unwrap();
        assert_eq!(d.user_pedals(), Some((0.0, 40.0)));
        assert_eq!(d.brake_pedal(), 40.0);

        d.reset_motion_to_parked();
        assert_eq!(d.user_pedals(), Some((0.0, 40.0)), "motion reset keeps held user pedals");
        assert_eq!(d.brake_pedal(), 40.0);

        // Wanted speed still resets to 0 on shift to P / motion reset.
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(80));
        d.reset_motion_to_parked();
        assert_eq!(d.target_speed(), Some(0.0));
        assert_eq!(d.brake_pedal(), 0.0);
    }

    #[test]
    fn manual_paddles_obey_rpm_guards_auto_protect_and_ignore_d() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        for _ in 0..100 {
            step_target(&mut d, DRIVING_TICK, false, 60.0);
        }
        let gear_in_d = d.forward_gear();
        assert!(!d.apply_command(DrivingCommand::GearUp));
        assert!(!d.apply_command(DrivingCommand::GearDown));
        assert_eq!(d.forward_gear(), gear_in_d, "paddles ignored in D");

        d.shift(GearSelector::Manual).unwrap();
        assert!(d.apply_command(DrivingCommand::GearDown));
        let lowered = d.forward_gear();
        assert!(lowered < gear_in_d);
        for _ in 0..6 {
            d.apply_command(DrivingCommand::GearDown);
        }
        assert!(d.forward_gear() >= ForwardGear::Second, "must refuse overrev downshift");
        for _ in 0..6 {
            d.apply_command(DrivingCommand::GearUp);
        }
        assert_eq!(d.forward_gear(), ForwardGear::Fifth, "must refuse stall upshift");

        d.reset_motion_to_parked();
        d.shift(GearSelector::Manual).unwrap();
        assert_eq!(d.forward_gear(), ForwardGear::First);
        for _ in 0..60 {
            step_pedals(&mut d, DRIVING_TICK, false, 100.0, 0.0);
        }
        assert!(d.forward_gear() >= ForwardGear::Second, "M must auto-upshift before overrev");

        for _ in 0..120 {
            step_pedals(&mut d, DRIVING_TICK, false, 0.0, 40.0);
        }
        assert_eq!(d.speed_mps(), 0.0);
        assert_eq!(d.forward_gear(), ForwardGear::First, "M must auto-downshift before stall");
    }

    #[test]
    fn top_speed_210_clamps_lateral_accel_to_one_g_and_hides_conso_below_30() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(25));
        for _ in 0..80 {
            step_target(&mut d, DRIVING_TICK, true, 25.0);
        }
        assert_eq!(d.can_state(true, true).telemetry.instant_consumption_tenths, None);

        d.apply_command(DrivingCommand::TargetSpeed(210));
        d.apply_command(DrivingCommand::Steering(Some(558)));
        for _ in 0..1200 {
            step_target(&mut d, DRIVING_TICK, true, 210.0);
        }
        let state = d.can_state(true, true);
        assert!((20_900..=21_050).contains(&state.speed), "reaches ~210 km/h, got {}", state.speed);
        assert_eq!(state.gear, Gear::Drive(ForwardGear::Sixth));
        assert!(
            (3500..=3800).contains(&state.telemetry.rpm),
            "210 km/h in 6th sits near peak power (~3633 rpm), got {}",
            state.telemetry.rpm
        );
        assert_eq!(state.telemetry.steering_decideg, 5580, "steering reaches ±558°");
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
        step_target(&mut d, Duration::from_secs(60), true, 120.0);
        assert!(
            d.speed_mps() <= MAX_TRACTION_ACCEL_MPS2 * MAX_STEP_SECS + 1e-6,
            "60 s stall must clamp to MAX_STEP_SECS ({MAX_STEP_SECS} s), got {:.2} m/s",
            d.speed_mps()
        );
    }

    #[test]
    fn braking_to_standstill_in_neutral_clears_brake_and_coasting_reengage_keeps_speed() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(90));
        for _ in 0..140 {
            step_target(&mut d, DRIVING_TICK, true, 90.0);
        }
        assert!(d.speed_mps() * 3.6 > 85.0);

        d.shift(GearSelector::Neutral).unwrap();
        for _ in 0..10 {
            step_target(&mut d, DRIVING_TICK, true, 0.0);
        }
        let coasting_kmh = d.speed_mps() * 3.6;
        assert!(coasting_kmh > 60.0);
        d.shift(GearSelector::Manual).unwrap();
        assert!(
            (f64::from(d.inputs().target_speed_kmh) - coasting_kmh).abs() <= 1.0,
            "N -> M must take over coasting speed ({coasting_kmh:.1}), got {}",
            d.inputs().target_speed_kmh
        );
        assert!(d.forward_gear() >= ForwardGear::Fourth, "coasting re-engage picks cruising gear");

        d.shift(GearSelector::Neutral).unwrap();
        for _ in 0..150 {
            step_pedals(&mut d, DRIVING_TICK, true, 0.0, 30.0);
        }
        assert_eq!(d.speed_mps(), 0.0);
        step_target(&mut d, DRIVING_TICK, true, 0.0);
        assert!(!d.can_state(true, true).telemetry.brake, "brake must clear at standstill in N");
    }

    #[test]
    fn range_evolves_smoothly_and_ignores_trip_resets() {
        let mut d = VehicleDynamics::default();
        assert_eq!(d.can_state(true, true).telemetry.range_km, 440);
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(100));
        for _ in 0..290 {
            step_target(&mut d, DRIVING_TICK, true, 100.0);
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

        d.shift(GearSelector::Drive).unwrap();
        for &(target, steer, steps) in
            &[(210u16, 558i16, 15usize), (210, -558, 600), (0, 0, 150), (40, 180, 60)]
        {
            d.apply_command(DrivingCommand::TargetSpeed(target));
            d.apply_command(DrivingCommand::Steering(Some(steer)));
            for _ in 0..steps {
                step_target(&mut d, DRIVING_TICK, true, f32::from(target));
                assert_round_trip(d.can_state(true, true));
            }
        }
        d.reset_motion_to_parked();
        d.shift(GearSelector::Reverse).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(30));
        d.apply_command(DrivingCommand::Steering(Some(-360)));
        for _ in 0..40 {
            step_target(&mut d, DRIVING_TICK, true, 30.0);
            assert_round_trip(d.can_state(true, true));
        }
        d.reset_motion_to_parked();
        d.shift(GearSelector::Manual).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(130));
        for _ in 0..100 {
            step_target(&mut d, DRIVING_TICK, true, 130.0);
            assert_round_trip(d.can_state(true, true));
        }
    }

    #[test]
    fn reverse_flips_yaw_sign_and_stt_stops_ticking_when_disabled() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Reverse).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(20));
        d.apply_command(DrivingCommand::Steering(Some(180)));
        for _ in 0..40 {
            step_target(&mut d, DRIVING_TICK, true, 20.0);
        }
        assert!(d.yaw_rate_rad_s() < 0.0, "left lock in reverse flips yaw sign");

        d.reset_motion_to_parked();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(40));
        for _ in 0..60 {
            step_target(&mut d, DRIVING_TICK, true, 40.0);
        }
        d.apply_command(DrivingCommand::TargetSpeed(0));
        for _ in 0..80 {
            step_target(&mut d, DRIVING_TICK, true, 0.0);
        }
        assert!(d.needs_tick(LongitudinalInput::TargetSpeed(0.0), true));
        assert_eq!(d.can_state(true, true).telemetry.rpm, 0);
        assert!(
            !d.needs_tick(LongitudinalInput::TargetSpeed(0.0), false),
            "STT disabled does not spin 10 Hz timer"
        );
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
        assert_eq!(d.gas_pedal(), 0.0);
        assert_eq!(d.brake_pedal(), 0.0);

        d.apply_command(DrivingCommand::Fuel(35));
        assert_eq!(d.can_state(true, true).telemetry.range_km, 220);
        assert_eq!(d.can_state(false, true).telemetry.battery_voltage_dv, IGNITION_OFF_VOLTAGE_DV);
        assert_eq!(d.can_state(false, false).telemetry.battery_voltage_dv, 0);
    }

    #[test]
    fn parked_gnss_fix_matches_fix_parked_and_reverse_flips_course_only_when_rolling() {
        let mut d = VehicleDynamics::default();
        assert_eq!(d.gnss_fix(), Fix::PARKED);
        assert_eq!(d.pose().heading_deg, Fix::PARKED.course);
        let mut imu = nac_gnss::motion::Motion::default();
        assert_eq!(imu.update(0.0, &d.gnss_fix()), nac_gnss::motion::Inertia::AT_REST);

        let munich = Fix {
            latitude: 48.1351,
            longitude: 11.5820,
            altitude: 519.0,
            speed: 0.0,
            course: 45.0,
        };
        d.set_origin(munich);
        assert_eq!(d.gnss_fix(), munich);
        assert_eq!(d.pose().heading_deg, 45.0);

        d.shift(GearSelector::Reverse).unwrap();
        assert_eq!(d.gnss_fix().course, 45.0);
        assert_eq!(d.pose().heading_deg, 45.0);

        for _ in 0..10 {
            step_target(&mut d, DRIVING_TICK, false, 10.0);
        }
        assert!(d.speed_mps() > 0.5);
        assert!((d.pose().heading_deg - 45.0).abs() < 1e-6);
        assert!((d.gnss_fix().course - 225.0).abs() < 1e-6);

        let before = d.gnss_fix();
        d.set_origin(Fix { latitude: 95.0, ..munich });
        assert_eq!(d.gnss_fix(), before);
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
            step_target(&mut d, dt, true, 90.0);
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
        d.apply_command(DrivingCommand::Steering(Some(180)));
        let mut curve_gnss_m = 0.0;
        let mut curve_rl: u64 = 0;
        let mut curve_rr: u64 = 0;
        let mut last_inertia = Inertia::AT_REST;
        for step in 0..200 {
            step_target(&mut d, dt, true, 72.0);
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
        d.apply_command(DrivingCommand::TargetSpeed(0));
        for step in 0..100 {
            step_target(&mut d, dt, true, 0.0);
            t_s += 0.1;
            if step % 10 == 0 {
                imu.update(t_s, &d.gnss_fix());
            }
        }
        assert_eq!(d.gnss_fix().speed, 0.0);
        d.shift(GearSelector::Reverse).unwrap();
        d.apply_command(DrivingCommand::TargetSpeed(20));
        d.apply_command(DrivingCommand::Steering(Some(180)));
        let mut rev_inertia = Inertia::AT_REST;
        for step in 1..=40 {
            step_target(&mut d, dt, true, 20.0);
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
            step_target(&mut d, dt, true, 4.0);
        }
        assert!(d.speed_mps() > 0.5 && d.speed_mps() <= SHIFT_INTERLOCK_MPS);
        d.shift(GearSelector::Drive).unwrap();
        assert_eq!(d.speed_mps(), 0.0);
        assert_eq!(d.inputs().target_speed_kmh, 0.0);
        assert_eq!(d.gnss_fix().speed, 0.0);
        for step in 1..=20 {
            let target = d.inputs().target_speed_kmh;
            step_target(&mut d, dt, true, target);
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
        d.apply_command(DrivingCommand::Steering(Some(0)));
        d.apply_command(DrivingCommand::TargetSpeed(2));
        for _ in 0..20 {
            step_target(&mut d, dt, true, 2.0);
        }
        d.shift(GearSelector::Neutral).unwrap();
        let before_stop = d.gnss_fix();
        for _ in 0..6 {
            step_target(&mut d, Duration::from_secs(1), true, 0.0);
        }
        let after_stop = d.gnss_fix();
        assert_eq!(after_stop.speed, 0.0);
        let travel_bearing = Position::new(before_stop.latitude, before_stop.longitude)
            .bearing_to(&Position::new(after_stop.latitude, after_stop.longitude));
        let rev_bearing = wrap_degrees(d.pose.heading_deg + 180.0);
        let diff = (travel_bearing - rev_bearing + 540.0).rem_euclid(360.0) - 180.0;
        assert!(diff.abs() < 1.0, "final reverse coast tick must move backward, diff={diff:.2}");
    }

    #[test]
    fn released_steering_stays_put_at_standstill_and_self_centers_while_rolling() {
        let mut d = VehicleDynamics::default();
        d.shift(GearSelector::Drive).unwrap();
        d.apply_command(DrivingCommand::Steering(Some(240)));
        assert!(d.steering_wheel_held());
        assert_eq!(d.inputs().steering_deg, 240.0);

        d.apply_command(DrivingCommand::Steering(None));
        assert!(!d.steering_wheel_held());
        for _ in 0..10 {
            step_target(&mut d, DRIVING_TICK, false, 0.0);
        }
        assert_eq!(d.inputs().steering_deg, 240.0, "wheel stays turned at standstill");

        for _ in 0..30 {
            step_target(&mut d, DRIVING_TICK, false, 30.0);
        }
        assert_eq!(d.inputs().steering_deg, 0.0, "released wheel self-centers while rolling");
    }

    #[test]
    fn wheel_geometry_matches_firmware_dpp_formula() {
        let geom = WheelGeometry::from_coding(Some(0x019d), Some(0x30), Some(0x0626));
        assert_eq!(geom, WheelGeometry::default());
        assert_eq!((geom.diameter_mm, geom.ticks_per_rev, geom.track_mm), (413, 48, 1574));
        let firmware_dpp_mm =
            (f64::from(geom.diameter_mm) * std::f64::consts::PI) / f64::from(geom.ticks_per_rev);
        assert!((geom.meters_per_tick() * 1000.0 - firmware_dpp_mm).abs() < 1e-12);
    }
}
