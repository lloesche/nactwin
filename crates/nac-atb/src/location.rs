//! NMEA `$GPRMC` sentence formatting for `atb/location`.
//!
//! The real telematics box has its own GNSS receiver and publishes an NMEA `$GPRMC` sentence on
//! `atb/location` once a second. In the emulator the box has no separate position source: it
//! formats the car's emulated [`Fix`] (supplied by its owner, validated once by the caller),
//! timestamped with the host's UTC clock via [`UtcTime`].

use std::fmt::Write as _;
use std::time::SystemTime;

use nac_gnss::fix::{Fix, UtcTime};

/// Conversion from metres per second to knots (1 international knot = 1852 m / 3600 s).
const MPS_TO_KNOTS: f64 = 3600.0 / 1852.0;

/// Formats a validated [`Fix`] as an NMEA 0183 `$GPRMC` sentence with an autonomous fix
/// (`A`/`A`) for `utc`, matching the car's field layout (`ddmmyy,,A*HH`).
///
/// Callers must pass a fix satisfying [`Fix::is_valid`].
pub fn gprmc(fix: Fix, utc: SystemTime) -> String {
    let now = UtcTime::from_system(utc);
    let second = now.millisecond / 1000;
    let (lat_deg, lat_min, lat_frac) = dm_hundred_thousandths(fix.latitude.abs());
    let ns = if fix.latitude < 0.0 { 'S' } else { 'N' };
    let (lon_deg, lon_min, lon_frac) = dm_hundred_thousandths(fix.longitude.abs());
    let ew = if fix.longitude < 0.0 { 'W' } else { 'E' };
    let knots_tenths = (fix.speed * MPS_TO_KNOTS * 10.0).round() as u32;
    let course_tenths = (fix.course * 10.0).round() as u32 % 3600;

    let mut body = String::with_capacity(80);
    let _ = write!(
        body,
        "GPRMC,{:02}{:02}{second:02}.000,A,\
         {lat_deg:02}{lat_min:02}.{lat_frac:05},{ns},\
         {lon_deg:03}{lon_min:02}.{lon_frac:05},{ew},\
         {}.{},{}.{},{:02}{:02}{:02},,A",
        now.hour,
        now.minute,
        knots_tenths / 10,
        knots_tenths % 10,
        course_tenths / 10,
        course_tenths % 10,
        now.day,
        now.month,
        now.year % 100,
    );
    let checksum = body.bytes().fold(0u8, |acc, b| acc ^ b);
    format!("${body}*{checksum:02X}")
}

/// Converts a non-negative angle in decimal degrees into `(degrees, whole_minutes, frac_1e5)`
/// using integer rounding so minutes never round to `60.00000`.
fn dm_hundred_thousandths(abs_degrees: f64) -> (u32, u32, u32) {
    let total = (abs_degrees * 60.0 * 100_000.0).round() as u64;
    let degrees = (total / 6_000_000) as u32;
    let rem = (total % 6_000_000) as u32;
    (degrees, rem / 100_000, rem % 100_000)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    fn at(unix_seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(unix_seconds)
    }

    fn verify_nmea_checksum(sentence: &str) {
        let rest = sentence.strip_prefix('$').expect("leading $");
        let (body, hex) = rest.split_once('*').expect("checksum separator");
        let expected = body.bytes().fold(0u8, |acc, b| acc ^ b);
        assert_eq!(hex, format!("{expected:02X}"), "bad checksum in {sentence}");
    }

    #[test]
    fn formats_parked_hamburg_gprmc_with_valid_fix() {
        // 2026-12-20 12:34:56 UTC
        let sentence = gprmc(Fix::PARKED, at(1_797_770_096));
        verify_nmea_checksum(&sentence);
        assert!(
            sentence
                .starts_with("$GPRMC,123456.000,A,5333.18600,N,00959.55000,E,0.0,0.0,201226,,A*"),
            "{sentence}"
        );
    }

    #[test]
    fn formats_southern_western_moving_fix_and_leap_day() {
        // 2000-02-29 00:05:09 UTC
        let fix = Fix {
            latitude: -33.868_8,
            longitude: -151.209_3,
            altitude: 0.0,
            speed: 10.0,
            course: 275.4,
        };
        let sentence = gprmc(fix, at(951_782_709));
        verify_nmea_checksum(&sentence);
        // 10.0 m/s = 19.438... knots -> 19.4; 33.8688 -> 33°52.12800' S; 151.2093 -> 151°12.55800' W.
        assert!(
            sentence.starts_with(
                "$GPRMC,000509.000,A,3352.12800,S,15112.55800,W,19.4,275.4,290200,,A*"
            ),
            "{sentence}"
        );
    }

    #[test]
    fn rounding_near_whole_degree_carries_into_degrees_instead_of_sixty_minutes() {
        let fix = Fix {
            latitude: 53.999_999_99,
            longitude: 9.999_999_99,
            altitude: 0.0,
            speed: 0.0,
            course: 359.99,
        };
        let sentence = gprmc(fix, at(1_797_770_096));
        verify_nmea_checksum(&sentence);
        assert!(sentence.contains(",5400.00000,N,01000.00000,E,0.0,0.0,"), "{sentence}");
    }
}
