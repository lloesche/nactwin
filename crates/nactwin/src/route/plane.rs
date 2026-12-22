//! Places on Earth as points on a plane, in metres.

use std::f64::consts::FRAC_PI_4;
use std::ops::{Add, Mul, Sub};

use nac_broadcast::geo::Position;

const EARTH_RADIUS_M: f64 = 6_371_000.0;

/// A point on the plane, or the way between two, in metres.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Vector {
    pub(super) east: f64,
    pub(super) north: f64,
}

impl Vector {
    pub(super) fn length(self) -> f64 {
        self.east.hypot(self.north)
    }

    /// The direction in radians, clockwise from north.
    pub(super) fn heading(self) -> f64 {
        self.east.atan2(self.north)
    }

    /// The unit vector pointing to `heading`.
    pub(super) fn towards(heading: f64) -> Self {
        Self { east: heading.sin(), north: heading.cos() }
    }

    /// How far `other` goes in this direction, times this vector's length.
    pub(super) fn dot(self, other: Self) -> f64 {
        self.east * other.east + self.north * other.north
    }

    /// How far `other` lies to the left of this direction, times this vector's length.
    pub(super) fn cross(self, other: Self) -> f64 {
        self.east * other.north - self.north * other.east
    }
}

impl Add for Vector {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self { east: self.east + other.east, north: self.north + other.north }
    }
}

impl Sub for Vector {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        self + other * -1.0
    }
}

impl Mul<f64> for Vector {
    type Output = Self;

    fn mul(self, factor: f64) -> Self {
        Self { east: self.east * factor, north: self.north * factor }
    }
}

/// `angle` brought into -π..π.
pub(super) fn wrap_angle(angle: f64) -> f64 {
    use std::f64::consts::{PI, TAU};
    (angle + PI).rem_euclid(TAU) - PI
}

/// Mercator projection scaled to true metres at `origin` so headings stay conformal over long
/// routes.
#[derive(Clone, Copy, Debug)]
pub(super) struct Plane {
    origin_lon_deg: f64,
    origin_merc_y: f64,
    scale_m: f64,
}

impl Plane {
    pub(super) fn at(origin: Position) -> Self {
        Self {
            origin_lon_deg: origin.longitude,
            origin_merc_y: mercator_y(origin.latitude),
            scale_m: EARTH_RADIUS_M * origin.latitude.to_radians().cos(),
        }
    }

    pub(super) fn project(&self, position: Position) -> Vector {
        // The short way round, also across the date line.
        let dlon_deg = (position.longitude - self.origin_lon_deg + 540.0).rem_euclid(360.0) - 180.0;
        Vector {
            east: self.scale_m * dlon_deg.to_radians(),
            north: self.scale_m * (mercator_y(position.latitude) - self.origin_merc_y),
        }
    }
}

fn mercator_y(lat_deg: f64) -> f64 {
    let clamped = lat_deg.clamp(-85.0, 85.0).to_radians();
    (FRAC_PI_4 + 0.5 * clamped).tan().ln()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_mercator_preserves_headings_far_from_origin() {
        let plane = Plane::at(Position::new(48.0, 11.0));
        // 10 degrees north of origin: a local 45° NE step must still project at 45°.
        let lat = 58.0_f64;
        let dlat = 0.001;
        let dlon = dlat / lat.to_radians().cos();
        let a = plane.project(Position::new(lat, 11.0));
        let b = plane.project(Position::new(lat + dlat, 11.0 + dlon));
        let heading_deg = (b - a).heading().to_degrees();
        assert!((heading_deg - 45.0).abs() < 0.05, "heading was {heading_deg}°");
    }
}
