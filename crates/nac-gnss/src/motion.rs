//! What the inertial sensors measure as the car moves along its fixes.
//!
//! The dead reckoning's gyroscope and accelerometer are mounted in the head unit at angles of
//! their own: the device tree gives each sensor's `orientation`, a matrix of signed unit rows
//! (`"0,+1,0;+1,0,0;0,0,-1"`) between the vehicle's axes and the sensor's. The vehicle's frame
//! is x forward, y left, z up; a turn to the left is a positive yaw rate.

use std::fmt;

use crate::fix::Fix;

/// Standard gravity, m/s².
const G: f64 = 9.806_65;
/// Below this speed the course is noise: the car doesn't turn.
const MIN_TURNING_SPEED: f64 = 0.5;
/// Shortest arrival gap accepted as a valid finite-difference step (50 ms = half of a 10 Hz tick).
/// Smaller gaps come from socket/virtio coalescing or immediate stop fixes and must not divide a
/// heading or speed step by a near-zero denominator.
const MIN_DT_SECS: f64 = 0.05;

/// A sensor's mounting: row `i` gives sensor axis `i` in vehicle axes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Orientation([[i8; 3]; 3]);

/// An orientation string that isn't three rows of three signed unit entries.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid sensor orientation {0:?}")]
pub struct InvalidOrientation(pub String);

impl Orientation {
    /// Parses the device tree's form, rows separated by `;`, entries by `,`.
    pub fn parse(text: &str) -> Result<Self, InvalidOrientation> {
        let invalid = || InvalidOrientation(text.to_owned());
        let rows: Vec<&str> = text.trim_end_matches('\0').split(';').collect();
        let [_, _, _] = rows[..] else { return Err(invalid()) };
        let mut matrix = [[0; 3]; 3];
        for (row, entries) in matrix.iter_mut().zip(rows) {
            let entries: Vec<&str> = entries.split(',').collect();
            let [_, _, _] = entries[..] else { return Err(invalid()) };
            for (entry, text) in row.iter_mut().zip(entries) {
                *entry = match text.trim() {
                    "0" => 0,
                    "1" | "+1" => 1,
                    "-1" => -1,
                    _ => return Err(invalid()),
                };
            }
        }
        Ok(Self(matrix))
    }

    /// `vehicle`, a vector in the vehicle's axes, in the sensor's.
    pub fn to_sensor(&self, vehicle: [f64; 3]) -> [f64; 3] {
        self.0.map(|row| row.iter().zip(vehicle).map(|(&m, v)| f64::from(m) * v).sum())
    }
}

impl fmt::Display for Orientation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rows: Vec<String> = self
            .0
            .iter()
            .map(|row| {
                row.iter()
                    .map(|&m| match m {
                        1 => "+1".to_owned(),
                        m => m.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect();
        f.write_str(&rows.join(";"))
    }
}

/// The car's rotation and acceleration, in the vehicle's frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inertia {
    /// Angular rate about x, y, z in degrees per second.
    pub rate: [f64; 3],
    /// Specific force along x, y, z in m/s² (at rest: 1 g up).
    pub acceleration: [f64; 3],
}

impl Inertia {
    pub const AT_REST: Inertia = Inertia { rate: [0.0; 3], acceleration: [0.0, 0.0, G] };

    /// The gyroscope's reading, in mdps on its axes.
    pub fn gyro_mdps(&self, mounting: &Orientation) -> [i32; 3] {
        mounting.to_sensor(self.rate).map(|rate| (rate * 1000.0).round() as i32)
    }

    /// The accelerometer's reading, in mg on its axes.
    pub fn accel_mg(&self, mounting: &Orientation) -> [i32; 3] {
        mounting.to_sensor(self.acceleration).map(|a| (a / G * 1000.0).round() as i32)
    }
}

/// Follows the fixes and derives the car's motion between them.
#[derive(Debug, Default)]
pub struct Motion {
    /// The last fix and its time in seconds.
    last: Option<(f64, Fix)>,
}

impl Motion {
    /// The fix at `seconds` (on any steady clock): the motion since the last one. At the
    /// first, the car is taken to be at rest.
    pub fn update(&mut self, seconds: f64, fix: &Fix) -> Inertia {
        let inertia = match self.last {
            Some((then, last)) if seconds - then >= MIN_DT_SECS => {
                let dt = seconds - then;
                let turned = (fix.course - last.course + 540.0) % 360.0 - 180.0;
                let yaw =
                    if fix.speed.min(last.speed) < MIN_TURNING_SPEED { 0.0 } else { -turned / dt };
                let forward = (fix.speed - last.speed) / dt;
                let lateral = fix.speed * yaw.to_radians();
                Inertia { rate: [0.0, 0.0, yaw], acceleration: [forward, lateral, G] }
            }
            _ => Inertia::AT_REST,
        };
        self.last = Some((seconds, *fix));
        inertia
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The unit's mountings (its device tree's `gyro` and `acc` nodes).
    const GYRO: &str = "0,+1,0;+1,0,0;0,0,-1";
    const ACCEL: &str = "+1,0,0;0,-1,0;0,0,-1";

    #[test]
    fn orientations_parse_and_map_vehicle_axes_to_the_sensor() {
        let gyro = Orientation::parse(GYRO).unwrap();
        assert_eq!(gyro.to_string(), GYRO);
        assert_eq!(gyro.to_sensor([1.0, 2.0, 3.0]), [2.0, 1.0, -3.0]);
        assert_eq!(Orientation::parse("+1,0,0;0,-1,0;0,0,-1\0").unwrap().to_string(), ACCEL);
        for invalid in ["", "1,0,0;0,1,0", "1,0;0,1,0;0,0,1", "2,0,0;0,1,0;0,0,1"] {
            assert!(Orientation::parse(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn at_rest_the_sensors_feel_gravity_only() {
        let accel = Orientation::parse(ACCEL).unwrap();
        let gyro = Orientation::parse(GYRO).unwrap();
        assert_eq!(Inertia::AT_REST.accel_mg(&accel), [0, 0, -1000]);
        assert_eq!(Inertia::AT_REST.gyro_mdps(&gyro), [0, 0, 0]);
        let mut motion = Motion::default();
        assert_eq!(motion.update(0.0, &Fix::PARKED), Inertia::AT_REST);
        assert_eq!(motion.update(1.0, &Fix::PARKED), Inertia::AT_REST);
    }

    #[test]
    fn turning_and_speeding_up_show_on_the_sensors() {
        let mut motion = Motion::default();
        let moving = Fix { speed: 10.0, course: 355.0, ..Fix::PARKED };
        motion.update(0.0, &moving);
        // A right turn across north, 10 degrees in 2 s, speeding up by 2 m/s.
        let inertia = motion.update(2.0, &Fix { speed: 12.0, course: 5.0, ..moving });
        assert_eq!(inertia.rate, [0.0, 0.0, -5.0]);
        assert_eq!(inertia.acceleration[0], 1.0);
        assert!((inertia.acceleration[1] - 12.0 * (-5.0f64).to_radians()).abs() < 1e-9);
        let gyro = Orientation::parse(GYRO).unwrap();
        assert_eq!(inertia.gyro_mdps(&gyro), [0, 0, 5000]);
        // Standing, the course turning means nothing.
        let mut standing = Motion::default();
        standing.update(0.0, &Fix::PARKED);
        assert_eq!(standing.update(1.0, &Fix { course: 90.0, ..Fix::PARKED }).rate, [0.0; 3]);

        // Off-grid arrival times divide by the actual fix Δt, and a repeated timestamp rests.
        let mut off_grid = Motion::default();
        let a = Fix { speed: 20.0, course: 10.0, ..Fix::PARKED };
        let b = Fix { speed: 18.0, course: 13.0, ..Fix::PARKED };
        assert_eq!(off_grid.update(0.9, &a), Inertia::AT_REST);
        let turn = off_grid.update(1.1, &b);
        assert!(
            (turn.rate[2] - -15.0).abs() < 1e-9,
            "3° right over 0.2 s = -15°/s: {:?}",
            turn.rate
        );
        assert!(
            (turn.acceleration[0] - -10.0).abs() < 1e-9,
            "-2 m/s over 0.2 s = -10 m/s²: {:?}",
            turn.acceleration
        );
        assert_eq!(off_grid.update(1.1, &b), Inertia::AT_REST, "unchanged fix timestamp rests");
        // Coalesced sub-50 ms arrival bursts never divide by a near-zero dt.
        assert_eq!(
            off_grid.update(1.103, &Fix { speed: 0.0, course: 90.0, ..b }),
            Inertia::AT_REST,
            "3 ms burst arrival must not spike IMU"
        );
    }
}
