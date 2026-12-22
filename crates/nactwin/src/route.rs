//! Driving the simulated car along a list of points, the way a calm driver would.
//!
//! A [`Route`] is planned once: its points, corners and all, become a line a car can drive
//! (`line`), and every place on it gets the speed that its bends, the road's speed limit and the
//! braking ahead allow. A [`Follower`] then looks at the car's [`Pose`] ten times a second and answers
//! with the steering wheel's angle and a target speed.
//!
//! All geometry happens in metres on a plane that touches the Earth at the route's first point
//! (`plane`). Away from there it distorts east-west distances: at Hamburg's latitude by a good
//! 2 % 100 km farther north or south, and more beyond. The route and the car on it are distorted
//! alike, so the car still keeps to the line; bends and speeds are misjudged by about as much.

mod follower;
mod gpx;
mod line;
mod plane;
#[cfg(test)]
mod tests;

pub use follower::{Drive, Follower, Pose};

use line::{Line, Waypoint};
use plane::Plane;

/// Why a GPX file is no route.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("not a GPX file")]
    Xml(#[from] roxmltree::Error),
    #[error("track point {0} has no valid position")]
    InvalidPoint(usize),
    #[error("the speed limit at track point {0} is neither whole km/h above 0 nor \"none\"")]
    InvalidLimit(usize),
    #[error("the track has no length")]
    NoLength,
}

/// A route, ready to be driven. One that ends where it starts is a loop, driven lap after lap.
#[derive(Clone, Debug)]
pub struct Route {
    plane: Plane,
    line: Line,
}

impl Route {
    /// Reads the track points of a GPX document and the speed limits our extension gives them;
    /// waypoints and planned routes are ignored.
    ///
    /// All tracks and their segments are joined into one route, in the document's order. Where
    /// there is a gap between two of them, the car drives straight across it.
    pub fn from_gpx(gpx: &str) -> Result<Self, RouteError> {
        let track = gpx::track_points(gpx)?;
        let plane = Plane::at(track.first().ok_or(RouteError::NoLength)?.position);
        let waypoints: Vec<_> = track
            .into_iter()
            .map(|point| Waypoint { point: plane.project(point.position), limit: point.limit })
            .collect();
        let line = Line::through(&waypoints).ok_or(RouteError::NoLength)?;
        Ok(Self { plane, line })
    }
}
