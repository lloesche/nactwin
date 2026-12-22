//! The part of GPX a route needs: the track's positions and, in extensions of ours, the speed
//! limits and tunnel spans along it.

use nac_broadcast::geo::Position;

use super::{RouteError, RoutePoint};

/// The namespace of our extension. A track point's `maxspeed` holds the limit from there to the
/// next point that has one: whole km/h, or `none`.
const NAMESPACE: &str = "https://github.com/lloesche/nactwin";

/// All track points, in order, across tracks and segments.
pub(super) fn track_points(gpx: &str) -> Result<Vec<RoutePoint>, RouteError> {
    roxmltree::Document::parse(gpx)?
        .descendants()
        .filter(|node| node.tag_name().name() == "trkpt")
        .enumerate()
        .map(|(index, node)| {
            let position = position(node).ok_or(RouteError::InvalidPoint(index + 1))?;
            let limit_mps = node
                .descendants()
                .find(|node| node.has_tag_name((NAMESPACE, "maxspeed")))
                .map(|node| speed_limit(node).ok_or(RouteError::InvalidLimit(index + 1)))
                .transpose()?;
            let tunnel = node
                .descendants()
                .find(|node| node.has_tag_name((NAMESPACE, "tunnel")))
                .map(|node| tunnel_flag(node).ok_or(RouteError::InvalidTunnel(index + 1)))
                .transpose()?;
            Ok(RoutePoint { position, limit_mps, tunnel })
        })
        .collect()
}

fn position(point: roxmltree::Node) -> Option<Position> {
    let degrees = |name| point.attribute(name)?.trim().parse().ok();
    Some(Position::new(degrees("lat")?, degrees("lon")?)).filter(Position::is_valid)
}

/// The limit a `maxspeed` element states, in m/s.
fn speed_limit(maxspeed: roxmltree::Node) -> Option<f64> {
    match maxspeed.text()?.trim() {
        "none" => Some(f64::INFINITY),
        // A limit of 0 would keep the car there for good.
        kmh => kmh.parse::<u16>().ok().filter(|&kmh| kmh > 0).map(|kmh| f64::from(kmh) / 3.6),
    }
}

/// Whether a `tunnel` element marks entry (`yes`/`true`) or exit (`no`/`false`).
fn tunnel_flag(tunnel: roxmltree::Node) -> Option<bool> {
    match tunnel.text()?.trim() {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}
