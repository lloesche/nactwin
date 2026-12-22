//! The line the car drives: the route's points, rounded into bends a car can take, with the
//! speed each place allows.
//!
//! The points alone are no such line. The car can't turn on the spot at a corner, and on a fast
//! bend it would jerk at every point. Averaging the line over a stretch around each place solves
//! both; the longer the stretch, the smoother the bend and the farther it cuts the corner. So
//! each place gets the longest stretch that stays close to the points: some metres at a street
//! corner, a hundred on a motorway.
//!
//! Where the route turns back on itself, the line does so too, on the spot: no line close to the
//! points would do. The driver turns the car round there, in as tight a bend as it can.

use std::ops::{Add, Mul, Sub};

use super::plane::{Vector, wrap_angle};
use crate::bsi::{MAX_STEERING_DEG, STEERING_RATIO, WHEELBASE_M};

/// Distance between the line's samples (m), roughly: they divide its length evenly.
const SPACING: f64 = 1.0;
/// A route whose ends are this close (m) is a loop.
const LOOP_GAP: f64 = 1.0;

/// The reaches (m) to choose from when rounding, longest first. The shortest is for street
/// corners: the car can just steer it, and it cuts a right angle by less than 3 m.
const REACHES: [f64; 7] = [48.0, 34.0, 24.0, 17.0, 12.0, 8.5, 6.0];
/// How far a reach longer than the shortest may move the line off the points (m).
const ROUNDING_TOLERANCE: f64 = 1.5;
/// How fast the reach may change along the line (m per m), and the reach over which this change
/// itself is averaged (m): an abrupt change would put a kink into the line.
const REACH_SLOPE: f64 = 0.15;
const REACH_BLENDING: f64 = 12.0;

/// Sideways acceleration the speeds are planned for (m/s²).
const COMFORTABLE_LATERAL: f64 = 2.5;
/// Braking the speeds are planned for (m/s²).
const COMFORTABLE_BRAKING: f64 = 1.5;

/// The car keeps to a speed limit until this far after it ends (m): rounding shifts places
/// along the line by up to 3 m, and the car isn't quite where its sample is.
const LIMIT_MARGIN: f64 = 5.0;
/// It does so from this far before the limit begins (m). When the braking is over, the car is
/// still a little too fast for 0.3 s, which is 17 m at 200 km/h.
const LIMIT_LEAD: f64 = 25.0;

/// The curvature (1/m) the car drives with the steering wheel turned as far as it goes.
pub(super) fn tightest_bend() -> f64 {
    (f64::from(MAX_STEERING_DEG) / STEERING_RATIO).to_radians().tan() / WHEELBASE_M
}

/// The highest comfortable speed (m/s) in a bend, taken as tight as the car can.
pub(super) fn bend_speed(curvature: f64) -> f64 {
    (COMFORTABLE_LATERAL / curvature.abs().min(tightest_bend())).sqrt()
}

/// The highest speed (m/s) from which the car comfortably stops within `distance` metres.
pub(super) fn stopping_speed(distance: f64) -> f64 {
    (2.0 * COMFORTABLE_BRAKING * distance.max(0.0)).sqrt()
}

/// One of the points a line is made from.
#[derive(Clone, Copy, Debug)]
pub(super) struct Waypoint {
    pub(super) point: Vector,
    /// The speed limit from here on (m/s), infinite for none; `None` if it stays as it was.
    pub(super) limit: Option<f64>,
    /// Whether a tunnel starts (`Some(true)`) or ends (`Some(false)`) here; `None` keeps state.
    pub(super) tunnel: Option<bool>,
}

/// One place on the line.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sample {
    pub(super) point: Vector,
    /// Radians, clockwise from north.
    pub(super) heading: f64,
    /// Of the bend, 1/m; positive to the left. Never tighter than the car can drive.
    pub(super) curvature: f64,
    /// The highest speed (m/s) within the speed limits here and ahead, infinite for none.
    pub(super) limit: f64,
    /// The highest speed (m/s) that is comfortable here and ahead, whatever the limits.
    pub(super) speed: f64,
    /// Whether this sample is inside a tunnel (no GNSS sky view).
    pub(super) in_tunnel: bool,
}

/// The line as evenly spaced samples. Places on it are given in metres from its start.
#[derive(Clone, Debug)]
pub(super) struct Line {
    samples: Vec<Sample>,
    spacing: f64,
    is_loop: bool,
}

impl Line {
    /// The line along `waypoints`, or `None` if they have no length.
    pub(super) fn through(waypoints: &[Waypoint]) -> Option<Self> {
        let is_loop = (waypoints.last()?.point - waypoints.first()?.point).length() < LOOP_GAP;
        let track = Track::sampled(&corners(waypoints, is_loop), is_loop)?;
        let track = Track::sampled(&track.rounded().outline(), is_loop)?;
        Some(Self { samples: plan(&track), spacing: track.spacing, is_loop })
    }

    pub(super) fn samples(&self) -> &[Sample] {
        &self.samples
    }

    pub(super) fn spacing(&self) -> f64 {
        self.spacing
    }

    /// Where the line ends, unless it is a loop, and how far that is along it from `index`.
    pub(super) fn end_from(&self, index: usize) -> Option<(Vector, f64)> {
        let end = self.samples.last().filter(|_| !self.is_loop)?;
        Some((end.point, (self.samples.len() - 1 - index) as f64 * self.spacing))
    }

    /// The index `steps` samples on from `index`: around a loop, else at most the last one.
    pub(super) fn index_after(&self, index: usize, steps: usize) -> usize {
        neighbour(self.samples.len(), self.is_loop, index, steps as isize)
    }

    /// The samples from `index` on that cover the next `distance` metres, at least one.
    pub(super) fn ahead(&self, index: usize, distance: f64) -> impl Iterator<Item = &Sample> {
        let steps = (distance / self.spacing).ceil() as usize;
        (0..=steps).map(move |step| &self.samples[self.index_after(index, step)])
    }
}

/// The index `steps` away from `index` among `len`: around a loop, else stopping at the ends.
fn neighbour(len: usize, is_loop: bool, index: usize, steps: isize) -> usize {
    let target = index as isize + steps;
    if is_loop {
        target.rem_euclid(len as isize) as usize
    } else {
        target.clamp(0, len as isize - 1) as usize
    }
}

/// A point where a line may change its direction, speed limit, or tunnel state.
#[derive(Clone, Copy)]
struct Corner {
    point: Vector,
    /// The speed limit from here to the next corner (m/s).
    limit: f64,
    /// Whether the stretch from here to the next corner is inside a tunnel.
    in_tunnel: bool,
}

/// The waypoints, each with the limit and tunnel state that hold there. Around a loop, the last
/// values hold on across the start.
fn corners(waypoints: &[Waypoint], is_loop: bool) -> Vec<Corner> {
    let last_limit = waypoints.iter().rev().find_map(|waypoint| waypoint.limit);
    let last_tunnel = waypoints.iter().rev().find_map(|waypoint| waypoint.tunnel);
    let mut limit = last_limit.filter(|_| is_loop).unwrap_or(f64::INFINITY);
    let mut in_tunnel = last_tunnel.filter(|_| is_loop).unwrap_or(false);
    waypoints
        .iter()
        .map(|waypoint| {
            limit = waypoint.limit.unwrap_or(limit);
            in_tunnel = waypoint.tunnel.unwrap_or(in_tunnel);
            Corner { point: waypoint.point, limit, in_tunnel }
        })
        .collect()
}

/// Evenly spaced points along a line. A loop's first point is not repeated at its end.
struct Track {
    points: Vec<Vector>,
    /// The speed limit at each point (m/s).
    limits: Vec<f64>,
    /// Whether each point is inside a tunnel.
    tunnels: Vec<bool>,
    spacing: f64,
    is_loop: bool,
}

impl Track {
    /// Samples the line that connects `corners`; `None` if it has no length.
    fn sampled(corners: &[Corner], is_loop: bool) -> Option<Self> {
        let way = |leg: &[Corner]| leg[1].point - leg[0].point;
        let length: f64 = corners.windows(2).map(|leg| way(leg).length()).sum();
        if length < SPACING {
            return None;
        }
        let steps = (length / SPACING).round();
        let spacing = length / steps;
        let mut points = Vec::with_capacity(steps as usize + 1);
        let mut limits = Vec::with_capacity(steps as usize + 1);
        let mut tunnels = Vec::with_capacity(steps as usize + 1);
        let mut leg_start = 0.0;
        for leg in corners.windows(2) {
            let way = way(leg);
            let leg_end = leg_start + way.length();
            while points.len() as f64 * spacing < leg_end {
                let along = points.len() as f64 * spacing - leg_start;
                points.push(leg[0].point + way * (along / way.length()));
                limits.push(leg[0].limit);
                tunnels.push(leg[0].in_tunnel);
            }
            leg_start = leg_end;
        }
        // Rounding decides whether the very end was still sampled.
        points.truncate(steps as usize);
        limits.truncate(steps as usize);
        tunnels.truncate(steps as usize);
        if !is_loop {
            let end = corners.last()?;
            points.push(end.point);
            limits.push(end.limit);
            tunnels.push(end.in_tunnel);
        }
        Some(Self { points, limits, tunnels, spacing, is_loop })
    }

    /// The corners of the whole line, a loop's first one also at its end.
    fn outline(&self) -> Vec<Corner> {
        let corners = self.points.iter().zip(&self.limits).zip(&self.tunnels);
        let closing = corners.clone().take(usize::from(self.is_loop));
        corners
            .chain(closing)
            .map(|((&point, &limit), &in_tunnel)| Corner { point, limit, in_tunnel })
            .collect()
    }

    /// The speed limit the car keeps to at `index`: the lowest one from a little before there to
    /// some way ahead.
    fn limit_around(&self, index: usize) -> f64 {
        let steps = |distance: f64| (distance / self.spacing).ceil() as isize;
        (-steps(LIMIT_MARGIN)..=steps(LIMIT_LEAD))
            .map(|steps| self.limits[self.neighbour(index, steps)])
            .fold(f64::INFINITY, f64::min)
    }

    fn neighbour(&self, index: usize, steps: isize) -> usize {
        neighbour(self.points.len(), self.is_loop, index, steps)
    }

    /// The line with its corners rounded, see the module's description.
    fn rounded(self) -> Self {
        let mut reaches = vec![REACHES[REACHES.len() - 1]; self.points.len()];
        for reach in REACHES.into_iter().rev().skip(1) {
            let candidate = self.averaged(&self.points, &vec![reach; self.points.len()]);
            for ((chosen, point), moved) in reaches.iter_mut().zip(&self.points).zip(&candidate) {
                if (*moved - *point).length() < ROUNDING_TOLERANCE {
                    *chosen = reach;
                }
            }
        }
        self.limit_slope(&mut reaches, REACH_SLOPE * self.spacing);
        let reaches = self.averaged(&reaches, &vec![REACH_BLENDING; self.points.len()]);
        Self { points: self.averaged(&self.points, &reaches), ..self }
    }

    /// Every point's value averaged with those around it, three times over: weights in the
    /// shape of a bell whose standard deviation is the point's reach. The ends of an open line
    /// keep their values.
    fn averaged<T: Summable>(&self, values: &[T], reaches: &[f64]) -> Vec<T> {
        let mut values = values.to_vec();
        for _ in 0..3 {
            let sums = RunningSum::of(&values, self.is_loop);
            values = reaches
                .iter()
                .enumerate()
                .map(|(index, reach)| sums.mean_around(index, reach / self.spacing))
                .collect();
        }
        values
    }

    /// Lowers `values` until neighbours differ by at most `step`.
    fn limit_slope(&self, values: &mut [f64], step: f64) {
        // Around a loop the second pass carries the limits across its start.
        for index in (0..values.len()).chain(0..values.len()) {
            values[index] = values[index].min(values[self.neighbour(index, -1)] + step);
        }
        for index in (0..values.len()).chain(0..values.len()).rev() {
            values[index] = values[index].min(values[self.neighbour(index, 1)] + step);
        }
    }
}

/// What averages can be taken of.
trait Summable:
    Copy + Default + Add<Output = Self> + Sub<Output = Self> + Mul<f64, Output = Self>
{
}

impl Summable for f64 {}
impl Summable for Vector {}

/// Sums of the values at a line's points up to any place, for averages over any stretch in
/// constant time. Places are counted in samples.
struct RunningSum<T> {
    /// The sum of all values before each one, and of all.
    sums: Vec<T>,
    is_loop: bool,
}

impl<T: Summable> RunningSum<T> {
    fn of(values: &[T], is_loop: bool) -> Self {
        let mut sums = Vec::with_capacity(values.len() + 1);
        let mut sum = T::default();
        sums.push(sum);
        for &value in values {
            sum = sum + value;
            sums.push(sum);
        }
        Self { sums, is_loop }
    }

    /// The mean of the values at most `reach` from the one at `index`; at the ends of an open
    /// line, of a stretch as short as the shorter side.
    fn mean_around(&self, index: usize, reach: f64) -> T {
        let count = self.sums.len() - 1;
        // Each value stands for the stretch from its index to the next: its middle is the centre.
        let centre = index as f64 + 0.5;
        let reach = if self.is_loop {
            reach.min(count as f64 / 2.0)
        } else {
            reach.min(index as f64).min((count - 1 - index) as f64) + 0.5
        };
        (self.up_to(centre + reach) - self.up_to(centre - reach)) * (0.5 / reach)
    }

    fn up_to(&self, place: f64) -> T {
        let count = self.sums.len() - 1;
        let laps = (place / count as f64).floor();
        let place = place - laps * count as f64;
        let index = (place as usize).min(count - 1);
        let part = (self.sums[index + 1] - self.sums[index]) * (place - index as f64);
        self.sums[count] * laps + self.sums[index] + part
    }
}

/// The line's heading at every point.
fn headings(track: &Track) -> Vec<f64> {
    let way = |index| {
        let (from, to) = (track.neighbour(index, -1), track.neighbour(index, 1));
        track.points[to] - track.points[from]
    };
    let mut headings: Vec<f64> =
        (0..track.points.len()).map(|index| way(index).heading()).collect();
    // Where the line turns back, the points around the turn all but coincide and their way has
    // no direction. The line already goes the new way there.
    for index in (0..headings.len()).rev() {
        if way(index).length() < 0.5 * track.spacing {
            headings[index] = headings[track.neighbour(index, 1)];
        }
    }
    headings
}

/// Gives every point its heading, bend and speed.
fn plan(track: &Track) -> Vec<Sample> {
    let headings = headings(track);
    let curvature = |index| {
        let (from, to) = (track.neighbour(index, -1), track.neighbour(index, 1));
        -wrap_angle(headings[to] - headings[from]) / (2.0 * track.spacing)
    };
    let mut samples: Vec<Sample> = (0..track.points.len())
        .map(|index| {
            let curvature = curvature(index);
            Sample {
                point: track.points[index],
                heading: headings[index],
                // Where the line turns back, its heading alone tells the driver what to do.
                curvature: if curvature.abs() > tightest_bend() { 0.0 } else { curvature },
                limit: track.limit_around(index),
                speed: bend_speed(curvature),
                in_tunnel: track.tunnels[index],
            }
        })
        .collect();
    if !track.is_loop
        && let Some(end) = samples.last_mut()
    {
        end.speed = 0.0;
    }
    // Brake in time for what comes; around a loop, also for what comes after its start.
    for index in (0..samples.len()).chain(0..samples.len()).rev() {
        let next = samples[track.neighbour(index, 1)];
        let braking = |to: f64| (to * to + 2.0 * COMFORTABLE_BRAKING * track.spacing).sqrt();
        if index + 1 < samples.len() || track.is_loop {
            samples[index].speed = samples[index].speed.min(braking(next.speed));
            samples[index].limit = samples[index].limit.min(braking(next.limit));
        }
    }
    samples
}
