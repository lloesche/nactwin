//! Pure stateless powertrain tables and longitudinal physics for the Citroën Grand C4 Picasso II
//! 2.0 BlueHDi 150 EAT6 (110 kW / 370 Nm, Aisin AM6-III six-speed automatic).

use nac_vuc::can::{ForwardGear, PARKED_IDLE_RPM};

use super::dynamics::{GearSelector, LongitudinalInput, MAX_REVERSE_KMH};

/// Brake pedal depression (%) used while holding against `D`/`M`/`R` creep.
pub(super) const HOLD_BRAKE_PCT: f32 = 25.0;
/// Minimum brake pedal (%) that physically holds standstill against `D`/`M`/`R` idle creep
/// (`(CREEP_MAX_ACCEL_MPS2 - rolling_drag) / MAX_BRAKE_DECEL_MPS2 ≈ 11.8%`).
pub(super) const CREEP_HOLD_BRAKE_PCT: f32 = 12.0;

/// Wanted-speed foot settling times and comfort acceleration/braking limits.
const ACCEL_SETTLE_SECS: f64 = 0.50;
const BRAKE_SETTLE_SECS: f64 = 0.35;
const FOOT_MAX_ACCEL_MPS2: f64 = 1.8;
const FOOT_MAX_BRAKE_MPS2: f64 = 2.5;

/// Vehicle mass, tyre radius, drivetrain, aerodynamic drag, and braking constants
/// (~1 550 kg kerb + ~7% rotating inertia, 205/55R16 tyres, C_d*A ~ 0.71 m²).
const EFFECTIVE_MASS_KG: f64 = 1658.0;
const WHEEL_RADIUS_M: f64 = 0.316;
const DRIVETRAIN_EFFICIENCY: f64 = 0.88;
const FINAL_DRIVE: f64 = 3.07;
const ROLLING_RESIST_N: f64 = 167.0;
const AERO_DRAG_K: f64 = 0.435;
pub(super) const MAX_TRACTION_ACCEL_MPS2: f64 = 3.5;
const MAX_BRAKE_DECEL_MPS2: f64 = 8.5;
const ENGINE_BRAKE_MPS2: f64 = 0.40;
/// Torque-converter idle creep in `D`/`M`/`R`: creeps at 0% and 8% brake, stops cleanly at 20%.
const CREEP_MAX_ACCEL_MPS2: f64 = 1.10;
const CREEP_SPEED_MPS: f64 = 2.0;
/// Idle fuel flow (L/h) and diesel brake-specific fuel consumption (L/kWh, ~205 g/kWh).
const IDLE_FUEL_LPH: f64 = 0.9;
const DIESEL_BSFC_L_PER_KWH: f64 = 0.245;

/// Public Aisin AM6-III (EAT6) internal ratios: 1st..6th and Reverse (gearboxlist.com /
/// auto-data.net). Final drive (`3.07`) is an estimate giving ~2 250 rpm at 130 km/h and
/// ~3 630 rpm at 210 km/h in 6th.
const EAT6_RATIOS: [f64; 6] = [4.043, 2.370, 1.555, 1.159, 0.852, 0.671];
const REVERSE_RATIO: f64 = 3.192;

/// Piecewise-linear full-load crankshaft torque curve `(rpm, Nm)` for the 2.0 BlueHDi 150
/// (110 kW @ 3 750–4 000 rpm, 370 Nm @ 2 000 rpm; PSA DW10FD public spec).
const TORQUE_CURVE: [(f64, f64); 10] = [
    (875.0, 180.0),
    (1250.0, 280.0),
    (1750.0, 360.0),
    (2000.0, 370.0),
    (2750.0, 345.0),
    (3500.0, 300.0),
    (4000.0, 263.0),
    (4500.0, 210.0),
    (4800.0, 140.0),
    (5000.0, 0.0),
];

/// Calm diesel EAT6 shift thresholds `(up_light, up_hard, down_light, down_kick)` in km/h for
/// 1↔2 through 5↔6. `down(gas) < up(gas)` everywhere with ≥ 8 km/h hysteresis so steady cruising
/// never hunts while floored user gas kicks down cleanly.
const EAT6_SHIFTS: [(f64, f64, f64, f64); 5] = [
    (20.0, 36.0, 11.0, 28.0),
    (32.0, 63.0, 22.0, 48.0),
    (44.0, 96.0, 33.0, 72.0),
    (58.0, 128.0, 44.0, 98.0),
    (68.0, 172.0, 58.0, 132.0),
];

pub(super) const MANUAL_MIN_RPM: f64 = 1100.0;
pub(super) const MANUAL_MAX_RPM: f64 = 4400.0;
const AUTO_UPSHIFT_RPM: f64 = 4500.0;
const AUTO_DOWNSHIFT_RPM: f64 = 1000.0;
const MAX_ENGINE_RPM: f64 = 4800.0;
const LIMITER_KICKDOWN_PCT: f32 = 95.0;

pub(super) fn clamp_percent(pct: f32) -> f32 {
    if pct.is_finite() { pct.clamp(0.0, 100.0) } else { 0.0 }
}

fn gear_ratio(sel: GearSelector, gear: ForwardGear) -> Option<f64> {
    match sel {
        GearSelector::Drive | GearSelector::Manual => Some(EAT6_RATIOS[gear.index()]),
        GearSelector::Reverse => Some(REVERSE_RATIO),
        GearSelector::Park | GearSelector::Neutral => None,
    }
}

fn rpm_for_ratio(speed_mps: f64, ratio: f64) -> f64 {
    speed_mps * ratio * FINAL_DRIVE * 60.0 / (std::f64::consts::TAU * WHEEL_RADIUS_M)
}

pub(super) fn rpm_for_gear(speed_mps: f64, gear: ForwardGear) -> f64 {
    rpm_for_ratio(speed_mps, EAT6_RATIOS[gear.index()])
}

pub(super) fn cruising_gear_for_speed(speed_mps: f64) -> ForwardGear {
    ForwardGear::ALL
        .into_iter()
        .rev()
        .find(|&g| rpm_for_gear(speed_mps, g) >= 1400.0)
        .unwrap_or(ForwardGear::First)
}

/// Advances the engaged forward gear for one step in `D` or `M`. Kickdown is only enabled when
/// the user presses the gas pedal directly (`allow_kickdown`).
pub(super) fn next_forward_gear(
    sel: GearSelector,
    mut gear: ForwardGear,
    speed_mps: f64,
    gas_frac: f64,
    allow_kickdown: bool,
) -> ForwardGear {
    let speed_kmh = speed_mps * 3.6;
    match sel {
        GearSelector::Drive => {
            while let Some(next) = gear.up() {
                let (up_light, up_hard, _, _) = EAT6_SHIFTS[gear.index()];
                let up_kmh = up_light + (up_hard - up_light) * gas_frac.powf(1.8);
                if speed_kmh >= up_kmh || rpm_for_gear(speed_mps, gear) >= AUTO_UPSHIFT_RPM {
                    gear = next;
                } else {
                    break;
                }
            }
            let kick = if allow_kickdown {
                ((gas_frac - 0.85) / 0.15).clamp(0.0, 1.0).powi(2)
            } else {
                0.0
            };
            while let Some(prev) = gear.down() {
                let (_, _, down_light, down_kick) = EAT6_SHIFTS[prev.index()];
                let down_kmh = down_light + (down_kick - down_light) * kick;
                if speed_kmh <= down_kmh && rpm_for_gear(speed_mps, prev) <= MANUAL_MAX_RPM {
                    gear = prev;
                } else {
                    break;
                }
            }
        }
        GearSelector::Manual => {
            while let Some(next) = gear.up()
                && rpm_for_gear(speed_mps, gear) >= AUTO_UPSHIFT_RPM
            {
                gear = next;
            }
            while let Some(prev) = gear.down()
                && rpm_for_gear(speed_mps, gear) <= AUTO_DOWNSHIFT_RPM
            {
                gear = prev;
            }
        }
        GearSelector::Park | GearSelector::Reverse | GearSelector::Neutral => {}
    }
    gear
}

pub(super) fn engine_rpm(
    sel: GearSelector,
    gear: ForwardGear,
    speed_mps: f64,
    gas_frac: f64,
) -> f64 {
    let idle = f64::from(PARKED_IDLE_RPM);
    if let Some(ratio) = gear_ratio(sel, gear) {
        let raw = rpm_for_ratio(speed_mps, ratio);
        raw.max(idle + 900.0 * gas_frac).clamp(idle, MAX_ENGINE_RPM)
    } else if sel == GearSelector::Neutral {
        (idle + 2500.0 * gas_frac).clamp(idle, MAX_ENGINE_RPM)
    } else {
        idle
    }
}

pub(super) fn fuel_flow_lph(
    sel: GearSelector,
    gear: ForwardGear,
    speed_mps: f64,
    gas_frac: f64,
) -> f64 {
    let in_gear = gear_ratio(sel, gear).is_some();
    if in_gear && gas_frac < 0.005 && speed_mps * 3.6 > 20.0 {
        return 0.0;
    }
    let rpm = engine_rpm(sel, gear, speed_mps, gas_frac);
    let torque_nm = if in_gear { gas_frac * max_torque_nm(rpm) } else { 0.0 };
    let power_kw = torque_nm * rpm * (std::f64::consts::TAU / 60_000.0);
    IDLE_FUEL_LPH + power_kw * DIESEL_BSFC_L_PER_KWH
}

pub(super) fn instant_l100(
    sel: GearSelector,
    gear: ForwardGear,
    speed_mps: f64,
    gas_frac: f64,
) -> f64 {
    let speed_kmh = speed_mps * 3.6;
    if speed_kmh < 1.0 {
        0.0
    } else {
        fuel_flow_lph(sel, gear, speed_mps, gas_frac) * 100.0 / speed_kmh
    }
}

fn max_torque_nm(rpm: f64) -> f64 {
    if rpm <= TORQUE_CURVE[0].0 {
        return TORQUE_CURVE[0].1;
    }
    for pair in TORQUE_CURVE.windows(2) {
        let ((r0, t0), (r1, t1)) = (pair[0], pair[1]);
        if rpm <= r1 {
            return t0 + (t1 - t0) * ((rpm - r0) / (r1 - r0));
        }
    }
    0.0
}

fn road_drag_mps2(speed_mps: f64) -> f64 {
    (ROLLING_RESIST_N + AERO_DRAG_K * speed_mps * speed_mps) / EFFECTIVE_MASS_KG
}

fn creep_accel_mps2(speed_mps: f64) -> f64 {
    CREEP_MAX_ACCEL_MPS2 * (1.0 - speed_mps / CREEP_SPEED_MPS).max(0.0)
}

fn engine_brake_mps2(speed_mps: f64, gas_frac: f64) -> f64 {
    if speed_mps <= CREEP_SPEED_MPS {
        0.0
    } else {
        ENGINE_BRAKE_MPS2 * (1.0 - gas_frac / 0.05).clamp(0.0, 1.0)
    }
}

fn full_wheel_accel_mps2(sel: GearSelector, gear: ForwardGear, speed_mps: f64) -> f64 {
    let Some(ratio) = gear_ratio(sel, gear) else {
        return 0.0;
    };
    let rpm = rpm_for_ratio(speed_mps, ratio).clamp(f64::from(PARKED_IDLE_RPM), MAX_ENGINE_RPM);
    let mut accel = max_torque_nm(rpm) * ratio * FINAL_DRIVE * DRIVETRAIN_EFFICIENCY
        / (WHEEL_RADIUS_M * EFFECTIVE_MASS_KG);
    if sel == GearSelector::Reverse {
        let rev_limit = f64::from(MAX_REVERSE_KMH) / 3.6;
        accel *= ((rev_limit - speed_mps) / 0.4).clamp(0.0, 1.0);
    }
    accel
}

/// Integrates longitudinal speed over `dt_s` from physical gas & brake pedal fractions (`0..=1`).
pub(super) fn step_longitudinal(
    sel: GearSelector,
    gear: ForwardGear,
    speed_mps: f64,
    gas: f64,
    brake: f64,
    engine_running: bool,
    dt_s: f64,
) -> f64 {
    if sel == GearSelector::Park {
        return 0.0;
    }
    let drag = road_drag_mps2(speed_mps);
    let brake_decel = brake * MAX_BRAKE_DECEL_MPS2;
    if sel == GearSelector::Neutral {
        return (speed_mps - (drag + brake_decel) * dt_s).max(0.0);
    }
    let propulsion = if engine_running {
        let drive =
            (gas * full_wheel_accel_mps2(sel, gear, speed_mps)).min(MAX_TRACTION_ACCEL_MPS2);
        drive.max(creep_accel_mps2(speed_mps))
    } else {
        0.0
    };
    let total_drag = drag + engine_brake_mps2(speed_mps, gas) + brake_decel;
    if speed_mps <= 0.001 && propulsion <= total_drag {
        0.0
    } else {
        (speed_mps + (propulsion - total_drag) * dt_s).max(0.0)
    }
}

/// Resolves `(gas_pct, brake_pct)` in `0..=100` for one step from [`LongitudinalInput`].
pub(super) fn control_pedals(
    sel: GearSelector,
    gear: ForwardGear,
    speed_mps: f64,
    control: LongitudinalInput,
    dt_s: f64,
) -> (f32, f32) {
    match control {
        LongitudinalInput::TargetSpeed(kmh) => {
            let max_kmh = if sel == GearSelector::Neutral { 0.0 } else { sel.max_speed_kmh() };
            let target_mps = f64::from(kmh.clamp(0.0, max_kmh)) / 3.6;
            speed_controller(sel, gear, speed_mps, target_mps, true, dt_s)
        }
        LongitudinalInput::Cruise(kmh) => {
            let target_mps = f64::from(kmh.clamp(0.0, sel.max_speed_kmh())) / 3.6;
            speed_controller(sel, gear, speed_mps, target_mps, false, dt_s)
        }
        LongitudinalInput::Pedals { gas, brake, cruise_kmh, limit_kmh } => {
            let mut gas = clamp_percent(gas);
            let brake = clamp_percent(brake);
            if brake > 0.0 || !sel.is_forward() {
                return (if brake > 0.0 { 0.0 } else { gas }, brake);
            }
            if let Some(cruise) = cruise_kmh {
                let (c_gas, _) =
                    speed_controller(sel, gear, speed_mps, f64::from(cruise) / 3.6, false, dt_s);
                gas = gas.max(c_gas);
            }
            if let Some(limit) = limit_kmh
                && gas < LIMITER_KICKDOWN_PCT
            {
                let (cap_gas, _) =
                    speed_controller(sel, gear, speed_mps, f64::from(limit) / 3.6, false, dt_s);
                gas = gas.min(cap_gas);
            }
            (gas, 0.0)
        }
    }
}

/// Calm feedforward + proportional speed controller (`<= 1.8 m/s²` accel, `<= 2.5 m/s²` brake).
/// When `allow_brake` is false (cruise control), overspeed coasts back down with zero brake.
fn speed_controller(
    sel: GearSelector,
    gear: ForwardGear,
    speed_mps: f64,
    target_mps: f64,
    allow_brake: bool,
    dt_s: f64,
) -> (f32, f32) {
    if sel == GearSelector::Park {
        return (0.0, 0.0);
    }
    let drag = road_drag_mps2(speed_mps);
    if sel == GearSelector::Neutral {
        if !allow_brake || speed_mps <= 0.01 || target_mps > 0.01 {
            return (0.0, 0.0);
        }
        let desired = (-speed_mps / BRAKE_SETTLE_SECS.max(dt_s)).max(-FOOT_MAX_BRAKE_MPS2);
        let need_brake = (-drag - desired).max(0.0);
        return (0.0, (need_brake / MAX_BRAKE_DECEL_MPS2 * 100.0).clamp(0.0, 100.0) as f32);
    }
    if allow_brake && target_mps <= 0.01 && speed_mps <= 0.02 {
        return (0.0, HOLD_BRAKE_PCT);
    }
    let tau = if target_mps < speed_mps { BRAKE_SETTLE_SECS } else { ACCEL_SETTLE_SECS }.max(dt_s);
    let desired = ((target_mps - speed_mps) / tau).clamp(-FOOT_MAX_BRAKE_MPS2, FOOT_MAX_ACCEL_MPS2);
    let creep = creep_accel_mps2(speed_mps);
    let coast = creep - (drag + engine_brake_mps2(speed_mps, 0.0));

    if target_mps <= 0.01 || desired < coast {
        if !allow_brake {
            return (0.0, 0.0);
        }
        let need_brake = (coast - desired).max(0.0);
        let mut brake_pct = (need_brake / MAX_BRAKE_DECEL_MPS2 * 100.0).clamp(0.0, 100.0) as f32;
        if target_mps <= 0.01 && speed_mps < 0.5 {
            brake_pct = brake_pct.max(HOLD_BRAKE_PCT);
        }
        return (0.0, brake_pct);
    }
    if target_mps < speed_mps && speed_mps + coast * dt_s >= target_mps {
        return (0.0, 0.0);
    }
    let req_prop = desired + drag;
    let full = full_wheel_accel_mps2(sel, gear, speed_mps);
    if req_prop <= creep || full <= 1e-6 {
        return (0.0, 0.0);
    }
    ((req_prop / full * 100.0).clamp(0.0, 100.0) as f32, 0.0)
}
