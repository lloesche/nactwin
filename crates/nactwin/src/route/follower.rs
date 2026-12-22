//! The driver: from where the car is to what its hands and feet do.

use std::f64::consts::FRAC_PI_2;

use super::Route;
use super::line::{COMFORTABLE_LATERAL, Line, Sample};
use super::plane::{Position, Vector, wrap_angle};
use crate::bsi::{DRIVING_TICK, MAX_STEERING_DEG, STEERING_RATIO, WHEELBASE_M};

/// Sideways acceleration steering never asks for more than (m/s²): what bends are planned
/// with, and some to correct.
const MAX_LATERAL: f64 = 3.0;
/// The most the steering wheel turns from one call to the next (degrees).
const MAX_STEERING_STEP_DEG: f64 = 45.0;
/// How far ahead the car returns to the line: this many seconds, but at least these metres.
const RETURN_SECS: f64 = 1.8;
const MIN_RETURN: f64 = 8.0;
/// The car reaches a new target speed about this much later (s).
const SPEED_LAG_SECS: f64 = 0.5;
/// This close to the end (m) the car stops for good instead of creeping on.
const STOPPING_DISTANCE: f64 = 1.0;
/// Farther from the line than this (m), the car goes no faster than `JOINING_SPEED` (m/s).
const JOINING_DISTANCE: f64 = 5.0;
const JOINING_SPEED: f64 = 6.0;
/// Where the route passes the car several times, places this much farther than the nearest
/// (m) count as just as near.
const SAME_PLACE: f64 = 5.0;

/// Where the car is and how it moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub latitude: f64,
    pub longitude: f64,
    /// Degrees clockwise from north.
    pub heading_deg: f64,
    pub speed_mps: f64,
}

/// What the driver does, in the units of [`DrivingCommand`](crate::bsi::DrivingCommand).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drive {
    /// Angle of the steering wheel, positive to the left.
    pub steering_deg: i16,
    pub speed_kmh: u16,
}

/// Drives a car along a [`Route`], from the place nearest to it. Off the route, it returns to
/// it in a forward curve. At the end of a route that is no loop, it stops and stays; a car that
/// starts beside the end counts as arrived and doesn't move.
#[derive(Clone, Debug)]
pub struct Follower {
    route: Route,
    /// The sample of the line the car has come to; unknown before the first call. It only
    /// moves on along the line, so the car isn't misled where the route meets itself.
    progress: Option<usize>,
    steering_deg: f64,
}

impl Follower {
    pub fn new(route: Route) -> Self {
        Self { route, progress: None, steering_deg: 0.0 }
    }

    /// What to do for the next [`DRIVING_TICK`], at no more than `limit_kmh`.
    pub fn drive(&mut self, pose: &Pose, limit_kmh: u16) -> Drive {
        let Pose { latitude, longitude, heading_deg, speed_mps } = *pose;
        let car = self.route.plane.project(Position { latitude, longitude });
        let heading = heading_deg.to_radians();
        let line = &self.route.line;

        let progress = match self.progress {
            Some(progress) => advance(line, progress, car, speed_mps),
            None => nearest_place(line, car, heading),
        };
        self.progress = Some(progress);

        let offset = offset_from(&line.samples()[progress], car);
        let curvature = steer(line, progress, offset, heading, speed_mps);
        self.steering_deg += (steering_for(curvature) - self.steering_deg)
            .clamp(-MAX_STEERING_STEP_DEG, MAX_STEERING_STEP_DEG);

        let mut speed = line
            .ahead(progress, (speed_mps * SPEED_LAG_SECS).max(STOPPING_DISTANCE))
            .map(|sample| sample.speed)
            .fold((COMFORTABLE_LATERAL / curvature.abs()).sqrt(), f64::min);
        if offset.abs() > JOINING_DISTANCE {
            speed = speed.min(JOINING_SPEED);
        }
        Drive {
            steering_deg: self.steering_deg.round() as i16,
            // The cast takes an unlimited speed to the largest number.
            speed_kmh: ((speed * 3.6) as u16).min(limit_kmh),
        }
    }
}

/// How far `car` is to the left of the line at `sample` (m).
fn offset_from(sample: &Sample, car: Vector) -> f64 {
    Vector::towards(sample.heading).cross(car - sample.point)
}

/// Where to begin: the place nearest to the car. If the route comes by there several times,
/// the first time it goes the car's way, or else the first.
fn nearest_place(line: &Line, car: Vector, heading: f64) -> usize {
    let distances: Vec<f64> =
        line.samples().iter().map(|sample| (sample.point - car).length()).collect();
    let nearest = distances.iter().copied().fold(f64::INFINITY, f64::min);
    // Each passage is a run of samples that are near enough; its place is the nearest of them.
    let near = |index: &usize| distances[*index] <= nearest + SAME_PLACE;
    let indices: Vec<usize> = (0..distances.len()).filter(near).collect();
    let passages: Vec<usize> = indices
        .chunk_by(|a, b| a + 1 == *b)
        .filter_map(|run| {
            run.iter().copied().min_by(|&a, &b| distances[a].total_cmp(&distances[b]))
        })
        .collect();
    let same_way =
        |index: &&usize| wrap_angle(line.samples()[**index].heading - heading).abs() < FRAC_PI_2;
    passages.iter().find(same_way).or(passages.first()).copied().unwrap_or(0)
}

/// The place nearest to the car on the stretch it can have come along since the last call.
fn advance(line: &Line, progress: usize, car: Vector, speed: f64) -> usize {
    let reach = 2.0 * speed * DRIVING_TICK.as_secs_f64() + line.spacing();
    let distance = |sample: &Sample| (sample.point - car).length();
    let steps = line
        .ahead(progress, reach)
        .enumerate()
        .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
        .map_or(0, |(steps, _)| steps);
    line.index_after(progress, steps)
}

/// The curvature (1/m, positive to the left) to drive now: the line's own, and what turns the
/// car to a heading that brings it back to the line.
fn steer(line: &Line, progress: usize, offset: f64, heading: f64, speed: f64) -> f64 {
    let return_distance = (speed * RETURN_SECS).max(MIN_RETURN);
    let here = &line.samples()[progress];
    let wanted_heading = here.heading + (offset / return_distance).atan();
    // This gain and the return distance make the return as quick as it can be without
    // swinging over the line.
    let correction = -wrap_angle(wanted_heading - heading) * 4.0 / return_distance;
    // The car drives this curve until the next call: take the bend from the middle of the way.
    let middle = (0.5 * speed * DRIVING_TICK.as_secs_f64() / line.spacing()).round() as usize;
    let bend = line.samples()[line.index_after(progress, middle)].curvature;
    let limit = MAX_LATERAL / (speed * speed);
    (bend + correction).clamp(-limit, limit)
}

/// The steering wheel's angle (degrees) that makes the car drive `curvature`.
fn steering_for(curvature: f64) -> f64 {
    let limit = f64::from(MAX_STEERING_DEG);
    ((curvature * WHEELBASE_M).atan().to_degrees() * STEERING_RATIO).clamp(-limit, limit)
}
