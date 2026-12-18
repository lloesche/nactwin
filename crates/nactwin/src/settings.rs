//! The user's settings that outlive a run: `settings.json` in the data folder, written by hand.
//!
//! ```json
//! { "place": { "latitude": 50.1109, "longitude": 8.6821, "altitude": 112 }, "radio_sound": true }
//! ```
//!
//! - `place`: where the car is parked. The emulated GNSS receiver reports it, and the radio
//!   receives the stations on air there. Without it the car is parked in Frankfurt am Main
//!   ([`Place::DEFAULT`]); `--place` on the command line overrides it for a run.
//! - `radio_sound`: whether the radio's station plays on the PC (default: it does, as in the
//!   car); `--radio-sound off` turns it off for a run.

use std::path::Path;

use nac_broadcast::geo::Position;
use nac_gnss::fix::Fix;
use serde::Deserialize;

/// The settings file in the data folder.
pub const FILE: &str = "settings.json";

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub place: Option<Place>,
    pub radio_sound: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { place: None, radio_sound: true }
    }
}

/// A place on Earth: degrees north and east, metres above sea level.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default)]
    pub altitude: f64,
}

impl Place {
    /// Where the car is parked unless told otherwise: where the GNSS receiver puts it without
    /// a host.
    pub const DEFAULT: Place = Place {
        latitude: Fix::PARKED.latitude,
        longitude: Fix::PARKED.longitude,
        altitude: Fix::PARKED.altitude,
    };

    /// The place at sea level.
    pub fn at(position: Position) -> Self {
        Place { latitude: position.latitude, longitude: position.longitude, altitude: 0.0 }
    }

    /// Where on Earth the place is.
    pub fn position(&self) -> Position {
        Position::new(self.latitude, self.longitude)
    }

    /// The car parked here, as the GNSS receiver reports it.
    pub fn parked(&self) -> Fix {
        Fix {
            latitude: self.latitude,
            longitude: self.longitude,
            altitude: self.altitude,
            speed: 0.0,
            course: 0.0,
        }
    }
}

impl Settings {
    /// The settings in `data_dir`; none if it has no settings file.
    pub fn load(data_dir: &Path) -> Result<Self, String> {
        let path = data_dir.join(FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        let settings: Settings =
            serde_json::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))?;
        match settings.place {
            Some(place) if !place.parked().is_valid() => {
                Err(format!("{}: the place is not on Earth", path.display()))
            }
            _ => Ok(settings),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_read_from_the_data_folder() {
        let dir = std::env::temp_dir().join(format!("nactwin-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Settings::load(&dir), Ok(Settings::default()), "no file, no settings");
        std::fs::write(dir.join(FILE), r#"{ "place": { "latitude": 53.55, "longitude": 9.99 } }"#)
            .unwrap();
        let place = Settings::load(&dir).unwrap().place.unwrap();
        assert_eq!((place.latitude, place.longitude, place.altitude), (53.55, 9.99, 0.0));
        std::fs::write(dir.join(FILE), r#"{ "radio_sound": false }"#).unwrap();
        assert_eq!(Settings::load(&dir), Ok(Settings { place: None, radio_sound: false }));
        std::fs::write(dir.join(FILE), r#"{ "place": { "latitude": 95, "longitude": 0 } }"#)
            .unwrap();
        assert!(Settings::load(&dir).is_err());
        std::fs::write(dir.join(FILE), r#"{ "plaec": {} }"#).unwrap();
        assert!(Settings::load(&dir).is_err(), "a misspelt setting is an error");
        std::fs::remove_dir_all(dir).unwrap();
        assert!(Place::DEFAULT.parked().is_valid());
    }
}
