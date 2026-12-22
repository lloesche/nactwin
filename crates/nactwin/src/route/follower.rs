//! The driver: from where the car is to what its hands and feet do.

use std::f64::consts::FRAC_PI_2;
use std::sync::Arc;

use nac_broadcast::geo::Position;

use super::Route;
use super::line::{Line, Sample, bend_speed, stopping_speed, tightest_bend};
use super::plane::{Vector, wrap_angle};
use crate::bsi::{DRIVING_TICK, STEERING_RATIO, WHEELBASE_M};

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
/// A car this close to the destination (m) has as good as arrived. Farther away it can always
/// get this close without reversing; its turning circle has a radius of 4.1 m.
const ARRIVAL_DISTANCE: f64 = 4.5;
/// Where the route passes the car several times, places this much farther than the nearest
/// (m) count as just as near.
const SAME_PLACE: f64 = 5.0;

/// Where the car is and how it moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub position: Position,
    /// Degrees clockwise from north.
    pub heading_deg: f64,
    pub speed_mps: f64,
}

/// What the driver does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drive {
    /// Angle of the steering wheel, positive to the left.
    pub steering_deg: i16,
    /// The speed to aim for.
    pub speed_kmh: f32,
    /// Whether the car's current place on the route is inside a tunnel.
    pub in_tunnel: bool,
}

/// How far along the line the follower has progressed.
#[derive(Clone, Copy, Debug)]
enum Progress {
    /// Picking the nearest passage on start (`0`) or after [`Follower::take_over`]: among equally
    /// near passages in the car's direction, prefer the first at or after this sample.
    Reacquire(usize),
    /// Actively following along the line from this sample.
    At(usize),
}

/// Drives a car along a [`Route`], from the place nearest to it. Off the route, it returns to
/// it in a forward curve, and where the route turns back on itself, it turns round the same way.
/// At the end of a route that is no loop, it stops and stays.
#[derive(Clone, Debug)]
pub struct Follower {
    route: Arc<Route>,
    /// The sample of the line the car has come to. It only moves on along the line, so the car
    /// isn't misled where the route meets itself.
    progress: Progress,
    steering_deg: f64,
}

impl Follower {
    pub fn new(route: Arc<Route>) -> Self {
        Self { route, progress: Progress::Reacquire(0), steering_deg: 0.0 }
    }

    /// Takes over steering from the wheel's present angle and re-acquires the nearest
    /// forward-matching sample on the route, preferring passages at or after the previous
    /// progress so streets used twice don't send the car back.
    pub fn take_over(&mut self, steering_deg: f64) {
        let from = match self.progress {
            Progress::Reacquire(from) | Progress::At(from) => from,
        };
        self.progress = Progress::Reacquire(from);
        self.steering_deg = steering_deg;
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    /// What to do for the next [`DRIVING_TICK`]. `keep` turns a speed limit into the speed the
    /// driver takes it for (both m/s); bends and the destination slow the car down regardless.
    ///
    /// Must be called once per `DRIVING_TICK` of simulated time: the follower expects the car to
    /// have moved on by one tick since the last call, and turns the steering wheel by at most one
    /// tick's step. If more time has passed, the caller splits it into ticks and moves the car
    /// after each.
    pub fn drive(&mut self, pose: &Pose, keep: impl Fn(f64) -> f64) -> Drive {
        let Pose { position, heading_deg, speed_mps } = *pose;
        let car = self.route.plane.project(position);
        let heading = heading_deg.to_radians();
        let line = &self.route.line;

        let progress = match self.progress {
            Progress::At(progress) => advance(line, progress, car, speed_mps),
            Progress::Reacquire(from) => nearest_place(line, car, heading, from),
        };
        self.progress = Progress::At(progress);

        let course = course_to_end(line, progress, car, speed_mps, &keep)
            .unwrap_or_else(|| course_along(line, progress, car, speed_mps, &keep));
        let curvature = steer(&course, heading, speed_mps);
        self.steering_deg += (steering_for(curvature) - self.steering_deg)
            .clamp(-MAX_STEERING_STEP_DEG, MAX_STEERING_STEP_DEG);

        let speed = course.speed.min(bend_speed(curvature));
        let sample = &line.samples()[progress];
        Drive {
            steering_deg: self.steering_deg.round() as i16,
            speed_kmh: (speed * 3.6) as f32,
            in_tunnel: sample.in_tunnel,
        }
    }
}

/// Where to begin: the place nearest to the car. If the route comes by there several times,
/// among equally near passages in the car's direction take the first at or after `from` (or the
/// first overall), falling back to the first passage.
fn nearest_place(line: &Line, car: Vector, heading: f64, from: usize) -> usize {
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
    passages
        .iter()
        .find(|index| **index >= from && same_way(index))
        .or_else(|| passages.iter().find(same_way))
        .or(passages.first())
        .copied()
        .unwrap_or(0)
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
    let nearest = line.index_after(progress, steps);
    // Where the route turns back, the last place before the turn stays the nearest one while the
    // car rolls on. Once the car has passed it, the way back begins.
    let here = &line.samples()[nearest];
    let has_passed = Vector::towards(here.heading).dot(car - here.point) > line.spacing();
    line.index_after(nearest, usize::from(has_passed))
}

/// Where the car should be heading now, and how fast it may go.
struct Course {
    /// Radians, clockwise from north.
    heading: f64,
    /// The curvature (1/m, positive to the left) that keeps the car on this course.
    curvature: f64,
    /// m/s.
    speed: f64,
}

/// The course along the line, and back to it if the car is beside it.
fn course_along(
    line: &Line,
    progress: usize,
    car: Vector,
    speed: f64,
    keep: impl Fn(f64) -> f64,
) -> Course {
    let here = &line.samples()[progress];
    let offset_to_left = Vector::towards(here.heading).cross(car - here.point);
    // The car drives this curve until the next call: take the bend from the middle of the way.
    let middle = (0.5 * speed * DRIVING_TICK.as_secs_f64() / line.spacing()).round() as usize;
    let highest = if offset_to_left.abs() > JOINING_DISTANCE { JOINING_SPEED } else { f64::MAX };
    Course {
        heading: here.heading + (offset_to_left / return_distance(speed)).atan(),
        curvature: line.samples()[line.index_after(progress, middle)].curvature,
        speed: line
            .ahead(progress, (speed * SPEED_LAG_SECS).max(STOPPING_DISTANCE))
            .map(|sample| sample.speed.min(keep(sample.limit)))
            .fold(highest, f64::min),
    }
}

/// The course straight to the line's end, for a car that isn't there although its place on the
/// line is: it came from the side or from beyond.
fn course_to_end(
    line: &Line,
    progress: usize,
    car: Vector,
    speed: f64,
    keep: impl Fn(f64) -> f64,
) -> Option<Course> {
    let (end, way_left) = line.end_from(progress)?;
    let way = end - car;
    let missing = way_left < ARRIVAL_DISTANCE && way.length() > ARRIVAL_DISTANCE;
    let braking_distance = way.length() - 0.5 * ARRIVAL_DISTANCE - speed * SPEED_LAG_SECS;
    missing.then(|| Course {
        heading: way.heading(),
        curvature: 0.0,
        speed: stopping_speed(braking_distance)
            .min(JOINING_SPEED)
            .min(keep(line.samples()[progress].limit)),
    })
}

/// How far ahead (m) the car is back on its course.
fn return_distance(speed: f64) -> f64 {
    (speed * RETURN_SECS).max(MIN_RETURN)
}

/// The curvature (1/m, positive to the left) that brings the car to its course and keeps it
/// there.
fn steer(course: &Course, heading: f64, speed: f64) -> f64 {
    // This gain and the return distance make the return as quick as it can be without
    // swinging over the line.
    let correction = -wrap_angle(course.heading - heading) * 4.0 / return_distance(speed);
    let limit = tightest_bend().min(MAX_LATERAL / (speed * speed));
    (course.curvature + correction).clamp(-limit, limit)
}

/// The steering wheel's angle (degrees) that makes the car drive `curvature`.
fn steering_for(curvature: f64) -> f64 {
    (curvature * WHEELBASE_M).atan().to_degrees() * STEERING_RATIO
}
