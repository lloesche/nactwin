//! How strong a transmitter's field is where the car is: simple, terrain-agnostic models.
//!
//! **FM (VHF band II).** The field strength for 1 kW ERP is read off a curve family shaped
//! after ITU-R P.1546's curves for 100 MHz over land, 50 % of locations and 50 % of the time,
//! for a transmitting antenna 150 m above its surroundings and a receiving one 10 m above
//! ground ([`FM_CURVE`]), and never stronger than free space. A higher or lower transmitting
//! antenna gains or loses 20 dB a decade of height, half of that near the transmitter (where the
//! path is in sight either way) and all of it from 100 km on (where height decides what is over
//! the horizon). A car's antenna is 1.5 m above the road, not 10 m: [`CAR_HEIGHT_LOSS_DB`]
//! less. Hills, valleys and buildings are not known: the model is the average over them.
//!
//! **AM (long and medium wave).** The ground wave over average land (3 mS/m), by Norton's
//! approximation of the Sommerfeld attenuation over a flat Earth: 300 mV/m at 1 km for 1 kW
//! from a short monopole, falling with distance and with the ground's losses, which grow with
//! frequency (medium wave reaches less far than long wave). The sky wave, which carries medium
//! wave far at night, is left out.
//!
//! Both give dBµV/m for a transmitter's power in its direction to the car; [`field_strength`]
//! puts it together for a [`Transmitter`].

use nac_dirana::stations::Band;

use crate::geo::Position;
use crate::transmitter::Transmitter;

/// The field strength for 1 kW ERP (dBµV/m) at distances (km), for a transmitting antenna
/// 150 m high: the curve the FM model scales (see the module).
const FM_CURVE: [(f64, f64); 14] = [
    (1.0, 99.0),
    (2.0, 93.0),
    (5.0, 86.0),
    (10.0, 80.0),
    (20.0, 72.0),
    (30.0, 67.0),
    (50.0, 59.0),
    (70.0, 53.0),
    (100.0, 45.0),
    (150.0, 35.0),
    (200.0, 27.0),
    (300.0, 15.0),
    (500.0, -2.0),
    (1000.0, -30.0),
];
/// The height the curve is for (m), and the heights the model takes (m).
const FM_REFERENCE_HEIGHT: f64 = 150.0;
const FM_HEIGHTS: (f64, f64) = (10.0, 1200.0);
/// What a receiving antenna 1.5 m above ground loses against one 10 m high (dB).
pub const CAR_HEIGHT_LOSS_DB: f64 = 12.0;
/// How much weaker a directional transmitter radiates outside its main directions (dB).
const OFF_BEAM_DB: f64 = 10.0;
/// Paths shorter than this are taken as this long (km): the car is never in the mast.
const MIN_DISTANCE_KM: f64 = 0.2;

/// Free space: the field strength of 1 kW ERP (a half-wave dipole's) at `km` (dBµV/m).
fn free_space(km: f64) -> f64 {
    106.9 - 20.0 * km.log10()
}

/// The FM field strength of 1 kW ERP at `km` from an antenna `height` m high, 10 m above
/// ground (dBµV/m).
pub fn fm_field(km: f64, height: f64) -> f64 {
    let km = km.max(MIN_DISTANCE_KM);
    let curve = interpolate(&FM_CURVE, km);
    // the height's share: half near the transmitter, all of it from 100 km on
    let weight = (0.5 + 0.5 * (km / 10.0).log10()).clamp(0.5, 1.0);
    let height = height.clamp(FM_HEIGHTS.0, FM_HEIGHTS.1);
    let gain = 20.0 * (height / FM_REFERENCE_HEIGHT).log10() * weight;
    (curve + gain).min(free_space(km))
}

/// The curve's value at `km`, linear in the logarithm of the distance between its points and
/// going on with the slope of its ends beyond them.
fn interpolate(curve: &[(f64, f64)], km: f64) -> f64 {
    let at = curve.partition_point(|&(d, _)| d < km).clamp(1, curve.len() - 1);
    let ((d0, e0), (d1, e1)) = (curve[at - 1], curve[at]);
    let t = (km.log10() - d0.log10()) / (d1.log10() - d0.log10());
    e0 + t * (e1 - e0)
}

/// The ground's conductivity (S/m) and relative permittivity: average land.
const GROUND: (f64, f64) = (0.003, 15.0);

/// The AM ground-wave field strength of 1 kW from a short monopole at `km` on `khz` (dBµV/m).
pub fn am_field(km: f64, khz: u32) -> f64 {
    let km = km.max(MIN_DISTANCE_KM);
    let wavelength = 299_792.458 / f64::from(khz);
    let (sigma, permittivity) = GROUND;
    // Norton's numerical distance for vertical polarisation: x is the ground's conduction
    // against its displacement current, b the phase of its complex permittivity
    let x = 1.8e4 * sigma / (f64::from(khz) / 1000.0);
    let b = ((permittivity + 1.0) / x).atan();
    let p = std::f64::consts::PI * km * 1000.0 * b.cos() / (wavelength * x);
    let attenuation = (2.0 + 0.3 * p) / (2.0 + p + 0.6 * p * p);
    109.5 - 20.0 * km.log10() + 20.0 * attenuation.log10()
}

/// The field strength of `transmitter` at `place`, for a car's antenna (dBµV/m).
pub fn field_strength(transmitter: &Transmitter, place: &Position) -> f64 {
    let km = transmitter.position.distance_km(place);
    let power = 10.0 * f64::from(transmitter.erp_kw).max(1e-6).log10();
    let in_beam =
        km < MIN_DISTANCE_KM || transmitter.pattern.covers(transmitter.position.bearing_to(place));
    let beam = if in_beam { 0.0 } else { -OFF_BEAM_DB };
    let field = if Band::of(transmitter.khz) == Band::Fm {
        fm_field(km, f64::from(transmitter.height)) - CAR_HEIGHT_LOSS_DB
    } else {
        am_field(km, transmitter.khz)
    };
    field + power + beam
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transmitter::tests::catalogue;

    #[test]
    fn fm_falls_with_distance_and_rises_with_height() {
        let at = |km| fm_field(km, 150.0);
        assert!(at(1.0) > at(10.0) && at(10.0) > at(100.0) && at(100.0) > at(400.0));
        assert!((at(10.0) - 80.0).abs() < 0.01 && (at(100.0) - 45.0).abs() < 0.01);
        assert!((at(40.0) - 62.5).abs() < 0.1, "between two points of the curve");
        assert!(at(0.01) <= free_space(MIN_DISTANCE_KM), "never above free space");
        // twice the height: +3 dB near, +6 dB far
        assert!((fm_field(5.0, 300.0) - at(5.0) - 3.0).abs() < 0.1);
        assert!((fm_field(200.0, 300.0) - at(200.0) - 6.0).abs() < 0.1);
        assert!(fm_field(2000.0, 150.0) < -40.0, "the curve goes on past its end");
    }

    #[test]
    fn am_ground_wave_reaches_farther_at_lower_frequencies() {
        // close in, both are near 300 mV/m at 1 km
        assert!((am_field(1.0, 1440) - 109.5).abs() < 1.5);
        let (long, medium) = (am_field(200.0, 198), am_field(200.0, 1440));
        assert!(long > medium + 15.0, "LW {long} MW {medium}");
        assert!(medium < 109.5 - 46.0, "MW loses more than the distance alone");
    }

    #[test]
    fn a_transmitter_s_field_follows_its_power_and_pattern() {
        let catalogue = catalogue();
        let [ndr, welle, ..] = catalogue.transmitters() else { panic!() };
        let north = ndr.position.moved(0.0, 20.0);
        let south = ndr.position.moved(180.0, 20.0);
        let ndr_north = field_strength(ndr, &north);
        assert!((ndr_north - field_strength(ndr, &south)).abs() < 0.01, "all around alike");
        // 10 kW against 80 kW, both mostly north (280°–40°)
        let welle_north = field_strength(welle, &north);
        assert!((ndr_north - welle_north - 9.03).abs() < 0.1);
        assert!((welle_north - field_strength(welle, &south) - OFF_BEAM_DB).abs() < 0.01);
        assert!((75.0..90.0).contains(&ndr_north), "{ndr_north}");
    }
}
