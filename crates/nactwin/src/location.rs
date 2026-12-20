//! One explicit request for a rough GPS position from the dashboard's public IP address.

use std::thread::{self, JoinHandle};

use crate::settings::Place;

/// Like weather, the bounded worker owns no app state and never holds up app exit.
pub(crate) type Lookup = JoinHandle<Result<(Place, String), &'static str>>;

/// Starts one lookup on a dedicated worker. Errors never include the response or request URL.
pub(crate) fn start() -> std::io::Result<Lookup> {
    thread::Builder::new().name("ip-location".into()).spawn(|| {
        let body = crate::http::get("https://ipwho.is/").ok_or("Location service unavailable.")?;
        ip_location(&body).ok_or("Invalid location response.")
    })
}

/// Keep provider labels short and on one line in the sidebar and settings file.
pub(crate) fn valid_city(city: &str) -> bool {
    const MAX_CITY_BYTES: usize = 128;
    !city.trim().is_empty() && city.len() <= MAX_CITY_BYTES && !city.contains(char::is_control)
}

fn ip_location(body: &[u8]) -> Option<(Place, String)> {
    #[derive(serde::Deserialize)]
    struct Reply {
        success: bool,
        city: String,
        latitude: f64,
        longitude: f64,
    }

    let Reply { success, city, latitude, longitude } = serde_json::from_slice(body).ok()?;
    let city = city.trim();
    if !success || !valid_city(city) {
        return None;
    }
    // Validate before rounding so an out-of-range coordinate cannot round back onto Earth.
    Place::new(latitude, longitude, 0.0).ok()?;
    let tenths = |degrees: f64| (degrees * 10.0).round() / 10.0;
    let place = Place::new(tenths(latitude), tenths(longitude), 0.0).ok()?;
    Some((place, city.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ip_location_keeps_the_city_and_rounds_both_coordinates_to_tenths() {
        let body = br#"{"success":true,"city":" London ","latitude":51.507,"longitude":-0.127}"#;
        assert_eq!(
            ip_location(body),
            Some((Place::new(51.5, -0.1, 0.0).unwrap(), "London".into()))
        );
    }

    #[test]
    fn an_incomplete_or_invalid_ip_location_is_rejected_before_rounding() {
        for body in [
            "not JSON",
            r#"{"success":false,"city":"X","latitude":1,"longitude":2}"#,
            r#"{"success":true,"latitude":1,"longitude":2}"#,
            r#"{"success":true,"city":" ","latitude":1,"longitude":2}"#,
            r#"{"success":true,"city":"X\nY","latitude":1,"longitude":2}"#,
            r#"{"success":true,"city":"X","longitude":2}"#,
            r#"{"success":true,"city":"X","latitude":1}"#,
            r#"{"success":true,"city":"X","latitude":90.01,"longitude":2}"#,
            r#"{"success":true,"city":"X","latitude":1,"longitude":-180.01}"#,
        ] {
            assert_eq!(ip_location(body.as_bytes()), None, "{body}");
        }
    }
}
