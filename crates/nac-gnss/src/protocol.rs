//! The position link: where the host puts the emulated car.
//!
//! Text lines framed by [`nac_link`], a keyword and its arguments separated by single spaces.
//! Each side says `hello <version>` (this is version [`VERSION`]): the host when it connects,
//! the guest when it starts and in answer to the host's. Lines a side doesn't know are ignored.
//!
//! | From | Line | Meaning |
//! |---|---|---|
//! | both | `hello 1` | the link is up |
//! | host | `time <seconds> <milliseconds>` | the host's true UTC wall clock since the Unix epoch, so GPS time stays on UTC even when the firmware adjusts the guest's clock to local time |
//! | host | `fix <lat> <lon> <alt> <speed> <course>` | the car is here: degrees north and east, metres above sea level, m/s over ground, degrees from north |
//! | host | `blind <lat> <lon> <alt> <speed> <course>` | the sky is hidden (e.g. a tunnel): the receiver tracks nothing (no fix, 0 SVs, UTC keeps running), while the inertial sensors keep feeling the car's live motion |
//! | guest | `receiver <state>` | the receiver module is in `reset`, in its `boot-loader`, `hibernating` or `running` |
//!
//! The receiver reports the last fix every second, until the next. Without a host it reports
//! a car parked in Germany ([`Fix::PARKED`]). A host feeds a route by sending fixes as the car
//! moves along it; the inertial sensors follow the motion between them, and keep it while the
//! sky is hidden (the dead reckoning's case).

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::fix::Fix;
use crate::receiver::Power;

/// Sub-second millisecond limit (`10^3`).
const MILLIS_PER_SEC: u32 = 1_000;
/// Latest Unix timestamp accepted on the position link (`9999-12-31T23:59:59Z`), keeping wire
/// parsing identical across Windows (`FILETIME`) and Linux (`timespec`) and leaving ample headroom
/// for schedule arithmetic and four-digit UTC years.
const MAX_TIME_SECS: u64 = 253_402_300_799;

/// The protocol version this crate speaks.
pub const VERSION: u32 = 1;

/// A message from the host.
#[derive(Clone, Debug, PartialEq)]
pub enum HostMessage {
    Hello {
        version: u32,
    },
    /// The host's true UTC wall clock.
    Time(SystemTime),
    /// Where the car is, under an open sky.
    Fix(Fix),
    /// Where the car is while the sky is hidden: GNSS reports no fix (0 SVs, UTC running),
    /// while the inertial sensors keep feeling live motion.
    BlindFix(Fix),
}

/// A message from the guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestMessage {
    Hello { version: u32 },
    Receiver(Power),
}

/// A line that names a known message but doesn't fit it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("malformed message {line:?}")]
pub struct MalformedMessage {
    pub line: String,
}

impl fmt::Display for HostMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostMessage::Hello { version } => write!(f, "hello {version}"),
            HostMessage::Time(utc) => {
                let since = utc.duration_since(UNIX_EPOCH).unwrap_or_default();
                write!(f, "time {} {}", since.as_secs(), since.subsec_millis())
            }
            HostMessage::Fix(fix) => write_fix(f, "fix", fix),
            HostMessage::BlindFix(fix) => write_fix(f, "blind", fix),
        }
    }
}

impl fmt::Display for GuestMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestMessage::Hello { version } => write!(f, "hello {version}"),
            GuestMessage::Receiver(power) => write!(f, "receiver {power}"),
        }
    }
}

impl HostMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let malformed = || MalformedMessage { line: line.to_owned() };
        let words: Vec<&str> = line.split(' ').collect();
        match words[..] {
            ["hello", version] => {
                Ok(Some(HostMessage::Hello { version: version.parse().map_err(|_| malformed())? }))
            }
            ["time", seconds, millis] => {
                let seconds: u64 = seconds.parse().map_err(|_| malformed())?;
                let millis: u32 = millis.parse().map_err(|_| malformed())?;
                if seconds > MAX_TIME_SECS || millis >= MILLIS_PER_SEC {
                    return Err(malformed());
                }
                let utc = UNIX_EPOCH
                    .checked_add(Duration::new(seconds, millis * 1_000_000))
                    .ok_or_else(malformed)?;
                Ok(Some(HostMessage::Time(utc)))
            }
            ["fix", latitude, longitude, altitude, speed, course] => {
                let fix = parse_fix(latitude, longitude, altitude, speed, course, malformed)?;
                Ok(Some(HostMessage::Fix(fix)))
            }
            ["blind", latitude, longitude, altitude, speed, course] => {
                let fix = parse_fix(latitude, longitude, altitude, speed, course, malformed)?;
                Ok(Some(HostMessage::BlindFix(fix)))
            }
            ["hello" | "time" | "fix" | "blind", ..] => Err(malformed()),
            _ => Ok(None),
        }
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

impl GuestMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let malformed = || MalformedMessage { line: line.to_owned() };
        match line.split(' ').collect::<Vec<_>>()[..] {
            ["hello", version] => version
                .parse()
                .map(|version| Some(GuestMessage::Hello { version }))
                .map_err(|_| malformed()),
            ["receiver", state] => {
                Ok(Some(GuestMessage::Receiver(state.parse().map_err(|()| malformed())?)))
            }
            ["hello" | "receiver", ..] => Err(malformed()),
            _ => Ok(None),
        }
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

fn write_fix(f: &mut fmt::Formatter<'_>, tag: &str, fix: &Fix) -> fmt::Result {
    let Fix { latitude, longitude, altitude, speed, course } = *fix;
    // `Fix::is_valid()` requires `0.0..360.0`; round via `course_centidegrees` so
    // values in `[359.995, 360.0)` wrap to `0.00` instead of formatting as `360.00`.
    let course = if (0.0..360.0).contains(&course) {
        f64::from(fix.course_centidegrees()) / 100.0
    } else {
        course
    };
    write!(f, "{tag} {latitude:.7} {longitude:.7} {altitude:.2} {speed:.2} {course:.2}")
}

fn parse_fix(
    latitude: &str,
    longitude: &str,
    altitude: &str,
    speed: &str,
    course: &str,
    malformed: impl Fn() -> MalformedMessage,
) -> Result<Fix, MalformedMessage> {
    let number = |word: &str| word.parse::<f64>().map_err(|_| malformed());
    let fix = Fix {
        latitude: number(latitude)?,
        longitude: number(longitude)?,
        altitude: number(altitude)?,
        speed: number(speed)?,
        course: number(course)?,
    };
    if fix.is_valid() { Ok(fix) } else { Err(malformed()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let moving = Fix { speed: 13.89, course: 271.5, ..Fix::PARKED };
        let sample_time = UNIX_EPOCH + Duration::from_millis(1_797_700_000_123);
        let max_time = UNIX_EPOCH + Duration::new(MAX_TIME_SECS, 999 * 1_000_000);
        for message in [
            HostMessage::Hello { version: VERSION },
            HostMessage::Time(sample_time),
            HostMessage::Time(max_time),
            HostMessage::Fix(moving),
            HostMessage::BlindFix(moving),
        ] {
            assert_eq!(HostMessage::parse(message.line().trim_end()), Ok(Some(message)));
        }
        assert_eq!(HostMessage::Time(sample_time).to_string(), "time 1797700000 123");
        assert_eq!(
            HostMessage::Fix(Fix::PARKED).to_string(),
            "fix 53.5531000 9.9925000 8.00 0.00 0.00"
        );
        let near_north = Fix { course: 359.999, ..moving };
        let line = HostMessage::Fix(near_north).line();
        assert!(line.trim_end().ends_with(" 0.00"), "359.999 wraps to 0.00: {line:?}");
        assert_eq!(
            HostMessage::parse(line.trim_end()),
            Ok(Some(HostMessage::Fix(Fix { course: 0.0, ..moving })))
        );
        for message in
            [GuestMessage::Hello { version: VERSION }, GuestMessage::Receiver(Power::BootLoader)]
        {
            assert_eq!(GuestMessage::parse(message.line().trim_end()), Ok(Some(message)));
        }
        assert_eq!(GuestMessage::Receiver(Power::Running).to_string(), "receiver running");
    }

    #[test]
    fn unknown_lines_are_ignored_and_malformed_ones_reported() {
        assert_eq!(HostMessage::parse("touch 0:1,1"), Ok(None));
        assert_eq!(GuestMessage::parse("mode user-on"), Ok(None));
        for line in [
            "fix 50 8 100 0",
            "fix 91 8 100 0 0",
            "fix 50 8 100 0 360",
            "fix 50 8 100 -1 0",
            "fix north 8 100 0 0",
            "blind 1 2",
            "hello",
            "time",
            "time 100",
            "time 100 1000",
            "time -1 0",
            "time 253402300800 0",
            "time 9223372036854775807 0",
            "time 18446744073709551615 0",
            "time 100 0 extra",
        ] {
            assert!(HostMessage::parse(line).is_err(), "{line}");
        }
        assert!(GuestMessage::parse("receiver sleeping").is_err());
    }
}
