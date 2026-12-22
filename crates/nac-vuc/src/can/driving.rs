//! Driving, steering, wheel-tick, fuel, trip-computer, Stop & Start, and 12 V supply frames.
//!
//! Bit positions match `SensorFramework`'s 64-bit big-endian MSB-first layout. Unverified scalings
//! are consolidated in `docs/vuc.md`.

use std::fmt;

use super::{CLUSTER_COMMAND, Gear, PARKING_BRAKE, Signal, bus_frame, frame};
use crate::devices;

pub const WHEEL_TICK_MODULUS: u16 = 0x7fff;
pub const OBC_INVALID_U16: u16 = 0xffff;
pub const OBC_INVALID_U8: u8 = 0xff;
pub const PARKED_IDLE_RPM: u16 = 875;
pub const DEFAULT_FUEL_PCT: u8 = 70;
pub const DEFAULT_RANGE_KM: u16 = 440;
pub const RUNNING_VOLTAGE_DV: u8 = 142;
pub const IGNITION_OFF_VOLTAGE_DV: u8 = 124;

/// Wire range ceilings shared by CAN encoders, VUC-link validation, and host dynamics.
pub const MAX_ODOMETER_TENTHS: u32 = 0x00ff_ffff;
pub const MAX_RPM: u16 = 8191;
pub const MAX_ACCEL_PEDAL: u8 = 200;
pub const MAX_CONSO_TENTHS: u16 = 300;
pub const MAX_RANGE_KM: u16 = 2000;
pub const MAX_TRIP_DISTANCE_KM: u16 = 50_000;
pub const MAX_TRIP_SPEED_KMH: u8 = 250;
pub const MAX_STT_SECS: u16 = 3 * 3600 + 59 * 60 + 59;

const TYPE_BATTERY_VOLTAGE: u8 = 0x07;

pub(super) const STEERING_FRAME: u16 = 0x10b;
pub(super) const FUEL_FRAME: u16 = 0x161;
pub(super) const OBC_INSTANT_FRAME: u16 = 0x221;
pub(super) const OBC_TRIP2_FRAME: u16 = 0x261;
pub(super) const OBC_TRIP1_FRAME: u16 = 0x2a1;
pub(super) const STT_TIMER_FRAME: u16 = 0x3e1;

const SPEED_RPM: Signal = Signal::new(0, 16);
const SPEED_VITV: Signal = Signal::new(16, 16);
const ACCEL_PEDAL: Signal = Signal::new(48, 8);
const SPEED_VALID: Signal = Signal::new(56, 1);

const RL_FAULT: Signal = Signal::new(8, 1);
const RL_TICKS: Signal = Signal::new(9, 15);
const RR_FAULT: Signal = Signal::new(24, 1);
const RR_TICKS: Signal = Signal::new(25, 15);

const STEERING_ANGLE: Signal = Signal::new(0, 16);
const STEERING_VALID: Signal = Signal::new(31, 1);
const GEAR_NIBBLE: Signal = Signal::new(8, 4);
const ENGINE_RPM: Signal = Signal::new(0, 16);
const BRAKE_SWITCH: Signal = Signal::new(38, 1);
const FUEL_LEVEL: Signal = Signal::new(24, 8);

const CONSO_INHIBIT: Signal = Signal::new(0, 1);
const RANGE_INHIBIT: Signal = Signal::new(1, 1);
const INSTANT_CONSO: Signal = Signal::new(8, 16);
const AUTONOMY_RANGE: Signal = Signal::new(24, 16);
const REMAINING_DIST: Signal = Signal::new(40, 16);

const TRIP_AVG_SPEED: Signal = Signal::new(0, 8);
const TRIP_DISTANCE: Signal = Signal::new(8, 16);
const TRIP_AVG_CONSO: Signal = Signal::new(24, 16);

const STT_HOURS: Signal = Signal::new(0, 2);
const STT_MINUTES: Signal = Signal::new(2, 6);
const STT_SECONDS: Signal = Signal::new(8, 6);
const STT_AVAIL: Signal = Signal::new(24, 2);

const TRIP1_RESET: Signal = Signal::new(6, 1);
const TRIP2_RESET: Signal = Signal::new(7, 1);

/// Engaged forward ratio of the six-speed automatic transmission (`1..=6`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ForwardGear {
    #[default]
    First = 1,
    Second = 2,
    Third = 3,
    Fourth = 4,
    Fifth = 5,
    Sixth = 6,
}

impl ForwardGear {
    pub const ALL: [Self; 6] =
        [Self::First, Self::Second, Self::Third, Self::Fourth, Self::Fifth, Self::Sixth];

    /// One-based gear number (`1..=6`).
    pub const fn number(self) -> u8 {
        self as u8
    }

    /// Zero-based table index (`0..6`).
    pub const fn index(self) -> usize {
        (self as u8 - 1) as usize
    }

    /// Parses a one-based gear number (`1..=6`).
    pub const fn from_number(number: u8) -> Option<Self> {
        match number {
            1 => Some(Self::First),
            2 => Some(Self::Second),
            3 => Some(Self::Third),
            4 => Some(Self::Fourth),
            5 => Some(Self::Fifth),
            6 => Some(Self::Sixth),
            _ => None,
        }
    }

    /// Next higher gear, or `None` in 6th.
    pub const fn up(self) -> Option<Self> {
        Self::from_number(self.number() + 1)
    }

    /// Next lower gear, or `None` in 1st.
    pub const fn down(self) -> Option<Self> {
        Self::from_number(self.number() - 1)
    }
}

const DRIVE_NAMES: [&str; 6] = ["d1", "d2", "d3", "d4", "d5", "d6"];
const MANUAL_NAMES: [&str; 6] = ["m1", "m2", "m3", "m4", "m5", "m6"];

impl Gear {
    /// 4-bit `0x128` (`0x17b`) gear nibble (`0=P, 1=R, 2=N, 4..9=D1..D6, 10..15=M1..M6`).
    pub(super) const fn nibble(self) -> u8 {
        match self {
            Gear::Park => 0,
            Gear::Reverse => 1,
            Gear::Neutral => 2,
            Gear::Drive(g) => 3 + g.number(),
            Gear::Manual(g) => 9 + g.number(),
        }
    }

    /// Canonical token on the VUC link (`p`, `r`, `n`, `d1`..`d6`, `m1`..`m6`).
    pub const fn name(self) -> &'static str {
        match self {
            Gear::Park => "p",
            Gear::Reverse => "r",
            Gear::Neutral => "n",
            Gear::Drive(g) => DRIVE_NAMES[g.index()],
            Gear::Manual(g) => MANUAL_NAMES[g.index()],
        }
    }

    /// Parses a strict canonical VUC-link gear token (`p`, `r`, `n`, `d1`..`d6`, `m1`..`m6`).
    pub fn from_name(word: &str) -> Option<Self> {
        match word {
            "p" => Some(Gear::Park),
            "r" => Some(Gear::Reverse),
            "n" => Some(Gear::Neutral),
            _ => DRIVE_NAMES
                .iter()
                .position(|&name| name == word)
                .map(|i| Gear::Drive(ForwardGear::ALL[i]))
                .or_else(|| {
                    MANUAL_NAMES
                        .iter()
                        .position(|&name| name == word)
                        .map(|i| Gear::Manual(ForwardGear::ALL[i]))
                }),
        }
    }
}

/// Decodes Trip 1 (`0x1A9` bit 6) and Trip 2 (`0x1A9` bit 7) momentary reset levels.
pub fn trip_reset_levels(id: u16, data: &[u8]) -> Option<(bool, bool)> {
    let bytes: &[u8; 8] = (id == CLUSTER_COMMAND).then(|| data.try_into().ok()).flatten()?;
    Some((TRIP1_RESET.get(bytes) != 0, TRIP2_RESET.get(bytes) != 0))
}

/// One onboard trip-computer counter (`0x2A1` Trip 1 or `0x261` Trip 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TripReading {
    pub distance_km: u16,
    pub avg_speed_kmh: Option<u8>,
    pub avg_consumption_tenths: Option<u16>,
}

impl TripReading {
    pub(super) fn encode(self) -> [u8; 8] {
        let spd = self.avg_speed_kmh.map_or(OBC_INVALID_U8, |v| v.min(MAX_TRIP_SPEED_KMH));
        let conso =
            self.avg_consumption_tenths.map_or(OBC_INVALID_U16, |v| v.min(MAX_CONSO_TENTHS));
        frame(&[
            (TRIP_AVG_SPEED, u64::from(spd)),
            (TRIP_DISTANCE, u64::from(self.distance_km.min(MAX_TRIP_DISTANCE_KM))),
            (TRIP_AVG_CONSO, u64::from(conso)),
        ])
    }
}

impl fmt::Display for TripReading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ", self.distance_km)?;
        if let Some(v) = self.avg_speed_kmh {
            write!(f, "{v} ")?;
        } else {
            f.write_str("- ")?;
        }
        if let Some(v) = self.avg_consumption_tenths { write!(f, "{v}") } else { f.write_str("-") }
    }
}

/// Extended chassis, powertrain, OBC, and 12 V supply fields stored on [`super::Vehicle`] without
/// duplicating `speed`, `gear`, `handbrake`, or `odometer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrivingTelemetry {
    pub rpm: u16,
    pub accel_pedal: u8,
    pub brake: bool,
    pub steering_decideg: i16,
    pub wheel_ticks_rl: u16,
    pub wheel_ticks_rr: u16,
    pub fuel_level_pct: u8,
    pub instant_consumption_tenths: Option<u16>,
    pub range_km: u16,
    pub trip1: TripReading,
    pub trip2: TripReading,
    pub stt_secs: u16,
    pub battery_voltage_dv: u8,
}

impl Default for DrivingTelemetry {
    /// Parked car with ignition on (`875 rpm`, `70%` fuel, `440 km` range, `14.2 V`).
    fn default() -> Self {
        Self {
            rpm: PARKED_IDLE_RPM,
            accel_pedal: 0,
            brake: false,
            steering_decideg: 0,
            wheel_ticks_rl: 0,
            wheel_ticks_rr: 0,
            fuel_level_pct: DEFAULT_FUEL_PCT,
            instant_consumption_tenths: None,
            range_km: DEFAULT_RANGE_KM,
            trip1: TripReading::default(),
            trip2: TripReading::default(),
            stt_secs: 0,
            battery_voltage_dv: RUNNING_VOLTAGE_DV,
        }
    }
}

impl DrivingTelemetry {
    /// Parked copy preserving cumulative counters while zeroing steering, pedals, and instant load.
    pub(super) fn parked_from(self, ignition_on: bool) -> Self {
        Self {
            rpm: if ignition_on { PARKED_IDLE_RPM } else { 0 },
            accel_pedal: 0,
            brake: false,
            steering_decideg: 0,
            instant_consumption_tenths: None,
            battery_voltage_dv: if ignition_on {
                RUNNING_VOLTAGE_DV
            } else {
                IGNITION_OFF_VOLTAGE_DV
            },
            ..self
        }
    }

    pub(super) fn speed_frame(self, speed: u16) -> [u8; 8] {
        frame(&[
            (SPEED_RPM, u64::from(self.rpm.min(MAX_RPM).saturating_mul(8))),
            (SPEED_VITV, u64::from(speed)),
            (ACCEL_PEDAL, u64::from(self.accel_pedal.min(MAX_ACCEL_PEDAL))),
            (SPEED_VALID, 1),
        ])
    }

    pub(super) fn wheel_ticks_frame(self) -> [u8; 8] {
        frame(&[
            (RL_FAULT, 0),
            (RL_TICKS, u64::from(self.wheel_ticks_rl % WHEEL_TICK_MODULUS)),
            (RR_FAULT, 0),
            (RR_TICKS, u64::from(self.wheel_ticks_rr % WHEEL_TICK_MODULUS)),
        ])
    }

    pub(super) fn cluster_frame(gear: Gear, handbrake: bool) -> [u8; 8] {
        frame(&[(GEAR_NIBBLE, u64::from(gear.nibble())), (PARKING_BRAKE, u64::from(handbrake))])
    }

    pub(super) fn engine_frame(self) -> [u8; 8] {
        frame(&[
            (ENGINE_RPM, u64::from(self.rpm.min(MAX_RPM).saturating_mul(8))),
            (BRAKE_SWITCH, u64::from(self.brake)),
        ])
    }

    pub(super) fn extra_frames(self, stt_available: bool) -> Vec<Vec<u8>> {
        let instant =
            self.instant_consumption_tenths.map_or(OBC_INVALID_U16, |v| v.min(MAX_CONSO_TENTHS));
        let s = self.stt_secs.min(MAX_STT_SECS);
        vec![
            bus_frame(
                STEERING_FRAME,
                &frame(&[
                    (STEERING_ANGLE, u64::from(self.steering_decideg as u16)),
                    (STEERING_VALID, 1),
                ]),
            ),
            bus_frame(FUEL_FRAME, &frame(&[(FUEL_LEVEL, u64::from(self.fuel_level_pct.min(100)))])),
            bus_frame(
                OBC_INSTANT_FRAME,
                &frame(&[
                    (CONSO_INHIBIT, 0),
                    (RANGE_INHIBIT, 0),
                    (INSTANT_CONSO, u64::from(instant)),
                    (AUTONOMY_RANGE, u64::from(self.range_km.min(MAX_RANGE_KM))),
                    (REMAINING_DIST, u64::from(OBC_INVALID_U16)),
                ]),
            ),
            bus_frame(OBC_TRIP1_FRAME, &self.trip1.encode()),
            bus_frame(OBC_TRIP2_FRAME, &self.trip2.encode()),
            bus_frame(
                STT_TIMER_FRAME,
                &frame(&[
                    (STT_HOURS, u64::from(s / 3600)),
                    (STT_MINUTES, u64::from((s / 60) % 60)),
                    (STT_SECONDS, u64::from(s % 60)),
                    (STT_AVAIL, u64::from(stt_available)),
                ]),
            ),
            devices::to_head_unit(super::CHANNEL, TYPE_BATTERY_VOLTAGE, &[self.battery_voltage_dv]),
        ]
    }
}

/// Complete driving snapshot carried in one `driving ...` VUC-link message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrivingState {
    pub speed: u16,
    pub gear: Gear,
    pub handbrake: bool,
    pub odometer: u32,
    pub telemetry: DrivingTelemetry,
}
