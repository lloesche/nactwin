//! Online address lookup (Nominatim) and car routing (FOSSGIS OSRM).
//!
//! Both services enforce the public usage policies: an identifying `User-Agent`, explicit
//! submit-only queries (no autocomplete), client-side ≤ 1 req/s rate limiting, and caching
//! (keeping only the last route behind an `Arc`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nac_broadcast::geo::Position;
use serde::Deserialize;

use crate::http::{self, HttpError};
use crate::route::{Route, RoutePoint};
use crate::settings::Place;

/// Default Nominatim geocoding endpoint (configurable in `settings.json`).
pub const DEFAULT_GEOCODE_URL: &str = "https://nominatim.openstreetmap.org/search";
/// Default FOSSGIS OSRM driving endpoint (configurable in `settings.json`).
pub const DEFAULT_ROUTE_URL: &str = "https://routing.openstreetmap.de/routed-car/route/v1/driving";

/// Identifying `User-Agent` required by Nominatim and FOSSGIS OSRM usage policies.
const USER_AGENT: &str =
    concat!("nactwin/", env!("CARGO_PKG_VERSION"), " (https://github.com/lloesche/nactwin)");
/// Minimum gap between consecutive network requests to the same service (strictly ≤ 1 req/s).
const MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(1_100);
const GEOCODE_TIMEOUT: Duration = Duration::from_secs(8);
const ROUTE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_GEOCODE_BYTES: u64 = 64 * 1024;
const MAX_ROUTE_BYTES: u64 = 4 * 1024 * 1024;

/// Standard OSRM `car.lua` profile factor: `forward_speed = maxspeed * speed_reduction`.
const OSRM_SPEED_REDUCTION: f64 = 0.8;
/// Recovered km/h must be within this much of a multiple of 10 to count as an explicit limit
/// rather than an OSRM class default (e.g. 90/0.8 = 112.5 or 55/0.8 = 68.75).
const MULTIPLE_OF_10_TOLERANCE_KMH: f64 = 1.0;
/// Recovered motorway speeds around 140 km/h indicate no speed limit (e.g. German Autobahn).
const MOTORWAY_UNLIMITED_KMH: f64 = 135.0;
/// Segments shorter than this (m) keep the previous speed limit because OSRM duration quantization
/// distorts `distance / duration` on very short edges.
const SHORT_SEGMENT_M: f64 = 15.0;
/// Fallback speed limit in towns when no limit is known (km/h).
const URBAN_FALLBACK_KMH: f64 = 50.0;
const MIN_LIMIT_KMH: f64 = 10.0;
const MAX_LIMIT_KMH: f64 = 210.0;

/// Plain-word user-facing errors for address and route lookups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LookupError {
    #[error("Address not found")]
    AddressNotFound,
    #[error("No route found")]
    NoRouteFound,
    #[error("No internet connection")]
    NoInternet,
    #[error("The service isn't available right now")]
    ServiceUnavailable,
}

fn map_http_error(err: HttpError, not_found: LookupError) -> LookupError {
    match err {
        HttpError::Network => LookupError::NoInternet,
        HttpError::Status(403 | 429 | 500..=599) => LookupError::ServiceUnavailable,
        HttpError::Status(_) | HttpError::Body => not_found,
    }
}

/// Simple client-side rate limiter ensuring at least `min_interval` between HTTP requests.
struct RateLimit {
    min_interval: Duration,
    last: Mutex<Option<Instant>>,
}

impl RateLimit {
    fn new(min_interval: Duration) -> Self {
        Self { min_interval, last: Mutex::new(None) }
    }

    fn wait(&self) {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = *last {
            let elapsed = prev.elapsed();
            if elapsed < self.min_interval {
                thread::sleep(self.min_interval - elapsed);
            }
        }
        *last = Some(Instant::now());
    }
}

/// Nominatim-compatible address service with caching and ≤ 1 req/s rate limiting.
pub struct NominatimService {
    base_url: String,
    rate: RateLimit,
    cache: Mutex<HashMap<String, Position>>,
}

impl NominatimService {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_interval(base_url, MIN_REQUEST_INTERVAL)
    }

    fn with_interval(base_url: impl Into<String>, min_interval: Duration) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            rate: RateLimit::new(min_interval),
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn resolve(&self, query: &str) -> Result<Position, LookupError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err(LookupError::AddressNotFound);
        }
        if let Ok(place) = Place::parse_input(trimmed) {
            return Ok(place.position());
        }
        let key = trimmed.to_lowercase();
        if let Some(&pos) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Ok(pos);
        }

        self.rate.wait();
        let url = format!("{}?format=json&limit=1&q={}", self.base_url, percent_encode(trimmed));
        let body = http::get_with_user_agent(&url, USER_AGENT, MAX_GEOCODE_BYTES, GEOCODE_TIMEOUT)
            .map_err(|err| map_http_error(err, LookupError::AddressNotFound))?;

        let pos = parse_nominatim(&body)?;
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, pos);
        Ok(pos)
    }
}

type RouteKey = (i64, i64, i64, i64);

/// OSRM-compatible routing service with single-route `Arc` cache, ≤ 1 req/s rate limiting,
/// `car.lua` speed-limit recovery, and intersection `"tunnel"` / `"motorway"` class parsing.
pub struct OsrmService {
    base_url: String,
    rate: RateLimit,
    last: Mutex<Option<(RouteKey, Arc<Route>)>>,
}

impl OsrmService {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_interval(base_url, MIN_REQUEST_INTERVAL)
    }

    fn with_interval(base_url: impl Into<String>, min_interval: Duration) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            rate: RateLimit::new(min_interval),
            last: Mutex::new(None),
        }
    }

    pub fn route(&self, start: Position, destination: Position) -> Result<Arc<Route>, LookupError> {
        let key = (
            (start.latitude * 1e5).round() as i64,
            (start.longitude * 1e5).round() as i64,
            (destination.latitude * 1e5).round() as i64,
            (destination.longitude * 1e5).round() as i64,
        );
        if let Some((cached_key, cached)) =
            self.last.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && *cached_key == key
        {
            return Ok(Arc::clone(cached));
        }

        self.rate.wait();
        let url = format!(
            "{}/{:.6},{:.6};{:.6},{:.6}?overview=full&geometries=geojson&steps=true&annotations=speed",
            self.base_url,
            start.longitude,
            start.latitude,
            destination.longitude,
            destination.latitude,
        );
        let body = http::get_with_user_agent(&url, USER_AGENT, MAX_ROUTE_BYTES, ROUTE_TIMEOUT)
            .map_err(|err| map_http_error(err, LookupError::NoRouteFound))?;

        let route = Arc::new(parse_osrm(&body)?);
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, Arc::clone(&route)));
        Ok(route)
    }
}

/// Completed result of a background address or route lookup.
#[derive(Clone, Debug)]
pub enum LookupOutcome {
    /// Start without destination: place the car here and leave driving to the user.
    PlaceOnly { label: String, place: Place },
    /// Start + destination: teleport to start and follow this route.
    Route { label: String, route: Arc<Route>, start: Place },
}

/// At most one in-flight address/route lookup worker, owning no app state.
pub struct RouteLookup {
    geocode_url: String,
    route_url: String,
    addresses: Arc<NominatimService>,
    routes: Arc<OsrmService>,
    pending: Option<JoinHandle<Result<LookupOutcome, LookupError>>>,
}

impl Default for RouteLookup {
    fn default() -> Self {
        Self::new(DEFAULT_GEOCODE_URL, DEFAULT_ROUTE_URL)
    }
}

impl RouteLookup {
    pub fn new(geocode_url: impl Into<String>, route_url: impl Into<String>) -> Self {
        let geocode_url = geocode_url.into();
        let route_url = route_url.into();
        let addresses = Arc::new(NominatimService::new(geocode_url.clone()));
        let routes = Arc::new(OsrmService::new(route_url.clone()));
        Self { geocode_url, route_url, addresses, routes, pending: None }
    }

    /// Updates service URLs when settings change, rebuilding service instances only if changed.
    pub fn set_urls(&mut self, geocode_url: &str, route_url: &str) {
        if self.geocode_url != geocode_url {
            self.geocode_url = geocode_url.to_owned();
            self.addresses = Arc::new(NominatimService::new(geocode_url));
        }
        if self.route_url != route_url {
            self.route_url = route_url.to_owned();
            self.routes = Arc::new(OsrmService::new(route_url));
        }
    }

    pub fn is_running(&self) -> bool {
        self.pending.is_some()
    }

    /// Resolves `start` alone (no destination) on a background worker.
    pub fn start_place(&mut self, query: String) {
        if self.pending.is_some() {
            return;
        }
        let addresses = Arc::clone(&self.addresses);
        let worker = thread::Builder::new().name("route-lookup".into()).spawn(move || {
            let pos = addresses.resolve(&query)?;
            let place = Place::at(pos).map_err(|_| LookupError::AddressNotFound)?;
            Ok(LookupOutcome::PlaceOnly { label: query.trim().to_owned(), place })
        });
        if let Ok(handle) = worker {
            self.pending = Some(handle);
        }
    }

    /// Resolves `start` and `destination` and fetches a car route on a background worker.
    pub fn start_route(&mut self, start_query: String, destination_query: String) {
        if self.pending.is_some() {
            return;
        }
        let addresses = Arc::clone(&self.addresses);
        let routes = Arc::clone(&self.routes);
        let worker = thread::Builder::new().name("route-lookup".into()).spawn(move || {
            let start_pos = addresses.resolve(&start_query)?;
            let dest_pos = addresses.resolve(&destination_query)?;
            let route = routes.route(start_pos, dest_pos)?;
            let start_fix = route.start_fix();
            let start = Place::new(start_fix.latitude, start_fix.longitude, start_fix.altitude)
                .map_err(|_| LookupError::NoRouteFound)?;
            let label = format!("{} -> {}", start_query.trim(), destination_query.trim());
            Ok(LookupOutcome::Route { label, route, start })
        });
        if let Ok(handle) = worker {
            self.pending = Some(handle);
        }
    }

    /// Collects the completed lookup, returning `None` while idle or still running.
    pub fn poll(&mut self) -> Option<Result<LookupOutcome, LookupError>> {
        let worker = self.pending.take_if(|worker| worker.is_finished())?;
        Some(worker.join().unwrap_or(Err(LookupError::NoRouteFound)))
    }
}

fn parse_nominatim(body: &[u8]) -> Result<Position, LookupError> {
    #[derive(Deserialize)]
    struct Entry {
        lat: String,
        lon: String,
    }
    let entries: Vec<Entry> =
        serde_json::from_slice(body).map_err(|_| LookupError::AddressNotFound)?;
    let first = entries.first().ok_or(LookupError::AddressNotFound)?;
    let lat: f64 = first.lat.parse().map_err(|_| LookupError::AddressNotFound)?;
    let lon: f64 = first.lon.parse().map_err(|_| LookupError::AddressNotFound)?;
    let pos = Position::new(lat, lon);
    if pos.is_valid() { Ok(pos) } else { Err(LookupError::AddressNotFound) }
}

fn parse_osrm(body: &[u8]) -> Result<Route, LookupError> {
    #[derive(Deserialize)]
    struct Reply {
        code: String,
        #[serde(default)]
        routes: Vec<OsrmRoute>,
    }
    #[derive(Deserialize)]
    struct OsrmRoute {
        geometry: Geometry,
        #[serde(default)]
        legs: Vec<Leg>,
    }
    #[derive(Deserialize)]
    struct Geometry {
        coordinates: Vec<[f64; 2]>,
    }
    #[derive(Deserialize)]
    struct Leg {
        #[serde(default)]
        annotation: Option<Annotation>,
        #[serde(default)]
        steps: Vec<Step>,
    }
    #[derive(Deserialize)]
    struct Annotation {
        #[serde(default)]
        speed: Vec<f64>,
    }
    #[derive(Deserialize)]
    struct Step {
        #[serde(default)]
        intersections: Vec<Intersection>,
    }
    #[derive(Deserialize)]
    struct Intersection {
        location: [f64; 2],
        #[serde(default)]
        classes: Vec<String>,
    }

    let reply: Reply = serde_json::from_slice(body).map_err(|_| LookupError::NoRouteFound)?;
    if reply.code != "Ok" {
        return Err(LookupError::NoRouteFound);
    }
    let osrm_route = reply.routes.first().ok_or(LookupError::NoRouteFound)?;
    if osrm_route.geometry.coordinates.len() < 2 {
        return Err(LookupError::NoRouteFound);
    }

    let positions: Vec<Position> =
        osrm_route.geometry.coordinates.iter().map(|&[lon, lat]| Position::new(lat, lon)).collect();
    if positions.iter().any(|p| !p.is_valid()) {
        return Err(LookupError::NoRouteFound);
    }

    // Collect per-segment speeds across all legs.
    let seg_speeds: Vec<f64> = osrm_route
        .legs
        .iter()
        .filter_map(|leg| leg.annotation.as_ref())
        .flat_map(|ann| ann.speed.iter().copied())
        .collect();

    // Map each intersection's `classes` onto the nearest geometry index along the route (in order).
    let mut class_events: Vec<(usize, bool, bool)> = Vec::new();
    let mut cursor = 0usize;
    for leg in &osrm_route.legs {
        for step in &leg.steps {
            for inter in &step.intersections {
                let target = Position::new(inter.location[1], inter.location[0]);
                let idx = nearest_from(&positions, cursor, target);
                cursor = idx;
                let tunnel = inter.classes.iter().any(|c| c == "tunnel");
                let motorway = inter.classes.iter().any(|c| c == "motorway");
                class_events.push((idx, tunnel, motorway));
            }
        }
    }

    let mut points = Vec::with_capacity(positions.len());
    let mut event_idx = 0usize;
    let mut in_tunnel = false;
    let mut is_motorway = false;
    for (i, &position) in positions.iter().enumerate() {
        while event_idx < class_events.len() && class_events[event_idx].0 <= i {
            in_tunnel = class_events[event_idx].1;
            is_motorway = class_events[event_idx].2;
            event_idx += 1;
        }
        let seg_len_m =
            positions.get(i + 1).map_or(0.0, |next| position.distance_km(next) * 1000.0);
        let limit_mps = if i > 0 && seg_len_m < SHORT_SEGMENT_M {
            // Very short segments keep the speed limit from before them.
            None
        } else {
            Some(osrm_segment_limit_mps(seg_speeds.get(i).copied(), is_motorway))
        };
        points.push(RoutePoint { position, limit_mps, tunnel: Some(in_tunnel) });
    }

    Route::from_points(&points).map_err(|_| LookupError::NoRouteFound)
}

/// Recovers a road's speed limit (m/s) from an OSRM `annotations=speed` value (m/s), undoing
/// `car.lua`'s `speed_reduction = 0.8`.
///
/// Only values close to a multiple of 10 km/h (within `MULTIPLE_OF_10_TOLERANCE_KMH`) are taken
/// as explicit OSM `maxspeed` tags; class defaults (e.g. `90/0.8 = 112.5`, `55/0.8 = 68.75`) fall
/// back to unlimited on motorways and 50 km/h in towns. On motorways, recovered speeds around
/// 140 km/h (`>= 135 km/h`) also mean no limit.
pub(crate) fn osrm_segment_limit_mps(speed_mps: Option<f64>, is_motorway: bool) -> f64 {
    let fallback = if is_motorway { f64::INFINITY } else { URBAN_FALLBACK_KMH / 3.6 };
    let Some(speed) = speed_mps.filter(|v| v.is_finite() && *v > 0.0) else {
        return fallback;
    };
    let recovered_kmh = (speed * 3.6) / OSRM_SPEED_REDUCTION;
    if is_motorway && recovered_kmh >= MOTORWAY_UNLIMITED_KMH {
        return f64::INFINITY;
    }
    let nearest_10 = (recovered_kmh / 10.0).round() * 10.0;
    if nearest_10 >= MIN_LIMIT_KMH
        && (recovered_kmh - nearest_10).abs() <= MULTIPLE_OF_10_TOLERANCE_KMH
    {
        nearest_10.min(MAX_LIMIT_KMH) / 3.6
    } else {
        fallback
    }
}

/// Finds the first local minimum along `positions[start..]` matching `target` within ~10 m so
/// self-crossing or out-and-back routes never jump ahead to the return leg. Falls back to the
/// global minimum from `start` if no vertex is within tolerance.
fn nearest_from(positions: &[Position], start: usize, target: Position) -> usize {
    const LOCAL_TOLERANCE_DEG2: f64 = 1e-8;
    let mut best_idx = start;
    let mut best_d2 = f64::INFINITY;
    let mut matched_locally = false;
    for (i, p) in positions.iter().enumerate().skip(start) {
        let dlat = p.latitude - target.latitude;
        let dlon = p.longitude - target.longitude;
        let d2 = dlat * dlat + dlon * dlon;
        if d2 < best_d2 {
            best_d2 = d2;
            best_idx = i;
            if d2 <= LOCAL_TOLERANCE_DEG2 {
                matched_locally = true;
            }
        } else if matched_locally {
            break;
        }
    }
    best_idx
}

/// RFC 3986 percent-encoding for query strings.
fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    type RecordedRequests = Arc<Mutex<Vec<(String, Option<String>)>>>;

    struct MockServer {
        base_url: String,
        hits: Arc<AtomicUsize>,
        seen: RecordedRequests,
    }

    /// Spawns a loopback-only mock HTTP server replying with `status` and `body` for up to
    /// `max_requests` requests, recording each request's first line and `User-Agent` header.
    fn mock_server(status: &'static str, body: &'static str, max_requests: usize) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let hits_bg = Arc::clone(&hits);
        let seen_bg = Arc::clone(&seen);
        thread::spawn(move || {
            for stream in listener.incoming().take(max_requests) {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                let mut ua = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("user-agent")
                    {
                        ua = Some(v.trim().to_owned());
                    }
                }
                hits_bg.fetch_add(1, Ordering::SeqCst);
                seen_bg.lock().unwrap().push((req_line.trim().to_owned(), ua));
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        MockServer { base_url: format!("http://127.0.0.1:{}", addr.port()), hits, seen }
    }

    #[test]
    fn nominatim_sends_user_agent_caches_and_handles_direct_coords() {
        let server = mock_server("200 OK", r#"[{"lat":"53.5511","lon":"9.9937"}]"#, 2);
        let svc = NominatimService::with_interval(server.base_url, Duration::ZERO);

        // Direct coordinates bypass network completely.
        let direct = svc.resolve("53.55, 9.99").unwrap();
        assert!((direct.latitude - 53.55).abs() < 1e-6);
        assert_eq!(server.hits.load(Ordering::SeqCst), 0);

        // Address query hits server once with custom User-Agent, then hits cache.
        let first = svc.resolve("Hamburg Hauptbahnhof").unwrap();
        let second = svc.resolve("hamburg hauptbahnhof").unwrap();
        assert_eq!(first, second);
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        let recorded = server.seen.lock().unwrap();
        assert!(recorded[0].0.contains("q=Hamburg%20Hauptbahnhof"), "{}", recorded[0].0);
        assert_eq!(recorded[0].1.as_deref(), Some(USER_AGENT));
    }

    #[test]
    fn nominatim_maps_empty_refusal_and_offline_to_plain_errors() {
        let empty = mock_server("200 OK", "[]", 1);
        let svc = NominatimService::with_interval(empty.base_url, Duration::ZERO);
        assert_eq!(svc.resolve("Nowhereville"), Err(LookupError::AddressNotFound));
        assert_eq!(LookupError::AddressNotFound.to_string(), "Address not found");

        for status in ["403 Forbidden", "429 Too Many Requests", "503 Service Unavailable"] {
            let refused = mock_server(status, "rate limited", 1);
            let svc = NominatimService::with_interval(refused.base_url, Duration::ZERO);
            assert_eq!(svc.resolve("Hamburg"), Err(LookupError::ServiceUnavailable));
            assert_eq!(
                LookupError::ServiceUnavailable.to_string(),
                "The service isn't available right now"
            );
        }

        // Closed loopback port simulates no internet connection.
        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);
        let offline =
            NominatimService::with_interval(format!("http://127.0.0.1:{port}"), Duration::ZERO);
        assert_eq!(offline.resolve("Hamburg"), Err(LookupError::NoInternet));
        assert_eq!(LookupError::NoInternet.to_string(), "No internet connection");
    }

    #[test]
    fn osrm_recovers_realistic_speeds_tunnels_and_caches_only_last_route() {
        // 17.8 m/s -> 80.1 km/h -> explicit 80 km/h; 25.0 m/s = 90 km/h motorway class default
        // -> 112.5 km/h -> unknown -> unlimited on motorway.
        let body = r#"{
            "code": "Ok",
            "routes": [{
                "geometry": {
                    "coordinates": [
                        [9.928898, 53.537497],
                        [9.919944, 53.541277],
                        [9.897688, 53.553828],
                        [9.897575, 53.555001]
                    ]
                },
                "legs": [{
                    "annotation": { "speed": [17.8, 17.8, 25.0] },
                    "steps": [{
                        "intersections": [
                            { "location": [9.928898, 53.537497], "classes": ["motorway", "tunnel"] },
                            { "location": [9.897688, 53.553828], "classes": ["motorway"] }
                        ]
                    }]
                }]
            }]
        }"#;
        let server = mock_server("200 OK", body, 3);
        let svc = OsrmService::with_interval(server.base_url, Duration::ZERO);
        let start = Position::new(53.537497, 9.928898);
        let end = Position::new(53.555001, 9.897575);

        let route = svc.route(start, end).unwrap();
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
        assert_eq!(server.seen.lock().unwrap()[0].1.as_deref(), Some(USER_AGENT));

        // Inside tunnel (midpoint between portal 1 and 2) vs outside (at exit).
        assert!(route.in_tunnel(Position::new(53.541277, 9.919944)));
        assert!(!route.in_tunnel(Position::new(53.555001, 9.897575)));

        // Second identical request returns the same Arc from the single-route cache.
        let cached = svc.route(start, end).unwrap();
        assert!(Arc::ptr_eq(&route, &cached));
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);

        // Realistic speed recovery checks:
        // Explicit limits (multiples of 10 within tolerance):
        assert!((osrm_segment_limit_mps(Some(11.1), false) * 3.6 - 50.0).abs() < 0.01);
        assert!((osrm_segment_limit_mps(Some(17.8), true) * 3.6 - 80.0).abs() < 0.01);
        assert!((osrm_segment_limit_mps(Some(22.2), true) * 3.6 - 100.0).abs() < 0.01);
        // OSRM motorway class default (90 km/h -> 25.0 m/s -> /0.8 = 112.5) -> unknown -> unlimited.
        assert!(osrm_segment_limit_mps(Some(25.0), true).is_infinite());
        // OSRM motorway ~140 km/h (31.1 m/s -> /0.8 = 139.95) -> unlimited.
        assert!(osrm_segment_limit_mps(Some(31.1), true).is_infinite());
        // OSRM town class defaults (secondary 55 km/h = 15.3 m/s -> 68.85; residential 25 km/h = 6.9 m/s -> 31.05; near-zero 0.1 m/s -> 0.45) -> unknown -> 50 km/h.
        assert!((osrm_segment_limit_mps(Some(15.3), false) * 3.6 - 50.0).abs() < 0.01);
        assert!((osrm_segment_limit_mps(Some(6.9), false) * 3.6 - 50.0).abs() < 0.01);
        assert!((osrm_segment_limit_mps(Some(0.1), false) * 3.6 - 50.0).abs() < 0.01);

        // Very short segment (< 15 m) with a skewed low speed keeps the prior 80 km/h limit.
        let short_seg_body = r#"{
            "code": "Ok",
            "routes": [{
                "geometry": {
                    "coordinates": [
                        [9.90, 53.54000],
                        [9.90, 53.54500],
                        [9.90, 53.54505],
                        [9.90, 53.55000]
                    ]
                },
                "legs": [{
                    "annotation": { "speed": [17.8, 4.4, 17.8] },
                    "steps": [{
                        "intersections": [
                            { "location": [9.90, 53.54000], "classes": ["motorway"] }
                        ]
                    }]
                }]
            }]
        }"#;
        let short_route = Arc::new(parse_osrm(short_seg_body.as_bytes()).unwrap());
        let mut follower = crate::route::Follower::new(short_route);
        let drive = follower.drive(
            &crate::route::Pose {
                position: Position::new(53.5449, 9.90),
                heading_deg: 0.0,
                speed_mps: 20.0,
            },
            180,
        );
        assert!(
            (drive.speed_kmh - 80.0).abs() < 1.0,
            "short segment should keep 80 km/h limit, got {drive:?}"
        );
    }

    #[test]
    fn osrm_maps_no_route_and_server_refusal_to_plain_errors() {
        let no_route = mock_server("200 OK", r#"{"code":"NoRoute","routes":[]}"#, 1);
        let svc = OsrmService::with_interval(no_route.base_url, Duration::ZERO);
        let err = svc.route(Position::new(53.55, 9.99), Position::new(40.71, -74.00)).unwrap_err();
        assert_eq!(err, LookupError::NoRouteFound);
        assert_eq!(err.to_string(), "No route found");

        let refused = mock_server("429 Too Many Requests", "busy", 1);
        let svc = OsrmService::with_interval(refused.base_url, Duration::ZERO);
        let err = svc.route(Position::new(53.55, 9.99), Position::new(53.56, 9.99)).unwrap_err();
        assert_eq!(err, LookupError::ServiceUnavailable);
    }

    #[test]
    fn rate_limit_enforces_minimum_spacing() {
        let rate = RateLimit::new(Duration::from_millis(25));
        rate.wait();
        let before = Instant::now();
        rate.wait();
        assert!(before.elapsed() >= Duration::from_millis(20));
    }
}
