//! The user's settings that outlive a run: `settings.json` in the data folder, hand-editable and
//! also saved atomically when edited in the sidebar.
//!
//! ```json
//! {
//!   "place": {
//!     "latitude": 53.5531,
//!     "longitude": 9.9925,
//!     "altitude": 8
//!   },
//!   "language": "german",
//!   "cluster_theme": 3,
//!   "radio_sound": true,
//!   "road_traffic": true,
//!   "use_pc_microphone": true,
//!   "watchdog": "reset",
//!   "clock_offset_minutes": 0,
//!   "shutdown_media_evo": false,
//!   "expose_ssh_lan": false
//! }
//! ```
//!
//! - `real_weather`: look up outside temperature for the GNSS location, rounded to 0.1°.
//! - `fixed_temperature`: outside temperature in °C with weather off or before a reading.
//! - `place_city`: optional city name from an IP lookup.
//! - `place`: the GPS position. The emulated GNSS receiver reports it, and the radio
//!   receives the stations on air there. Without it the car is parked in Hamburg
//!   ([`Place::DEFAULT`]); `--place` on the command line overrides it for one run without saving.
//! - `climate`: the confirmed dual-zone climate controls.
//! - `vehicle_settings`: lighting, access, comfort and safety preferences.
//! - `driving_aids`: remembered driving aids. Stop & Start resets at ignition.
//! - `cluster_theme`: active cluster theme (1..8, blue by default).
//! - `language`: the car's display language (`"german"` by default). See [`Language::ALL`].
//! - `radio_sound`: whether the radio's station plays on the PC (default: `true`, as in the car);
//!   `--radio-sound` overrides it for one run without saving.
//! - `road_traffic`: whether there is simulated traffic around Hamburg, which the NDR stations and
//!   Deutschlandfunk report over RDS-TMC (default: `true`); `false` clears the roads. Applies live.
//! - `use_pc_microphone`: whether the head unit's microphone forwards this PC's default microphone
//!   while voice recognition opens capture (default: `true`). When `false`, the unit hears silence
//!   and the PC's microphone is never opened.
//! - `watchdog`: what the vehicle controller does when the unit's lifesign stops or a VUC power
//!   timeout expires — `"reset"` (the default, as in the car) or `"log"` (reports it without
//!   resetting); `--watchdog` overrides it for one run without saving.
//! - `clock_offset_minutes`: whole minutes added to PC local time (default zero).
//! - `shutdown_media_evo`: VUC telecoding `OPTION_SHUTDOWN_MEDIA_EVO` (default: `false`, matching
//!   the car this emulation follows where the radio goes off at ignition off). When `true`, the
//!   head unit stays in `UserOn` after ignition off until the driver's door opens, the car locks,
//!   power save activates, or the simulated BSI's 3-minute bus sleep timer expires
//!   (emulator limit: the VUC's CAN keep-awake request to the BSI is not yet identified).
//! - `expose_ssh_lan`: whether the forwarded SSH port listens on all interfaces (`0.0.0.0`)
//!   instead of loopback only (`127.0.0.1`). Off by default because the rooted unit accepts root
//!   login without a password.
//! - `wifi`: optional single virtual Wi-Fi network exposed by the emulated CSR9300 chip
//!   (`enabled`: off by default, `ssid`: `"nactwin"`, `security`: `"open"` or `"wpa2"`,
//!   `passphrase`: test password for WPA2). Changes apply live.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use nac_broadcast::geo::Position;
use nac_gnss::fix::Fix;
use nac_vuc::can::ClusterTheme;
pub use nac_vuc::can::Language;
use nac_vuc::config::Watchdog;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::{error_chain, fsutil};

/// The settings file in the data folder.
pub const FILE: &str = "settings.json";

/// Settings of earlier versions: files that still have them load, and the next save drops them.
const RETIRED: [&str; 1] = ["usb_video"];

/// Where the radio's sound goes for a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RadioSound {
    Speakers,
    Off,
    /// A WAV file.
    Record(PathBuf),
}

/// Errors loading or saving [`Settings`].
#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("{}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}", path.display())]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Custom serde module serialising [`nac_csr::wifi::Network`] directly with validation on load.
mod wifi_serde {
    use nac_csr::wifi::{Network, Security};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "lowercase")]
    enum Mode {
        #[default]
        Open,
        Wpa2,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields, default)]
    struct Wire {
        enabled: bool,
        ssid: String,
        security: Mode,
        #[serde(skip_serializing_if = "String::is_empty")]
        passphrase: String,
    }

    impl Default for Wire {
        fn default() -> Self {
            Self {
                enabled: false,
                ssid: nac_csr::wifi::network::DEFAULT_SSID.to_string(),
                security: Mode::Open,
                passphrase: String::new(),
            }
        }
    }

    pub fn serialize<S: Serializer>(network: &Network, out: S) -> Result<S::Ok, S::Error> {
        let (security, passphrase) = match &network.security {
            Security::Open => (Mode::Open, String::new()),
            Security::Wpa2 { passphrase } => (Mode::Wpa2, passphrase.clone()),
        };
        Wire { enabled: network.enabled, ssid: network.ssid.clone(), security, passphrase }
            .serialize(out)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(data: D) -> Result<Network, D::Error> {
        let raw = Wire::deserialize(data)?;
        let security = match raw.security {
            Mode::Open if !raw.passphrase.is_empty() => {
                return Err(serde::de::Error::custom(
                    "wifi passphrase is only allowed when security is \"wpa2\"",
                ));
            }
            Mode::Open => Security::Open,
            Mode::Wpa2 => Security::Wpa2 { passphrase: raw.passphrase },
        };
        let network = Network { enabled: raw.enabled, ssid: raw.ssid, security };
        network.validate().map_err(serde::de::Error::custom)?;
        Ok(network)
    }
}

/// The persisted user settings stored in `settings.json`.
///
/// Unknown fields are rejected so typos in hand-edited files are caught instead of silently
/// ignored, except for the [`RETIRED`] ones; missing fields take the unit's faithful defaults.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// Show the sidebar when the window has room for it.
    pub show_sidebar: bool,
    /// Whether the serial console laptop is folded down.
    pub laptop_closed: bool,
    /// Follow the steering angle even when the driver lets go of the rim.
    pub turn_steering_wheel: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    /// Approximate city from the IP lookup, cleared by a manual edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place_city: Option<String>,
    /// Request the current outside temperature for the GPS position.
    pub real_weather: bool,
    /// Outside temperature while offline or before the first reading.
    #[serde(deserialize_with = "read_temperature")]
    pub fixed_temperature: i8,
    /// The display language selected for the car.
    #[serde(with = "language_serde")]
    pub language: Language,
    /// Last confirmed instrument cluster theme.
    #[serde(with = "cluster_theme_serde")]
    pub cluster_theme: ClusterTheme,
    #[serde(deserialize_with = "read_climate")]
    pub climate: nac_vuc::can::climate::Climate,
    pub driving_aids: nac_vuc::can::DrivingAids,
    pub vehicle_settings: nac_vuc::can::VehicleSettings,
    pub radio_sound: bool,
    /// Simulated traffic on the roads around Hamburg, reported over RDS-TMC.
    pub road_traffic: bool,
    /// Forward the PC's default microphone while the head unit captures voice input.
    pub use_pc_microphone: bool,
    #[serde(with = "watchdog_serde")]
    pub watchdog: Watchdog,
    pub shutdown_media_evo: bool,
    /// Listen on `0.0.0.0` for the forwarded SSH port instead of `127.0.0.1` only.
    pub expose_ssh_lan: bool,
    /// Adjustment requested by the head unit, relative to the PC's local clock.
    pub clock_offset_minutes: i32,
    /// Only vehicle coding that differs from the emulated car.
    #[serde(skip_serializing_if = "nac_image::factory::Coding::is_empty")]
    pub coding: nac_image::factory::Coding,
    /// Single emulated Wi-Fi network (off by default, saved only when changed from default).
    #[serde(with = "wifi_serde", skip_serializing_if = "nac_csr::wifi::Network::is_default")]
    pub wifi: nac_csr::wifi::Network,
    /// Optional Nominatim-compatible address lookup base URL (defaults to public Nominatim).
    #[serde(
        default,
        deserialize_with = "read_optional_url",
        skip_serializing_if = "Option::is_none"
    )]
    pub geocode_url: Option<String>,
    /// Optional OSRM-compatible car routing base URL (defaults to FOSSGIS OSRM).
    #[serde(
        default,
        deserialize_with = "read_optional_url",
        skip_serializing_if = "Option::is_none"
    )]
    pub route_url: Option<String>,
}

fn read_temperature<'de, D: serde::Deserializer<'de>>(data: D) -> Result<i8, D::Error> {
    let value = i8::deserialize(data)?;
    if !nac_vuc::can::OUTSIDE_TEMPERATURE.contains(&value) {
        return Err(serde::de::Error::custom("outside temperature must be -40 to 87 °C"));
    }
    Ok(value)
}

fn read_climate<'de, D: serde::Deserializer<'de>>(
    data: D,
) -> Result<nac_vuc::can::climate::Climate, D::Error> {
    let climate = nac_vuc::can::climate::Climate::deserialize(data)?;
    if !climate.valid_zones() {
        return Err(serde::de::Error::custom("MONO requires matching temperatures"));
    }
    Ok(climate)
}

fn read_optional_url<'de, D: serde::Deserializer<'de>>(
    data: D,
) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(data)?;
    if let Some(url) = &value {
        let trimmed = url.trim();
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
            || trimmed.len() <= "https://".len()
            || trimmed.chars().any(char::is_whitespace)
        {
            return Err(serde::de::Error::custom(
                "service URL must start with http:// or https://",
            ));
        }
        return Ok(Some(trimmed.to_owned()));
    }
    Ok(None)
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            show_sidebar: false,
            laptop_closed: true,
            turn_steering_wheel: true,
            place: None,
            place_city: None,
            real_weather: true,
            fixed_temperature: nac_vuc::can::Vehicle::default().outside_temperature,
            language: Language::default(),
            cluster_theme: ClusterTheme::default(),
            climate: Default::default(),
            driving_aids: Default::default(),
            vehicle_settings: Default::default(),
            radio_sound: true,
            road_traffic: true,
            use_pc_microphone: true,
            watchdog: Watchdog::Reset,
            shutdown_media_evo: false,
            expose_ssh_lan: false,
            clock_offset_minutes: 0,
            coding: Default::default(),
            wifi: nac_csr::wifi::Network::default(),
            geocode_url: None,
            route_url: None,
        }
    }
}

/// One-run command-line overrides applied on top of [`Settings`] without being saved back to
/// `settings.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    pub place: Option<Place>,
    pub radio_sound: Option<RadioSound>,
    pub watchdog: Option<Watchdog>,
}

/// Resolved settings used when starting a machine (saved settings with any one-run CLI overrides
/// applied).
#[derive(Clone, Debug, PartialEq)]
pub struct EffectiveSettings {
    /// The saved vehicle coding takes effect on the next boot.
    pub coding: nac_image::factory::Coding,
    pub place: Place,
    pub radio_sound: RadioSound,
    /// Whether there is simulated traffic at the start (changes also apply live while running).
    pub road_traffic: bool,
    pub watchdog: Watchdog,
    /// Initial virtual Wi-Fi network configuration (changes also apply live while running).
    pub wifi: nac_csr::wifi::Network,
}

impl Default for EffectiveSettings {
    fn default() -> Self {
        UserSettings::default().effective()
    }
}

/// Unified settings model edited by the sidebar: keeps persisted [`Settings`] separate from
/// one-run CLI [`Overrides`] so saving never leaks CLI overrides into `settings.json`, and
/// refuses to overwrite an unreadable hand-edited file until the user calls [`Self::overwrite`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UserSettings {
    saved: Settings,
    overrides: Overrides,
    read_error: Option<String>,
}

impl UserSettings {
    /// Remember the last lid position across launches.
    pub(crate) fn set_laptop_closed(&mut self, closed: bool) -> bool {
        if self.saved.laptop_closed == closed {
            return false;
        }
        self.saved.laptop_closed = closed;
        true
    }

    /// Remember an explicit sidebar choice across launches.
    pub(crate) fn set_show_sidebar(&mut self, show: bool) {
        self.saved.show_sidebar = show;
    }

    /// Changes only the wheel drawing, leaving the car's direction alone.
    pub(crate) fn set_turn_steering_wheel(&mut self, turn: bool) {
        self.saved.turn_steering_wheel = turn;
    }

    /// Replace the sparse coding overrides for future boots.
    pub fn set_coding(&mut self, coding: nac_image::factory::Coding) -> bool {
        if self.saved.coding == coding {
            return false;
        }
        self.saved.coding = coding;
        true
    }

    pub fn new(saved: Settings, overrides: Overrides) -> Self {
        UserSettings { saved, overrides, read_error: None }
    }

    /// Loads `settings.json` from `data_dir` and applies one-run `overrides`. If the file cannot
    /// be read or parsed, falls back to defaults and records the error in [`Self::read_error`] so
    /// subsequent edits do not clobber the user's file until [`Self::overwrite`] is called.
    pub fn load(data_dir: &Path, overrides: Overrides) -> Self {
        match Settings::load(data_dir) {
            Ok(saved) => UserSettings { saved, overrides, read_error: None },
            Err(err) => {
                let message = error_chain(&err);
                log::error!("{message}");
                // A broken file may contain an opt-out. Do not send even a CLI location. The
                // sidebar has the error and the way out.
                let saved =
                    Settings { real_weather: false, show_sidebar: true, ..Settings::default() };
                UserSettings { saved, overrides, read_error: Some(message) }
            }
        }
    }

    /// Error recorded when `settings.json` failed to load, if any.
    pub fn read_error(&self) -> Option<&str> {
        self.read_error.as_deref()
    }

    /// The settings as persisted in `settings.json` (excluding CLI overrides).
    pub fn saved(&self) -> &Settings {
        &self.saved
    }

    /// One-run command-line overrides currently in effect.
    pub fn overrides(&self) -> &Overrides {
        &self.overrides
    }

    /// Effective settings for launching a machine.
    pub fn effective(&self) -> EffectiveSettings {
        let place = self.overrides.place.or(self.saved.place).unwrap_or(Place::DEFAULT);
        let radio_sound = self.overrides.radio_sound.clone().unwrap_or(if self.saved.radio_sound {
            RadioSound::Speakers
        } else {
            RadioSound::Off
        });
        let watchdog = self.overrides.watchdog.unwrap_or(self.saved.watchdog);
        EffectiveSettings {
            place,
            radio_sound,
            road_traffic: self.saved.road_traffic,
            watchdog,
            coding: self.saved.coding.clone(),
            wifi: self.saved.wifi.clone(),
        }
    }

    /// Records the latest confirmed change, skipping redundant writes.
    pub fn set_cluster_theme(&mut self, theme: ClusterTheme) -> bool {
        if self.saved.cluster_theme == theme {
            return false;
        }
        self.saved.cluster_theme = theme;
        true
    }

    /// Record the changed panel once per confirmation.
    pub(crate) fn set_climate(&mut self, climate: nac_vuc::can::climate::Climate) -> bool {
        if self.saved.climate == climate {
            return false;
        }
        self.saved.climate = climate;
        true
    }

    /// Save both groups in a single transaction. Stop & Start is ignition-local.
    pub fn set_switches(
        &mut self,
        mut aids: nac_vuc::can::DrivingAids,
        settings: nac_vuc::can::VehicleSettings,
    ) -> bool {
        aids.stop_start = true;
        if (self.saved.driving_aids, self.saved.vehicle_settings) == (aids, settings) {
            return false;
        }
        self.saved.driving_aids = aids;
        self.saved.vehicle_settings = settings;
        true
    }

    /// Keeps the manual temperature when real weather is switched back on.
    pub(crate) fn set_weather(&mut self, real: bool, fixed: i8) {
        self.saved.real_weather = real;
        self.saved.fixed_temperature = fixed;
    }

    /// Sets the car's language and returns whether it changed.
    pub fn set_language(&mut self, language: Language) -> bool {
        if self.saved.language == language {
            return false;
        }
        self.saved.language = language;
        true
    }

    /// Updates whether the forwarded SSH port listens on all network interfaces (`0.0.0.0`)
    /// instead of loopback only (`127.0.0.1`). Returns `true` if the persisted setting changed.
    pub fn set_expose_ssh_lan(&mut self, expose: bool) -> bool {
        if self.saved.expose_ssh_lan == expose {
            return false;
        }
        self.saved.expose_ssh_lan = expose;
        true
    }

    /// Updates the persisted virtual Wi-Fi network configuration (rejecting invalid values).
    /// Returns `true` if changed.
    pub fn set_wifi(&mut self, wifi: nac_csr::wifi::Network) -> bool {
        if wifi.validate().is_err() || self.saved.wifi == wifi {
            return false;
        }
        self.saved.wifi = wifi;
        true
    }

    /// Updates the persisted `OPTION_SHUTDOWN_MEDIA_EVO` telecoding flag. Returns `true` if the
    /// persisted setting changed.
    pub fn set_shutdown_media_evo(&mut self, enabled: bool) -> bool {
        if self.saved.shutdown_media_evo == enabled {
            return false;
        }
        self.saved.shutdown_media_evo = enabled;
        true
    }

    /// Returns whether the adjustment to PC local time changed.
    pub fn set_clock_offset(&mut self, minutes: i32) -> bool {
        if self.saved.clock_offset_minutes == minutes {
            return false;
        }
        self.saved.clock_offset_minutes = minutes;
        true
    }

    /// Updates the persisted watchdog setting unless overridden on the command line.
    /// Returns `true` if the persisted setting changed.
    pub fn set_watchdog(&mut self, watchdog: Watchdog) -> bool {
        if self.overrides.watchdog.is_some() || self.saved.watchdog == watchdog {
            return false;
        }
        self.saved.watchdog = watchdog;
        true
    }

    /// Updates the persisted PC microphone toggle. Returns `true` if the setting changed.
    pub fn set_use_pc_microphone(&mut self, enabled: bool) -> bool {
        if self.saved.use_pc_microphone == enabled {
            return false;
        }
        self.saved.use_pc_microphone = enabled;
        true
    }

    /// Updates the persisted radio-sound setting unless overridden on the command line.
    /// Returns `true` if the persisted setting changed.
    pub fn set_radio_sound(&mut self, radio_sound: bool) -> bool {
        if self.overrides.radio_sound.is_some() || self.saved.radio_sound == radio_sound {
            return false;
        }
        self.saved.radio_sound = radio_sound;
        true
    }

    /// Whether the user configured a custom starting place (either saved or via `--place`).
    pub fn has_custom_place(&self) -> bool {
        self.overrides.place.is_some() || self.saved.place.is_some()
    }

    /// Updates the persisted simulated-traffic toggle. Returns `true` if the setting changed.
    pub fn set_road_traffic(&mut self, on: bool) -> bool {
        if self.saved.road_traffic == on {
            return false;
        }
        self.saved.road_traffic = on;
        true
    }

    /// Updates the GPS position and optional city unless overridden on the command line.
    /// Canonicalizes [`Place::DEFAULT`] to `None` so the default place stays omitted in
    /// `settings.json`. Returns `true` if the persisted setting changed.
    pub fn set_place(&mut self, place: Option<Place>, city: Option<String>) -> bool {
        if self.overrides.place.is_some() {
            return false;
        }
        let canonical = place.filter(|p| *p != Place::DEFAULT);
        let city = canonical.and(city);
        if self.saved.place == canonical && self.saved.place_city == city {
            return false;
        }
        self.saved.place = canonical;
        self.saved.place_city = city;
        true
    }

    /// Atomically persists the saved settings (without CLI overrides) to `data_dir/settings.json`.
    /// Does nothing while [`Self::read_error`] is set so a broken hand-edited file is never
    /// overwritten silently.
    pub fn save(&self, data_dir: &Path) -> Result<(), SettingsError> {
        if self.read_error.is_some() {
            return Ok(());
        }
        self.saved.save(data_dir)
    }

    /// Atomically overwrites `data_dir/settings.json` with the current saved settings and clears
    /// [`Self::read_error`] once the write succeeds.
    pub fn overwrite(&mut self, data_dir: &Path) -> Result<(), SettingsError> {
        self.saved.save(data_dir)?;
        self.read_error = None;
        Ok(())
    }
}

/// A validated place on Earth: degrees north and east, metres above sea level.
///
/// Always satisfies [`Fix::is_valid`]; invalid coordinates cannot be constructed or deserialized.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(try_from = "RawPlace")]
pub struct Place {
    latitude: f64,
    longitude: f64,
    altitude: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPlace {
    latitude: f64,
    longitude: f64,
    #[serde(default)]
    altitude: f64,
}

impl TryFrom<RawPlace> for Place {
    type Error = &'static str;

    fn try_from(raw: RawPlace) -> Result<Self, Self::Error> {
        Place::new(raw.latitude, raw.longitude, raw.altitude)
    }
}

impl Place {
    /// Where the car is parked unless told otherwise: where the GNSS receiver puts it without
    /// a host.
    pub const DEFAULT: Place = Place {
        latitude: Fix::PARKED.latitude,
        longitude: Fix::PARKED.longitude,
        altitude: Fix::PARKED.altitude,
    };

    /// Constructs a validated place on Earth.
    pub fn new(latitude: f64, longitude: f64, altitude: f64) -> Result<Self, &'static str> {
        let place = Place { latitude, longitude, altitude };
        if place.parked().is_valid() { Ok(place) } else { Err("the place is not on Earth") }
    }

    /// The place at sea level for `position`.
    pub fn at(position: Position) -> Result<Self, &'static str> {
        Place::new(position.latitude, position.longitude, 0.0)
    }

    pub const fn latitude(&self) -> f64 {
        self.latitude
    }

    pub const fn longitude(&self) -> f64 {
        self.longitude
    }

    pub const fn altitude(&self) -> f64 {
        self.altitude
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

    /// Formats the place for the sidebar input field: `<lat>, <lon>` at sea level, or
    /// `<lat>, <lon>, <alt>` when altitude is non-zero.
    pub fn format_input(&self) -> String {
        if self.altitude == 0.0 {
            format!("{}, {}", self.latitude, self.longitude)
        } else {
            format!("{}, {}, {}", self.latitude, self.longitude, self.altitude)
        }
    }

    /// Parses `<latitude>, <longitude>` or `<latitude>, <longitude>, <altitude>` from user text.
    pub fn parse_input(text: &str) -> Result<Self, String> {
        let mut parts = text.split(',').map(str::trim);
        let invalid = |field: &str| {
            format!("Check {field}. For example, enter {}.", Self::DEFAULT.format_input())
        };
        let mut coordinate =
            |field| parts.next().ok_or_else(|| invalid(field))?.parse().map_err(|_| invalid(field));
        let latitude = coordinate("latitude")?;
        let longitude = coordinate("longitude")?;
        let altitude = parts.next().unwrap_or("0").parse().map_err(|_| invalid("altitude"))?;
        if parts.next().is_some() {
            return Err(format!(
                "Enter latitude, longitude and optional altitude. For example, enter {}.",
                Self::DEFAULT.format_input()
            ));
        }
        Self::new(latitude, longitude, altitude).map_err(|_| {
            if Self::new(latitude, 0.0, 0.0).is_err() {
                invalid("latitude")
            } else if Self::new(0.0, longitude, 0.0).is_err() {
                invalid("longitude")
            } else {
                invalid("altitude")
            }
        })
    }
}

impl Settings {
    /// Reads `settings.json` from `data_dir`; returns defaults when the file does not exist.
    pub fn load(data_dir: &Path) -> Result<Self, SettingsError> {
        let path = data_dir.join(FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => return Err(SettingsError::Io { path, source }),
        };
        let mut settings: Self =
            Self::parse(&text).map_err(|source| SettingsError::Json { path, source })?;
        // A stale label in a hand-edited file must never describe Hamburg or hide a valid place.
        settings.place_city = settings.place_city.filter(|city| {
            settings.place.is_some_and(|p| p != Place::DEFAULT) && crate::location::valid_city(city)
        });
        Ok(settings)
    }

    /// Parses the file's text without its [`RETIRED`] settings.
    fn parse(text: &str) -> serde_json::Result<Self> {
        match serde_json::from_str::<Map<String, Value>>(text) {
            Ok(mut fields) if RETIRED.iter().any(|&key| fields.contains_key(key)) => {
                fields.retain(|key, _| !RETIRED.contains(&key.as_str()));
                serde_json::from_value(Value::Object(fields))
            }
            // Straight from the text, so that an error names its line and column.
            _ => serde_json::from_str(text),
        }
    }

    /// Atomically writes `settings.json` into `data_dir` via a unique temporary file in the same
    /// directory, synced and renamed into place.
    pub fn save(&self, data_dir: &Path) -> Result<(), SettingsError> {
        let path = data_dir.join(FILE);
        let mut json = serde_json::to_string_pretty(self)
            .map_err(|source| SettingsError::Json { path: path.clone(), source })?;
        json.push('\n');
        fs::create_dir_all(data_dir)
            .map_err(|source| SettingsError::Io { path: data_dir.to_owned(), source })?;
        fsutil::write_atomically(&path, |file| file.write_all(json.as_bytes()))
            .map_err(|source| SettingsError::Io { path, source })
    }
}

mod cluster_theme_serde {
    use nac_vuc::can::ClusterTheme;
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(
        theme: &ClusterTheme,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(theme.index())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ClusterTheme, D::Error> {
        ClusterTheme::new(u8::deserialize(deserializer)?)
            .ok_or_else(|| de::Error::custom("cluster theme must be in 1..=8"))
    }
}

/// Stores the display language by its canonical VUC name.
mod language_serde {
    use nac_vuc::can::Language;
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(language: &Language, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(language.name())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Language, D::Error> {
        let name = String::deserialize(deserializer)?;
        Language::from_name(&name)
            .ok_or_else(|| de::Error::custom(format!("unknown display language {name:?}")))
    }
}

/// Serializes and deserializes [`Watchdog`] using its canonical names (`"reset"`, `"log"`).
mod watchdog_serde {
    use nac_vuc::config::Watchdog;
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(watchdog: &Watchdog, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(watchdog.name())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Watchdog, D::Error> {
        let name = String::deserialize(deserializer)?;
        Watchdog::from_name(&name)
            .ok_or_else(|| de::Error::unknown_variant(&name, &["reset", "log"]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join(format!("nactwin-settings-{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_are_read_from_the_data_folder() {
        let dir = temp_dir("read");
        assert_eq!(Settings::load(&dir).unwrap(), Settings::default(), "no file, defaults");
        fs::write(dir.join(FILE), r#"{ "place": { "latitude": 53.55, "longitude": 9.99 } }"#)
            .unwrap();
        let loaded = Settings::load(&dir).unwrap();
        let place = loaded.place.unwrap();
        assert_eq!((place.latitude(), place.longitude(), place.altitude()), (53.55, 9.99, 0.0));
        assert_eq!(loaded.language, Language::German);
        assert_eq!(loaded.cluster_theme.index(), 3);
        assert!(loaded.radio_sound);
        assert_eq!(loaded.watchdog, Watchdog::Reset);

        fs::write(dir.join(FILE), r#"{ "radio_sound": false, "watchdog": "log" }"#).unwrap();
        assert_eq!(
            Settings::load(&dir).unwrap(),
            Settings { radio_sound: false, watchdog: Watchdog::Log, ..Settings::default() }
        );
        fs::remove_dir_all(dir).unwrap();
        assert!(Place::DEFAULT.parked().is_valid());
    }

    #[test]
    fn only_a_changed_climate_panel_needs_saving() {
        let mut user = UserSettings::default();
        let mut panel = user.saved().climate;
        assert!(!user.set_climate(panel));
        panel.rear = !panel.rear;
        assert!(user.set_climate(panel));
        assert!(!user.set_climate(panel));
    }

    #[test]
    fn rejects_split_mono_setpoints() {
        let input = r#"{"climate":{"mono":true,"left":12,"right":13}}"#;
        assert!(serde_json::from_str::<Settings>(input).is_err());
    }

    #[test]
    fn rejects_out_of_range_climate_positions() {
        for input in [r#"{"climate":{"left":22}}"#, r#"{"climate":{"fan":9}}"#] {
            assert!(serde_json::from_str::<Settings>(input).is_err());
        }
    }

    #[test]
    fn disabling_stop_start_alone_never_requests_a_save() {
        let mut user = UserSettings::default();
        let aids = nac_vuc::can::DrivingAids { stop_start: false, ..Default::default() };
        assert!(!user.set_switches(aids, Default::default()));
        assert!(user.saved().driving_aids.stop_start);
    }

    #[test]
    fn clock_adjustment_and_reset_survive_restart() {
        let dir = temp_dir("clock");
        let mut user = UserSettings::default();
        for minutes in [60, -120, 0] {
            assert!(user.set_clock_offset(minutes));
            assert!(!user.set_clock_offset(minutes));
            user.save(&dir).unwrap();
            assert_eq!(Settings::load(&dir).unwrap().clock_offset_minutes, minutes);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn language_changes_survive_a_restart() {
        let dir = temp_dir("language");
        let mut user = UserSettings::default();
        assert!(!user.set_language(Language::German));
        for (language, name) in [
            (Language::English, "english"),
            (Language::French, "french"),
            (Language::German, "german"),
        ] {
            assert!(user.set_language(language));
            user.save(&dir).unwrap();
            let text = fs::read_to_string(dir.join(FILE)).unwrap();
            assert!(text.contains(&format!(r#""language": "{name}""#)));
            user = UserSettings::load(&dir, Overrides::default());
            assert!(user.read_error().is_none());
            assert_eq!(user.saved().language, language);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_invalid_and_unknown_keys_are_rejected() {
        let dir = temp_dir("invalid");
        for bad in [
            r#"{ "fixed_temperature": -41 }"#,
            r#"{ "fixed_temperature": 88 }"#,
            r#"{ "place": { "latitude": 95, "longitude": 0 } }"#,
            r#"{ "place": { "latitude": 50, "longitude": 8, "altitude": 50000 } }"#,
            r#"{ "plaec": {} }"#,
            r#"{ "place": { "latitude": 50, "longitude": 8, "extra": 1 } }"#,
            r#"{ "language": "unknown" }"#,
            r#"{ "cluster_theme": 0 }"#,
            r#"{ "cluster_theme": 9 }"#,
            r#"{ "watchdog": "maybe" }"#,
            r#"{ not valid json"#,
        ] {
            fs::write(dir.join(FILE), bad).unwrap();
            assert!(Settings::load(&dir).is_err(), "expected error for {bad}");
        }
        assert!(Place::new(f64::NAN, 0.0, 0.0).is_err());
        assert!(Place::new(91.0, 0.0, 0.0).is_err());
        assert!(Place::new(50.0, 8.0, 50_000.0).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_writes_pretty_json_atomically_and_replaces_existing_file() {
        let dir = temp_dir("save");
        let first = Settings {
            show_sidebar: false,
            laptop_closed: true,
            turn_steering_wheel: false,
            place: Some(Place::new(53.5511, 9.9937, 12.0).unwrap()),
            place_city: None,
            real_weather: false,
            fixed_temperature: -7,
            language: Language::English,
            cluster_theme: ClusterTheme::new(4).unwrap(),
            vehicle_settings: nac_vuc::can::VehicleSettings {
                mirror_dip: false,
                ..Default::default()
            },
            climate: nac_vuc::can::climate::Climate { rear: false, ..Default::default() },
            driving_aids: nac_vuc::can::DrivingAids { lane_keeping: true, ..Default::default() },
            radio_sound: false,
            road_traffic: false,
            use_pc_microphone: false,
            watchdog: Watchdog::Log,
            shutdown_media_evo: true,
            expose_ssh_lan: true,
            clock_offset_minutes: 60,
            coding: [("demo".into(), "02".into())].into(),
            wifi: nac_csr::wifi::Network::default(),
            geocode_url: Some("http://127.0.0.1:8080/search".into()),
            route_url: Some("http://127.0.0.1:8081/route/v1/driving".into()),
        };
        first.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir).unwrap(), first);
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(text.contains('\n') && text.ends_with('\n'), "hand-editable pretty JSON");
        assert!(text.contains("\"watchdog\": \"log\""));

        // Overwriting an existing settings.json must succeed cleanly (including on Windows)
        // and leave no temporary files behind.
        let second = Settings::default();
        second.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir).unwrap(), second);
        let text = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!text.contains("\"place\""), "default place is omitted when unset");

        let entries: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "only settings.json remains, no .tmp leftovers");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_json_with_the_removed_usb_video_setting_still_loads() {
        let dir = temp_dir("removed_usb_video");
        fs::write(dir.join(FILE), r#"{ "language": "english", "usb_video": true }"#).unwrap();
        let loaded = Settings::load(&dir).unwrap();
        assert_eq!(loaded, Settings { language: Language::English, ..Settings::default() });
        loaded.save(&dir).unwrap();
        assert!(!fs::read_to_string(dir.join(FILE)).unwrap().contains("usb_video"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cli_overrides_apply_for_one_run_without_persisting_to_settings_json() {
        let dir = temp_dir("overrides");
        let saved = Settings {
            place: Some(Place::new(48.137, 11.576, 519.0).unwrap()),
            ..Settings::default()
        };
        saved.save(&dir).unwrap();

        let hamburg = Place::at(Position::new(53.55, 9.99)).unwrap();
        let overrides = Overrides {
            place: Some(hamburg),
            radio_sound: Some(RadioSound::Record("out.wav".into())),
            watchdog: None,
        };
        let mut user = UserSettings::load(&dir, overrides);
        assert!(user.read_error().is_none());
        assert_eq!(user.effective().place, hamburg);
        assert_eq!(user.effective().radio_sound, RadioSound::Record("out.wav".into()));
        assert_eq!(user.effective().watchdog, Watchdog::Reset);

        // Editing an overridden setting is ignored; editing a non-overridden setting saves ONLY
        // the persisted settings without leaking CLI overrides to disk.
        assert!(!user.set_radio_sound(false));
        assert!(!user.set_place(None, None));
        assert!(user.set_watchdog(Watchdog::Log));
        assert!(user.set_shutdown_media_evo(true));
        user.save(&dir).unwrap();

        let reloaded = Settings::load(&dir).unwrap();
        assert_eq!(reloaded.watchdog, Watchdog::Log);
        assert!(reloaded.shutdown_media_evo);
        assert_eq!(reloaded.place, saved.place, "CLI --place was not saved");
        assert!(reloaded.radio_sound, "CLI --radio-sound was not saved");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn real_weather_defaults_on_only_when_settings_can_be_read_or_are_absent() {
        let dir = temp_dir("weather-default");
        let overrides =
            Overrides { place: Some(Place::new(1.0, 2.0, 0.0).unwrap()), ..Overrides::default() };
        assert!(UserSettings::load(&dir, overrides.clone()).saved().real_weather);
        let broken = r#"{ "real_weather": false, "watcdhog": "log" }"#;
        fs::write(dir.join(FILE), broken).unwrap();

        assert!(!UserSettings::load(&dir, overrides).saved().real_weather);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn user_settings_refuses_to_save_over_unreadable_file_until_overwrite() {
        let dir = temp_dir("read-error");
        let broken = r#"{ "watcdhog": "log" }"#;
        fs::write(dir.join(FILE), broken).unwrap();

        let mut user = UserSettings::load(&dir, Overrides::default());
        assert!(user.read_error().is_some());
        assert!(user.set_watchdog(Watchdog::Log));
        user.save(&dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), broken);

        user.overwrite(&dir).unwrap();
        assert!(user.read_error().is_none());
        assert_eq!(Settings::load(&dir).unwrap().watchdog, Watchdog::Log);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn place_input_parses_and_formats_coordinates_with_optional_altitude() {
        let sea_level = Place::parse_input("53.5511, 9.9937").unwrap();
        assert_eq!(sea_level, Place::new(53.5511, 9.9937, 0.0).unwrap());
        assert_eq!(sea_level.format_input(), "53.5511, 9.9937");

        let with_alt = Place::parse_input("53.5531, 9.9925, 8").unwrap();
        assert_eq!(with_alt, Place::DEFAULT);
        assert_eq!(with_alt.format_input(), "53.5531, 9.9925, 8");

        for bad in
            ["", "50.11", "95, 8", "50, 200", "50, 8, 99999", "NaN, 8", "50, 8, inf", "1,2,3,4"]
        {
            assert!(Place::parse_input(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn place_errors_name_the_coordinate_and_give_an_example() {
        for (text, field) in [
            ("bad, 5", "latitude"),
            ("NaN, 5", "latitude"),
            ("53", "longitude"),
            ("53, 200", "longitude"),
            ("53, 9, inf", "altitude"),
        ] {
            let message = Place::parse_input(text).unwrap_err();
            assert!(message.contains(field) && message.contains("53.5531, 9.9925"));
        }
    }

    #[test]
    fn orphan_or_invalid_city_labels_are_discarded_on_load() {
        let dir = temp_dir("invalid-city");
        let mut saved = Settings { place_city: Some("Munich".into()), ..Settings::default() };
        saved.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir).unwrap().place_city, None);
        saved.place = Some(Place::new(48.1, 11.6, 0.0).unwrap());
        for city in [" ".into(), "X\nY".into(), "a".repeat(129)] {
            saved.place_city = Some(city);
            saved.save(&dir).unwrap();
            let loaded = Settings::load(&dir).unwrap();
            assert_eq!(loaded.place_city, None);
            assert_eq!(loaded.place, saved.place);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_ip_location_survives_reload() {
        let dir = temp_dir("ip-place");
        let place = Place::new(48.1, 11.6, 0.0).unwrap();
        let mut user = UserSettings::default();
        assert!(user.set_place(Some(place), Some("Munich".into())));
        user.save(&dir).unwrap();

        let user = UserSettings::load(&dir, Overrides::default());
        assert_eq!(user.effective().place, place);
        assert_eq!(user.saved().place_city.as_deref(), Some("Munich"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn setting_the_same_position_manually_clears_the_city() {
        let mut user = UserSettings::default();
        let place = Place::new(48.1, 11.6, 0.0).unwrap();
        user.set_place(Some(place), Some("Munich".into()));
        assert!(user.set_place(Some(place), None));
        assert_eq!(user.saved().place_city, None);
    }

    #[test]
    fn resetting_the_ip_position_restores_hamburg_without_a_city_label() {
        let mut user = UserSettings::default();
        let place = Place::new(48.1, 11.6, 0.0).unwrap();
        assert!(user.set_place(Some(place), Some("Munich".into())));
        assert!(user.set_place(None, None));
        assert_eq!(user.effective().place, Place::DEFAULT);
        assert_eq!(user.saved().place_city, None);
    }

    #[test]
    fn setting_the_default_place_canonicalizes_to_none() {
        let mut user = UserSettings::default();
        assert!(!user.set_place(Some(Place::DEFAULT), None), "already default");
        assert_eq!(user.saved().place, None);

        let hamburg = Place::at(Position::new(53.5511, 9.9937)).unwrap();
        assert!(user.set_place(Some(hamburg), None));
        assert_eq!(user.saved().place, Some(hamburg));

        assert!(user.set_place(Some(Place::DEFAULT), None));
        assert_eq!(user.saved().place, None, "default place stays omitted when saved");
    }

    #[test]
    fn wifi_settings_default_off_omitted_and_round_trip_wpa2() {
        let dir = temp_dir("wifi-settings");
        let default = Settings::default();
        default.save(&dir).unwrap();
        let raw = fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!raw.contains("\"wifi\""), "default wifi stays omitted from settings.json");
        assert!(!default.wifi.enabled);
        assert_eq!(default.wifi.ssid, "nactwin");
        assert_eq!(default.wifi.security, nac_csr::wifi::Security::Open);

        let mut user = UserSettings::default();
        let wpa2 = nac_csr::wifi::Network {
            enabled: true,
            ssid: "TestNet".into(),
            security: nac_csr::wifi::Security::Wpa2 { passphrase: "example-passphrase".into() },
        };
        assert!(user.set_wifi(wpa2.clone()));
        assert!(!user.set_wifi(wpa2.clone()), "no-op when unchanged");
        user.save(&dir).unwrap();

        let reloaded = Settings::load(&dir).unwrap();
        assert_eq!(reloaded.wifi, wpa2);
        assert_eq!(user.effective().wifi, wpa2);

        // Hand-edited invalid wifi settings fail to parse cleanly instead of silently loading.
        for bad in [
            r#"{ "wifi": { "enabled": true, "ssid": "", "security": "open" } }"#,
            r#"{ "wifi": { "enabled": true, "ssid": "nactwin", "security": "wpa2", "passphrase": "short" } }"#,
            r#"{ "wifi": { "enabled": false, "ssid": "nactwin", "security": "open", "passphrase": "leftover" } }"#,
        ] {
            fs::write(dir.join(FILE), bad).unwrap();
            assert!(Settings::load(&dir).is_err(), "expected error for {bad}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
