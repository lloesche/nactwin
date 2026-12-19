//! The VUC's settings from the host, which the emulated VUC reads at its start.
//!
//! The host writes them into the guest as a file ([`VucConfig::text`]) before the machine
//! starts; `nac-vucd` reads it ([`VucConfig::parse`]). A line is a setting, `<name> <value>`;
//! settings it doesn't know are ignored, missing ones keep their defaults.
//!
//! | Line | Meaning |
//! |---|---|
//! | `watchdog reset` | a stopped lifesign resets the head unit, as the real VUC does (the default) |
//! | `watchdog log` | a stopped lifesign is only logged and reported to the host: for test boots where the guest may be starved of CPU and would be reset by mistake |
//! | `utc-offset <seconds>` | signed offset from UTC to the car's local wall-clock time (e.g. `3600` for UTC+1, `-18000` for UTC-5); absent defaults to UTC on the guest |

use std::fmt::{self, Write};

/// Maximum accepted magnitude of a UTC offset in seconds (±24 hours).
pub const MAX_UTC_OFFSET_SECS: i32 = 86_400;

/// What the VUC does when the head unit's lifesign stops (see [`crate::lifesign`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Watchdog {
    /// It resets the SoC, as on the unit.
    #[default]
    Reset,
    /// It logs that it would reset the SoC, and carries on.
    Log,
}

impl Watchdog {
    pub fn name(self) -> &'static str {
        match self {
            Watchdog::Reset => "reset",
            Watchdog::Log => "log",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "reset" => Some(Watchdog::Reset),
            "log" => Some(Watchdog::Log),
            _ => None,
        }
    }
}

impl fmt::Display for Watchdog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The VUC's settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VucConfig {
    pub watchdog: Watchdog,
    /// Signed offset in seconds from UTC to the car's local wall-clock time (`0` = UTC).
    /// Must lie within `±MAX_UTC_OFFSET_SECS` for [`Self::parse`] to accept it.
    pub utc_offset: i32,
}

impl VucConfig {
    /// The settings as the file's text.
    pub fn text(&self) -> String {
        let mut out = format!("watchdog {}\n", self.watchdog);
        if self.utc_offset != 0 {
            let _ = writeln!(out, "utc-offset {}", self.utc_offset);
        }
        out
    }

    /// The settings in `text`; an error names a line with a value it doesn't take.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut config = Self::default();
        for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let (key, value) = line
                .split_once(char::is_whitespace)
                .map_or((line, None), |(k, v)| (k, Some(v.trim())));
            match (key, value) {
                ("watchdog", Some(value)) => {
                    config.watchdog = Watchdog::from_name(value)
                        .ok_or_else(|| format!("{line:?}: watchdog reset or log"))?;
                }
                ("utc-offset", Some(value)) => {
                    let secs: i32 = value
                        .parse()
                        .map_err(|_| format!("{line:?}: utc-offset expects signed seconds"))?;
                    if !(-MAX_UTC_OFFSET_SECS..=MAX_UTC_OFFSET_SECS).contains(&secs) {
                        return Err(format!(
                            "{line:?}: utc-offset must be within +/-{MAX_UTC_OFFSET_SECS} s"
                        ));
                    }
                    config.utc_offset = secs;
                }
                ("watchdog" | "utc-offset", None) => {
                    return Err(format!("{line:?}: missing value"));
                }
                _ => {}
            }
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_their_file() {
        for watchdog in [Watchdog::Reset, Watchdog::Log] {
            for utc_offset in [0, 3600, -18_000, 19_800, MAX_UTC_OFFSET_SECS, -MAX_UTC_OFFSET_SECS]
            {
                let config = VucConfig { watchdog, utc_offset };
                assert_eq!(VucConfig::parse(&config.text()), Ok(config));
            }
        }
        assert_eq!(VucConfig { watchdog: Watchdog::Log, utc_offset: 0 }.text(), "watchdog log\n");
        assert_eq!(
            VucConfig { watchdog: Watchdog::Reset, utc_offset: 7200 }.text(),
            "watchdog reset\nutc-offset 7200\n"
        );
        assert_eq!(
            VucConfig::parse("watchdog reset\nutc-offset 0\n"),
            Ok(VucConfig { watchdog: Watchdog::Reset, utc_offset: 0 })
        );
        assert_eq!(
            VucConfig::parse("watchdog\tlog\nutc-offset\t  3600\n"),
            Ok(VucConfig { watchdog: Watchdog::Log, utc_offset: 3600 })
        );
    }

    #[test]
    fn the_watchdog_resets_unless_told_otherwise() {
        assert_eq!(
            VucConfig::parse(""),
            Ok(VucConfig { watchdog: Watchdog::Reset, utc_offset: 0 })
        );
        assert_eq!(VucConfig::parse("speed fast\n"), Ok(VucConfig::default()), "unknown");
        assert!(VucConfig::parse("watchdog maybe\n").is_err());
        assert!(VucConfig::parse("watchdog\n").is_err());
        assert!(VucConfig::parse("utc-offset\n").is_err());
        assert!(VucConfig::parse("utc-offset soon\n").is_err());
        assert!(VucConfig::parse("utc-offset 86401\n").is_err());
        assert!(VucConfig::parse("utc-offset -86401\n").is_err());
    }
}
