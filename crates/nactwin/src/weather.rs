//! The car's outside sensor samples the air at the GNSS location. Open-Meteo's current
//! conditions are model estimates at 15-minute intervals.

use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nac_vuc::can::OUTSIDE_TEMPERATURE;

use crate::settings::Place;

// Typical replies are 300 bytes. Leave room for metadata and keep a slow provider
// from tying up the worker for more than five seconds.
const MAX_REPLY: u64 = 4096;
const TIMEOUT: Duration = Duration::from_secs(5);
const INTERVAL: Duration = Duration::from_secs(15 * 60);

/// One outstanding request at most, with the last successful reading for this place.
/// At app exit the bounded request owns no app state, so dropping its handle lets the UI close.
#[derive(Default)]
pub(crate) struct Weather {
    requested: Option<(Place, Instant)>,
    pending: Option<JoinHandle<Option<i8>>>,
    /// A successful reading needs attribution next to the cockpit.
    pub(crate) last: Option<i8>,
}

impl Weather {
    /// Returns the last good reading while a refresh runs or the network is down.
    /// Manual mode ignores even a response that was already on its way.
    pub(crate) fn poll(&mut self, place: Place, enabled: bool, now: Instant) -> Option<i8> {
        if !enabled {
            return None;
        }
        self.collect(place);
        if self.pending.is_some()
            || self.requested.is_some_and(|(_, at)| now.duration_since(at) < INTERVAL)
        {
            return self.last;
        }
        self.requested = Some((place, now));
        match thread::Builder::new().name("weather".into()).spawn(move || fetch(place)) {
            Ok(job) => self.pending = Some(job),
            Err(err) => log::warn!("Could not start weather request: {err}"),
        }
        self.last
    }

    /// Discard any result from a previous location, even if it just finished.
    fn collect(&mut self, place: Place) {
        if self.requested.is_some_and(|(previous, _)| place != previous) {
            self.last = None;
            self.requested = None;
        }
        if let Some(job) = self.pending.take_if(|job| job.is_finished()) {
            let reading = job.join().ok().flatten();
            if self.requested.is_some() {
                self.last = reading.or(self.last);
            }
        }
    }
}

fn url(place: Place) -> String {
    // Limit location precision before anything leaves the app. Do not send altitude.
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.1}&longitude={:.1}&current=temperature_2m",
        place.latitude(),
        place.longitude()
    )
}

fn fetch(place: Place) -> Option<i8> {
    let result = ureq::get(url(place))
        .config()
        .max_redirects(0)
        .timeout_global(Some(TIMEOUT))
        .build()
        .call()
        .and_then(|mut response| response.body_mut().with_config().limit(MAX_REPLY).read_to_vec());
    // HTTP errors may contain the request URL.
    let reading = result.ok().and_then(|body| temperature(&body));
    if reading.is_none() {
        log::warn!("Open-Meteo outside temperature unavailable");
    }
    reading
}

fn temperature(body: &[u8]) -> Option<i8> {
    let response: serde_json::Value = serde_json::from_slice(body).ok()?;
    let degrees = response["current"]["temperature_2m"].as_f64()?.round();
    let range = f64::from(*OUTSIDE_TEMPERATURE.start())..=f64::from(*OUTSIDE_TEMPERATURE.end());
    range.contains(&degrees).then_some(degrees as i8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tenths_of_degrees_leave_the_app() {
        let place = Place::new(-12.356, 34.789, 151.0).unwrap();
        assert_eq!(
            url(place),
            "https://api.open-meteo.com/v1/forecast?latitude=-12.4&longitude=34.8&current=temperature_2m"
        );
    }

    #[test]
    fn only_a_valid_current_reading_reaches_the_sensor() {
        assert_eq!(temperature(br#"{"current":{"temperature_2m":-4.5}}"#), Some(-5));
        for body in [
            "garbage",
            r#"{"current":{"temperature_2m":null}}"#,
            r#"{"current":{"temperature_2m":1e300}}"#,
            r#"{"current":{"temperature_2m":-41}}"#,
            r#"{"hourly":{"temperature_2m":[22]}}"#,
        ] {
            assert_eq!(temperature(body.as_bytes()), None);
        }
    }

    fn completed(reading: Option<i8>) -> JoinHandle<Option<i8>> {
        let job = thread::spawn(move || reading);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !job.is_finished() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        job
    }

    #[test]
    fn a_finished_reading_replaces_the_previous_one_for_the_same_place() {
        let now = Instant::now();
        let place = Place::new(1.0, 2.0, 0.0).unwrap();
        let mut weather = Weather {
            requested: Some((place, now)),
            last: Some(12),
            pending: Some(completed(Some(-7))),
        };
        assert_eq!(weather.poll(place, false, now), None);
        assert!(weather.pending.is_some());
        assert_eq!(weather.poll(place, true, now), Some(-7));
        assert_eq!(weather.poll(place, false, now), None);
        assert!(weather.pending.is_none());
    }

    #[test]
    fn a_late_response_from_the_previous_place_is_discarded() {
        let now = Instant::now();
        let old = Place::new(1.0, 2.0, 0.0).unwrap();
        let moved = Place::new(2.0, 3.0, 0.0).unwrap();
        let mut weather = Weather {
            requested: Some((old, now)),
            last: Some(12),
            pending: Some(completed(Some(25))),
        };
        weather.collect(moved);
        assert!(weather.pending.is_none());
        assert_eq!(weather.last, None);
        assert!(weather.requested.is_none());
    }

    #[test]
    fn a_failed_refresh_keeps_the_last_reading_until_the_next_interval() {
        let place = Place::new(1.0, 2.0, 0.0).unwrap();
        let now = Instant::now();
        let mut weather = Weather {
            requested: Some((place, now)),
            last: Some(12),
            pending: Some(completed(None)),
        };
        assert_eq!(weather.poll(place, true, now + Duration::from_secs(899)), Some(12));
        assert!(weather.pending.is_none());
    }
}
