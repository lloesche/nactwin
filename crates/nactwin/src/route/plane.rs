//! Places on Earth as points on a plane, in metres.

use std::ops::{Add, Mul, Sub};

const METRES_PER_DEGREE: f64 = 6_371_000.0 * std::f64::consts::PI / 180.0;

/// A place on Earth, in degrees north and east.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Position {
    pub(super) latitude: f64,
    pub(super) longitude: f64,
}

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

/// The plane that touches the Earth at `origin`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Plane {
    origin: Position,
}

impl Plane {
    pub(super) fn at(origin: Position) -> Self {
        Self { origin }
    }

    pub(super) fn project(&self, position: Position) -> Vector {
        // The short way round, also across the date line.
        let east = (position.longitude - self.origin.longitude + 540.0).rem_euclid(360.0) - 180.0;
        Vector {
            east: east * METRES_PER_DEGREE * self.origin.latitude.to_radians().cos(),
            north: (position.latitude - self.origin.latitude) * METRES_PER_DEGREE,
        }
    }
}
