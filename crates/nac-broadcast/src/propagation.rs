//! How strong a transmitter's field is where the car is: simple, terrain-agnostic models.
//!
//! **FM (VHF band II).** The field strength for 1 kW ERP is interpolated logarithmically in
//! distance and transmitting antenna height from the official ITU-R P.1546-6 curves for
//! 100 MHz over land, 50 % of locations and 50 % of the time ([`FM_TABLE`], [`FM_HEIGHTS`]),
//! and never stronger than free space. Transmitting heights outside 10–1200 m are clamped to
//! the table's bounds; distances below 1 km are extrapolated logarithmically from the 1–2 km
//! segment down to [`MIN_DISTANCE_KM`] (capped at free space), and distances above 1000 km
//! continue with the 500–1000 km slope. A car's antenna is 1.5 m above the road, not 10 m:
//! [`CAR_HEIGHT_LOSS_DB`] less. Hills, valleys and buildings are not known: the model is the
//! average over them.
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

/// Standard transmitting antenna effective heights (m) in ITU-R P.1546-6 Figure 1.
const FM_HEIGHTS: [f64; 8] = [10.0, 20.0, 37.5, 75.0, 150.0, 300.0, 600.0, 1200.0];
/// Tabulated field strength for 1 kW ERP (dBµV/m) at distances (km) across [`FM_HEIGHTS`],
/// from ITU-R P.1546-6 (100 MHz, land path, 50 % time, 50 % locations).
const FM_TABLE: [(f64, [f64; 8]); 14] = [
    (1.0, [89.98, 92.18, 94.64, 97.38, 100.32, 103.12, 105.24, 106.36]),
    (2.0, [80.28, 83.09, 86.00, 89.21, 92.67, 96.12, 98.86, 100.28]),
    (5.0, [65.70, 69.92, 73.92, 78.02, 82.31, 86.66, 90.32, 92.25]),
    (10.0, [52.68, 57.84, 62.99, 68.25, 73.64, 79.02, 83.67, 86.15]),
    (20.0, [38.52, 43.98, 49.70, 55.79, 62.29, 69.13, 75.70, 79.77]),
    (30.0, [30.18, 35.58, 41.29, 47.46, 54.16, 61.44, 69.08, 75.25]),
    (50.0, [20.45, 25.29, 30.51, 36.26, 42.69, 49.98, 58.30, 67.14]),
    (70.0, [15.08, 18.96, 23.23, 28.11, 33.81, 40.70, 49.27, 59.71]),
    (100.0, [10.39, 12.76, 15.52, 18.91, 23.20, 28.88, 36.88, 48.52]),
    (150.0, [5.07, 6.07, 7.44, 9.35, 12.00, 15.77, 21.48, 31.29]),
    (200.0, [0.06, 0.57, 1.43, 2.79, 4.78, 7.63, 11.83, 18.96]),
    (300.0, [-10.00, -9.77, -9.20, -8.15, -6.55, -4.27, -1.13, 3.50]),
    (500.0, [-27.55, -27.41, -26.93, -25.98, -24.50, -22.42, -19.65, -16.04]),
    (1000.0, [-68.89, -68.78, -68.31, -67.39, -65.94, -63.89, -61.21, -57.84]),
];
/// What a car's receiving antenna 1.5 m above the road loses against the 10 m reference (dB):
/// ITU-R P.1546-6 Annex 5 §9 at 100 MHz for a city-centre car in urban clutter (`R = 15 m`,
/// `6.03 - J(ν) = -13.19 dB`; for comparison, suburban `R = 10 m` gives 9.8 dB and rural/open
/// 12.9 dB).
pub const CAR_HEIGHT_LOSS_DB: f64 = 13.2;
/// How much weaker a directional transmitter radiates outside its main directions (dB).
const OFF_BEAM_DB: f64 = 10.0;
/// Paths shorter than this are taken as this long (km): the car is never in the mast.
const MIN_DISTANCE_KM: f64 = 0.2;

/// Free space: the field strength of 1 kW ERP (a half-wave dipole's) at `km` (dBµV/m).
fn free_space(km: f64) -> f64 {
    106.9 - 20.0 * km.log10()
}

/// Logarithmic interpolation fraction of `x` between positive bracket endpoints `lo` and `hi`.
fn log_fraction(x: f64, lo: f64, hi: f64) -> f64 {
    (x.log10() - lo.log10()) / (hi.log10() - lo.log10())
}

/// The FM field strength of 1 kW ERP at `km` from an antenna `height` m high, 10 m above
/// ground (dBµV/m), interpolated logarithmically in distance and height per ITU-R P.1546-6.
pub fn fm_field(km: f64, height: f64) -> f64 {
    let km = km.max(MIN_DISTANCE_KM);
    let height = height.clamp(FM_HEIGHTS[0], FM_HEIGHTS[FM_HEIGHTS.len() - 1]);
    let row = FM_TABLE.partition_point(|&(d, _)| d < km).clamp(1, FM_TABLE.len() - 1);
    let col = FM_HEIGHTS.partition_point(|&h| h < height).clamp(1, FM_HEIGHTS.len() - 1);
    let td = log_fraction(km, FM_TABLE[row - 1].0, FM_TABLE[row].0);
    let th = log_fraction(height, FM_HEIGHTS[col - 1], FM_HEIGHTS[col]);
    let at_row = |r: &[f64; 8]| r[col - 1] + th * (r[col] - r[col - 1]);
    let e0 = at_row(&FM_TABLE[row - 1].1);
    let e1 = at_row(&FM_TABLE[row].1);
    (e0 + td * (e1 - e0)).min(free_space(km))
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
        // Official ITU-R P.1546-6 (100 MHz, land, 50% time, 150 m) anchor points
        assert!((at(10.0) - 73.64).abs() < 0.01);
        assert!((at(100.0) - 23.20).abs() < 0.01);
        assert!((at(200.0) - 4.78).abs() < 0.01);
        assert!((at(300.0) + 6.55).abs() < 0.01);
        assert!((at(40.0) - 47.7).abs() < 0.2, "between 30 and 50 km: {}", at(40.0));
        assert!(at(0.01) <= free_space(MIN_DISTANCE_KM), "never above free space");
        // Height gain peaks near the radio horizon (~50 km) and shrinks in troposcatter (200 km)
        let gain_50 = fm_field(50.0, 300.0) - at(50.0);
        let gain_200 = fm_field(200.0, 300.0) - at(200.0);
        assert!((gain_50 - 7.29).abs() < 0.05, "{gain_50}");
        assert!((gain_200 - 2.85).abs() < 0.05, "{gain_200}");
        assert!(gain_50 > gain_200);
        // Inter-column height interpolation and clamping
        let h100 = fm_field(50.0, 100.0);
        assert!(h100 > fm_field(50.0, 75.0) && h100 < fm_field(50.0, 150.0), "{h100}");
        assert_eq!(fm_field(50.0, -5.0), fm_field(50.0, 10.0));
        assert_eq!(fm_field(50.0, 5.0), fm_field(50.0, 10.0));
        assert_eq!(fm_field(50.0, 2000.0), fm_field(50.0, 1200.0));
        // Short and negative distances clamp to MIN_DISTANCE_KM and stay monotone below 1 km
        assert_eq!(fm_field(-5.0, 150.0), fm_field(MIN_DISTANCE_KM, 150.0));
        assert!(fm_field(0.3, 150.0) > fm_field(0.5, 150.0) && fm_field(0.5, 150.0) > at(1.0));
        assert!(fm_field(2000.0, 150.0) < -100.0, "the curve goes on past its end");
    }

    #[test]
    fn car_height_loss_matches_p1546_urban_clutter() {
        // ITU-R P.1546-6 Annex 5 §9 at f = 100 MHz, h2 = 1.5 m, urban clutter R = 15 m.
        let (f_mhz, h2, r_m) = (100.0_f64, 1.5_f64, 15.0_f64);
        let h_dif = r_m - h2;
        let theta_clut = (h_dif / 27.0).atan().to_degrees();
        let nu = 0.0108 * f_mhz.sqrt() * (h_dif * theta_clut).sqrt();
        let j_nu = 6.9 + 20.0 * (((nu - 0.1).powi(2) + 1.0).sqrt() + nu - 0.1).log10();
        let loss_db = j_nu - 6.03;
        assert!((CAR_HEIGHT_LOSS_DB - loss_db).abs() < 0.05, "loss={loss_db:.2}");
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
        assert!((70.0..85.0).contains(&ndr_north), "{ndr_north}");
    }
}
