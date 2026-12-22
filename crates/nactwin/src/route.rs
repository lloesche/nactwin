//! Driving the simulated car along a list of points, the way a calm driver would.
//!
//! A [`Route`] is planned once: its points, corners and all, become a line a car can drive
//! (`line`), and every place on it gets the speed that its bends allow and the one that the road's
//! limits allow, each with the braking ahead. A [`Follower`] then looks at the car's [`Pose`] ten
//! times a second and answers with the steering wheel's angle and a target speed. How closely it
//! keeps to the limits is up to its [`Mood`].
//!
//! All geometry happens in metres on a Mercator projection scaled at the route's start (`plane`),
//! keeping headings conformal over long routes.

mod follower;
mod gpx;
mod line;
mod mood;
pub mod online;
mod plane;
#[cfg(test)]
mod tests;

pub use follower::{Drive, Follower, Pose};
pub use mood::Mood;

use std::sync::{Arc, OnceLock};

use line::{Line, Waypoint};
use nac_broadcast::geo::Position;
use nac_gnss::fix::Fix;
use plane::Plane;

/// The bundled 70.5 km Hamburg Ring 2 / A 1 / A 7 / Elbtunnel / Elbchaussee loop.
const HAMBURG_LOOP_GPX: &str = include_str!("../assets/routes/hamburg-ring-2.gpx");

/// A waypoint used to build a [`Route`] from any source (GPX or online routing).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoutePoint {
    pub position: Position,
    /// Speed limit from here on (m/s), `Some(f64::INFINITY)` for no limit, `None` to keep prior.
    pub limit_mps: Option<f64>,
    /// Tunnel transition (`Some(true)` entering, `Some(false)` leaving), `None` to keep prior.
    pub tunnel: Option<bool>,
}

/// Why a GPX file is no route.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("not a GPX file")]
    Xml(#[from] roxmltree::Error),
    #[error("track point {0} has no valid position")]
    InvalidPoint(usize),
    #[error("the speed limit at track point {0} is neither whole km/h above 0 nor \"none\"")]
    InvalidLimit(usize),
    #[error("the tunnel flag at track point {0} is neither \"yes\" nor \"no\"")]
    InvalidTunnel(usize),
    #[error("the track has no length")]
    NoLength,
}

/// A route, ready to be driven. One that ends where it starts is a loop, driven lap after lap.
#[derive(Clone, Debug)]
pub struct Route {
    plane: Plane,
    line: Line,
    start: Position,
}

impl Route {
    /// The bundled 70.5 km Hamburg Ring 2 / A 1 / A 7 / Elbtunnel / Elbchaussee loop (parsed and
    /// planned once per process).
    pub fn hamburg_loop() -> Arc<Self> {
        static LOOP: OnceLock<Arc<Route>> = OnceLock::new();
        Arc::clone(LOOP.get_or_init(|| {
            Arc::new(
                Self::from_gpx(HAMBURG_LOOP_GPX).expect("bundled Hamburg loop GPX must be valid"),
            )
        }))
    }

    /// Reads the track points of a GPX document and the speed limits / tunnel spans our extensions
    /// give them; waypoints and planned routes are ignored.
    ///
    /// All tracks and their segments are joined into one route, in the document's order. Where
    /// there is a gap between two of them, the car drives straight across it.
    pub fn from_gpx(gpx: &str) -> Result<Self, RouteError> {
        let points = gpx::track_points(gpx)?;
        Self::from_points(&points)
    }

    /// Builds a route from an ordered sequence of geographic waypoints (e.g. from OSRM or GPX).
    pub fn from_points(points: &[RoutePoint]) -> Result<Self, RouteError> {
        let start = points.first().ok_or(RouteError::NoLength)?.position;
        let plane = Plane::at(start);
        let waypoints: Vec<_> = points
            .iter()
            .map(|point| Waypoint {
                point: plane.project(point.position),
                limit: point.limit_mps,
                tunnel: point.tunnel,
            })
            .collect();
        let line = Line::through(&waypoints).ok_or(RouteError::NoLength)?;
        Ok(Self { plane, line, start })
    }

    /// Parked fix at the start of the route, aligned with its initial heading.
    pub fn start_fix(&self) -> Fix {
        let course = self
            .line
            .samples()
            .first()
            .map_or(0.0, |sample| sample.heading.to_degrees().rem_euclid(360.0));
        Fix {
            latitude: self.start.latitude,
            longitude: self.start.longitude,
            altitude: 0.0,
            speed: 0.0,
            course,
        }
    }

    /// Whether `position` lies on a tunnel stretch of this route (within 25 m of a tunnel sample).
    pub fn in_tunnel(&self, position: Position) -> bool {
        const MAX_TUNNEL_OFFSET_SQ: f64 = 25.0 * 25.0;
        let car = self.plane.project(position);
        self.line
            .samples()
            .iter()
            .map(|sample| {
                let d = sample.point - car;
                (sample.in_tunnel, d.east * d.east + d.north * d.north)
            })
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .is_some_and(|(in_tunnel, d2)| in_tunnel && d2 <= MAX_TUNNEL_OFFSET_SQ)
    }
}
