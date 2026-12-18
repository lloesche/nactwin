//! The satellites the receiver tracks: a plausible sky over the car, the same for every place.
//!
//! The receiver reports every satellite in view (system, number, azimuth, elevation, signal)
//! and which it navigates with. The emulated sky is a fixed constellation of GPS and GLONASS
//! satellites, as a SiRF receiver tracks by default, turning slowly with the time of day so
//! the reports change as a real sky's do.

/// The navigation systems of satellites the receiver reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Gps,
    Glonass,
}

/// A satellite in view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Satellite {
    pub system: System,
    /// The satellite's number in its system (GPS PRN, GLONASS slot).
    pub number: u8,
    /// Degrees clockwise from north.
    pub azimuth: f64,
    /// Degrees above the horizon.
    pub elevation: f64,
    /// Carrier to noise density, dB-Hz.
    pub cn0: f64,
    /// Used in the navigation solution.
    pub used: bool,
}

/// The constellation: system, number, azimuth and elevation at midnight, signal.
const CONSTELLATION: [(System, u8, f64, f64, f64); 12] = [
    (System::Gps, 2, 45.0, 62.0, 44.0),
    (System::Gps, 5, 300.0, 35.0, 41.0),
    (System::Gps, 7, 120.0, 18.0, 36.0),
    (System::Gps, 13, 200.0, 74.0, 46.0),
    (System::Gps, 15, 260.0, 12.0, 33.0),
    (System::Gps, 18, 80.0, 41.0, 42.0),
    (System::Gps, 20, 165.0, 27.0, 39.0),
    (System::Gps, 29, 340.0, 55.0, 43.0),
    (System::Glonass, 3, 20.0, 30.0, 38.0),
    (System::Glonass, 9, 140.0, 48.0, 40.0),
    (System::Glonass, 17, 230.0, 22.0, 35.0),
    (System::Glonass, 23, 310.0, 66.0, 41.0),
];

/// Signals weaker than this aren't used for navigation.
const MIN_USED_CN0: f64 = 35.0;

/// The sky `seconds` into the UTC day: the constellation turned by 15 degrees an hour.
pub fn sky(seconds_of_day: u32) -> Vec<Satellite> {
    let turn = f64::from(seconds_of_day) * 15.0 / 3600.0;
    CONSTELLATION
        .iter()
        .map(|&(system, number, azimuth, elevation, cn0)| Satellite {
            system,
            number,
            azimuth: (azimuth + turn) % 360.0,
            elevation,
            cn0,
            used: cn0 >= MIN_USED_CN0,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sky_turns_with_the_day_and_most_satellites_are_used() {
        let midnight = sky(0);
        let six = sky(6 * 3600);
        assert_eq!(midnight.len(), six.len());
        assert_eq!(midnight[0].azimuth, 45.0);
        assert_eq!(six[0].azimuth, 135.0);
        assert_eq!(sky(20 * 3600)[0].azimuth, 345.0);
        let used = midnight.iter().filter(|satellite| satellite.used).count();
        assert!(used >= 8 && used < midnight.len());
    }
}
