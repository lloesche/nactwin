//! One explicit request for a rough GPS position from the dashboard's public IP address.

use std::thread::{self, JoinHandle};

use crate::settings::Place;

/// Approximate position and city returned by the IP location service.
#[derive(Debug, PartialEq)]
pub(crate) struct Estimate {
    pub(crate) place: Place,
    pub(crate) city: String,
}

/// At most one in-flight IP location lookup. Like weather, the bounded worker owns no app state
/// and never holds up app exit.
#[derive(Default)]
pub(crate) struct Lookup {
    pending: Option<JoinHandle<Result<Estimate, &'static str>>>,
}

impl Lookup {
    pub(crate) fn is_running(&self) -> bool {
        self.pending.is_some()
    }

    /// Starts one lookup on a dedicated worker. Errors never include the response or request URL.
    pub(crate) fn start(&mut self) -> Result<(), &'static str> {
        if self.pending.is_some() {
            return Ok(());
        }
        match thread::Builder::new().name("ip-location".into()).spawn(|| {
            let body =
                crate::http::get("https://ipwho.is/").ok_or("Location service unavailable.")?;
            ip_location(&body).ok_or("Invalid location response.")
        }) {
            Ok(worker) => {
                self.pending = Some(worker);
                Ok(())
            }
            Err(err) => {
                log::warn!("Could not start location lookup: {err}");
                Err("Could not start location lookup.")
            }
        }
    }

    /// Collects the completed lookup, returning `None` while idle or still running.
    pub(crate) fn poll(&mut self) -> Option<Result<Estimate, &'static str>> {
        let worker = self.pending.take_if(|worker| worker.is_finished())?;
        Some(worker.join().unwrap_or(Err("Location worker stopped.")))
    }
}

/// Keep provider labels short and on one line in the sidebar and settings file.
pub(crate) fn valid_city(city: &str) -> bool {
    const MAX_CITY_BYTES: usize = 128;
    !city.trim().is_empty() && city.len() <= MAX_CITY_BYTES && !city.contains(char::is_control)
}

fn ip_location(body: &[u8]) -> Option<Estimate> {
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
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return None;
    }
    let tenths = |degrees: f64| (degrees * 10.0).round() / 10.0;
    let place = Place::new(tenths(latitude), tenths(longitude), 0.0).ok()?;
    Some(Estimate { place, city: city.to_owned() })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn completed<F>(job: F) -> JoinHandle<Result<Estimate, &'static str>>
    where
        F: FnOnce() -> Result<Estimate, &'static str> + Send + 'static,
    {
        let worker = thread::spawn(job);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !worker.is_finished() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        worker
    }

    #[test]
    fn lookup_collects_a_finished_estimate_and_returns_to_idle() {
        let mut lookup = Lookup::default();
        assert!(!lookup.is_running());
        assert_eq!(lookup.poll(), None);

        let estimate =
            Estimate { place: Place::new(51.5, -0.1, 0.0).unwrap(), city: "London".into() };
        let expected =
            Estimate { place: Place::new(51.5, -0.1, 0.0).unwrap(), city: "London".into() };
        lookup.pending = Some(completed(move || Ok(estimate)));
        assert!(lookup.is_running());
        assert_eq!(lookup.poll(), Some(Ok(expected)));
        assert!(!lookup.is_running());
        assert_eq!(lookup.poll(), None);
    }

    #[test]
    fn a_panicked_lookup_worker_reports_worker_stopped() {
        let mut lookup = Lookup { pending: Some(completed(|| panic!("boom"))) };
        assert!(lookup.is_running());
        assert_eq!(lookup.poll(), Some(Err("Location worker stopped.")));
        assert!(!lookup.is_running());
    }

    #[test]
    fn the_ip_location_keeps_the_city_and_rounds_both_coordinates_to_tenths() {
        let body = br#"{"success":true,"city":" London ","latitude":51.507,"longitude":-0.127}"#;
        assert_eq!(
            ip_location(body),
            Some(Estimate { place: Place::new(51.5, -0.1, 0.0).unwrap(), city: "London".into() })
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
