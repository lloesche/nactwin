//! The part of GPX a route needs: the track's positions.

use super::RouteError;
use super::plane::Position;

/// The positions of all track points, in order, across tracks and segments.
pub(super) fn track_points(gpx: &str) -> Result<Vec<Position>, RouteError> {
    roxmltree::Document::parse(gpx)?
        .descendants()
        .filter(|node| node.tag_name().name() == "trkpt")
        .enumerate()
        .map(|(index, node)| {
            let degrees = |name, limit: f64| {
                let value: f64 = node.attribute(name)?.trim().parse().ok()?;
                (-limit..=limit).contains(&value).then_some(value)
            };
            degrees("lat", 90.0)
                .zip(degrees("lon", 180.0))
                .map(|(latitude, longitude)| Position { latitude, longitude })
                .ok_or(RouteError::InvalidPoint(index + 1))
        })
        .collect()
}
