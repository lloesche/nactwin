//! Places on Earth: distances and directions between them, on a sphere (good to a few tenths
//! of a percent, far better than any propagation model).

use std::fmt;
use std::str::FromStr;

/// The Earth's mean radius (km).
const EARTH_RADIUS_KM: f64 = 6371.0;

/// Normalizes an angle in degrees into `[0.0, 360.0)` without `-0.0` or `360.0`.
pub fn wrap_degrees(degrees: f64) -> f64 {
    let deg = degrees.rem_euclid(360.0);
    if deg == 0.0 || deg >= 360.0 { 0.0 } else { deg }
}

/// A place: degrees north and east.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
}

impl Position {
    pub const fn new(latitude: f64, longitude: f64) -> Self {
        Position { latitude, longitude }
    }

    /// Whether the position is a place on Earth.
    pub fn is_valid(&self) -> bool {
        (-90.0..=90.0).contains(&self.latitude) && (-180.0..=180.0).contains(&self.longitude)
    }

    /// The great-circle distance to `other` (km).
    pub fn distance_km(&self, other: &Position) -> f64 {
        let (phi1, phi2) = (self.latitude.to_radians(), other.latitude.to_radians());
        let dphi = phi2 - phi1;
        let dlambda = (other.longitude - self.longitude).to_radians();
        let a =
            (dphi / 2.0).sin().powi(2) + phi1.cos() * phi2.cos() * (dlambda / 2.0).sin().powi(2);
        2.0 * EARTH_RADIUS_KM * a.clamp(0.0, 1.0).sqrt().asin()
    }

    /// The direction to `other` (degrees clockwise from north, `[0, 360)`).
    pub fn bearing_to(&self, other: &Position) -> f64 {
        let (phi1, phi2) = (self.latitude.to_radians(), other.latitude.to_radians());
        let dlambda = (other.longitude - self.longitude).to_radians();
        let y = dlambda.sin() * phi2.cos();
        let x = phi1.cos() * phi2.sin() - phi1.sin() * phi2.cos() * dlambda.cos();
        wrap_degrees(y.atan2(x).to_degrees())
    }

    /// The place `km` away in direction `bearing` (degrees from north).
    pub fn moved(&self, bearing: f64, km: f64) -> Position {
        let delta = km / EARTH_RADIUS_KM;
        let theta = bearing.to_radians();
        let phi1 = self.latitude.to_radians();
        let lambda1 = self.longitude.to_radians();
        let phi2 = (phi1.sin() * delta.cos() + phi1.cos() * delta.sin() * theta.cos())
            .clamp(-1.0, 1.0)
            .asin();
        let lambda2 = lambda1
            + (theta.sin() * delta.sin() * phi1.cos()).atan2(delta.cos() - phi1.sin() * phi2.sin());
        Position::new(phi2.to_degrees(), (lambda2.to_degrees() + 540.0).rem_euclid(360.0) - 180.0)
    }
}

/// `<latitude>,<longitude>` in degrees, e.g. `50.1109,8.6821`.
impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.5},{:.5}", self.latitude, self.longitude)
    }
}

impl FromStr for Position {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || format!("{text:?} is not <latitude>,<longitude> in degrees");
        let (latitude, longitude) = text.split_once(',').ok_or_else(invalid)?;
        let position = Position::new(
            latitude.trim().parse().map_err(|_| invalid())?,
            longitude.trim().parse().map_err(|_| invalid())?,
        );
        if position.is_valid() { Ok(position) } else { Err(invalid()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HAMBURG: Position = Position::new(53.5511, 9.9937);
    const FRANKFURT: Position = Position::new(50.1109, 8.6821);

    #[test]
    fn distances_and_directions() {
        let km = HAMBURG.distance_km(&FRANKFURT);
        assert!((km - 393.0).abs() < 3.0, "{km}");
        let bearing = HAMBURG.bearing_to(&FRANKFURT);
        assert!((190.0..200.0).contains(&bearing), "{bearing}");
        assert_eq!(HAMBURG.distance_km(&HAMBURG), 0.0);
        let there = HAMBURG.moved(bearing, km);
        assert!(there.distance_km(&FRANKFURT) < 0.01);
        let pole = Position::new(90.0, 0.0);
        assert!(pole.moved(0.0, 1.0).is_valid());
        assert!(pole.distance_km(&Position::new(-90.0, 0.0)).is_finite());
    }

    #[test]
    fn positions_parse_and_print() {
        assert_eq!("53.5511, 9.9937".parse::<Position>(), Ok(HAMBURG));
        assert_eq!(FRANKFURT.to_string().parse::<Position>(), Ok(FRANKFURT));
        for bad in ["53.5", "north,east", "91,0", "0,181"] {
            assert!(bad.parse::<Position>().is_err(), "{bad}");
        }
    }
}
