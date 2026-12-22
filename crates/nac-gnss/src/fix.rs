//! Where the receiver is, and when: the position it reports and GPS time.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A position and motion, as a receiver's navigation solution reports them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    /// Degrees, north positive.
    pub latitude: f64,
    /// Degrees, east positive.
    pub longitude: f64,
    /// Metres above mean sea level.
    pub altitude: f64,
    /// Speed over ground, m/s.
    pub speed: f64,
    /// Course over ground, degrees clockwise from true north.
    pub course: f64,
}

impl Fix {
    /// A car parked in Germany: at Hamburg's Jungfernstieg, by the Inner Alster.
    pub const PARKED: Fix =
        Fix { latitude: 53.553_1, longitude: 9.992_5, altitude: 8.0, speed: 0.0, course: 0.0 };

    /// Whether the fix is a position on Earth with a plausible motion.
    pub fn is_valid(&self) -> bool {
        (-90.0..=90.0).contains(&self.latitude)
            && (-180.0..=180.0).contains(&self.longitude)
            && (-1000.0..=20_000.0).contains(&self.altitude)
            && (0.0..=200.0).contains(&self.speed)
            && (0.0..360.0).contains(&self.course)
    }

    /// Course rounded to hundredths of a degree in `0..36_000`, wrapping values in
    /// `[359.995, 360.0)` to `0` so text and SiRF OSP encodings stay strictly below `360°`.
    pub fn course_centidegrees(&self) -> u16 {
        if !self.course.is_finite() {
            return 0;
        }
        ((self.course.rem_euclid(360.0) * 100.0).round() as u32 % 36_000) as u16
    }
}

/// The geoid's height above the WGS84 ellipsoid, in metres: an approximation for central
/// Europe, where the emulated car lives (the receiver reports both altitudes).
pub const GEOID_SEPARATION_M: f64 = 47.0;

/// GPS time: weeks and the time within the week since the GPS epoch (1980-01-06).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpsTime {
    /// The week number, not wrapped at 1024.
    pub week: u16,
    /// Milliseconds into the week.
    pub tow_ms: u32,
}

/// GPS time runs ahead of UTC by the leap seconds since 1980.
pub const LEAP_SECONDS: u8 = 18;

/// The GPS epoch as a Unix time.
const GPS_EPOCH_UNIX: u64 = 315_964_800;
const WEEK_SECONDS: u64 = 7 * 24 * 3600;

impl GpsTime {
    /// The GPS time of the UTC instant `utc`.
    pub fn from_utc(utc: SystemTime) -> GpsTime {
        let unix = utc.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        let gps_ms = (unix.as_millis() as u64)
            .saturating_sub(GPS_EPOCH_UNIX * 1000)
            .saturating_add(u64::from(LEAP_SECONDS) * 1000);
        GpsTime {
            week: (gps_ms / (WEEK_SECONDS * 1000)) as u16,
            tow_ms: (gps_ms % (WEEK_SECONDS * 1000)) as u32,
        }
    }
}

/// A UTC date and time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UtcTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    /// Milliseconds into the minute.
    pub millisecond: u16,
}

impl UtcTime {
    pub fn from_system(utc: SystemTime) -> UtcTime {
        let unix = utc.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        let days = unix.as_secs() / 86_400;
        let of_day = unix.as_secs() % 86_400;
        let (year, month, day) = civil_from_days(days as i64);
        UtcTime {
            year: year as u16,
            month,
            day,
            hour: (of_day / 3600) as u8,
            minute: (of_day / 60 % 60) as u8,
            millisecond: ((of_day % 60) * 1000) as u16 + unix.subsec_millis() as u16,
        }
    }
}

/// The proleptic Gregorian date of a day count since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(unix_seconds: u64, millis: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(unix_seconds) + Duration::from_millis(millis)
    }

    #[test]
    fn gps_time_counts_weeks_from_1980_with_leap_seconds() {
        // 2026-12-17 22:00:00 UTC.
        let time = GpsTime::from_utc(at(1_797_544_800, 250));
        assert_eq!(time.week, 2449);
        // Thursday 22:00:18.250 GPS: 4 days, 22 hours, 18.25 s into the week.
        assert_eq!(time.tow_ms, ((4 * 24 + 22) * 3600 + 18) * 1000 + 250);
    }

    #[test]
    fn utc_time_is_the_calendar_date() {
        assert_eq!(
            UtcTime::from_system(at(1_797_544_800 + 59, 7)),
            UtcTime { year: 2026, month: 12, day: 17, hour: 22, minute: 0, millisecond: 59_007 }
        );
        assert_eq!(UtcTime::from_system(at(951_782_400, 0)).day, 29); // 2000-02-29
    }

    #[test]
    fn the_parked_car_is_a_valid_fix_and_nonsense_is_not() {
        assert!(Fix::PARKED.is_valid());
        assert!(!Fix { latitude: 91.0, ..Fix::PARKED }.is_valid());
        assert!(!Fix { course: 360.0, ..Fix::PARKED }.is_valid());
        assert!(!Fix { speed: f64::NAN, ..Fix::PARKED }.is_valid());
    }
}
