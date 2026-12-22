//! The stations on air around the emulated unit: what reaches its antenna.
//!
//! A station list is text, one station a line: its frequency (FM in MHz, `87.6`; AM in kHz,
//! `1440`), optionally its level at the antenna (dBµV, default [`DEFAULT_LEVEL`]) and its
//! multipath (0–100 %, default [`DEFAULT_MULTIPATH`]); then, for FM, its RDS: programme
//! identification (hex), programme type (optionally followed by TP), programme service name,
//! radio text, alternative frequencies (MHz, separated by spaces) and traffic (event location
//! extent +/-, messages separated by commas). Fields are separated by `|`, those after the name
//! optional. Blank lines and lines starting with `#` are skipped.
//!
//! ```text
//! # frequency level multipath | PI   | PTY  | name    | radio text                     | AF        | traffic
//! 87.6        50    5         | F201 | 10 TP | TWIN FM | nactwin, the virtual head unit | 88.1 99.9 | 401 12377 2 +
//! 1440        42
//! ```
//!
//! The same lines carry the stations over the radio link ([`crate::link`]).

use std::fmt;

use crate::rds::{Direction, Programme, Traffic};

/// The list the emulated unit receives unless told otherwise.
pub const DEFAULT: &str = "\
# frequency | PI   | PTY | name     | radio text
87.6        | F201 | 10  | TWIN FM  | nactwin - a digital twin of the NAC head unit
91.3        | F202 | 1   | NEWS 24  | News, weather and traffic around the clock
95.8        | F203 | 7   | CLASSIC  | Classical music all day
99.9        | F204 | 10  | POP HITS | Today's hits and yesterday's favourites
104.3       | F205 | 11  | ROCK     | The best rock, nonstop
1440
";

/// A station's level at the antenna where the list doesn't say (dBµV): a good, local signal.
pub const DEFAULT_LEVEL: f32 = 50.0;
/// Its multipath where the list doesn't say (%): an open road.
pub const DEFAULT_MULTIPATH: u8 = 5;

/// The band a frequency is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    Fm,
    Am,
}

/// FM frequencies lie above this, AM ones below (kHz).
const FM_FROM_KHZ: u32 = 30_000;

impl Band {
    pub fn of(khz: u32) -> Self {
        if khz >= FM_FROM_KHZ { Band::Fm } else { Band::Am }
    }
}

/// A station on air, as it reaches the antenna.
#[derive(Clone, Debug, PartialEq)]
pub struct Station {
    pub khz: u32,
    /// Its level at the antenna input, dBµV.
    pub level: f32,
    /// How much of it arrives by echoes (0–100 %): reflections off hills and buildings.
    pub multipath: u8,
    /// What it sends with its signal (FM stations).
    pub programme: Option<Programme>,
}

impl Station {
    /// A station at `khz` with the default level and multipath, sending `programme`.
    pub fn new(khz: u32, programme: Option<Programme>) -> Self {
        Station { khz, level: DEFAULT_LEVEL, multipath: DEFAULT_MULTIPATH, programme }
    }
}

/// A line that isn't a station.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("station list, line {line}: {problem}")]
pub struct ParseError {
    pub line: usize,
    pub problem: &'static str,
}

/// Parses a station list.
pub fn parse(list: &str) -> Result<Vec<Station>, ParseError> {
    let mut stations = Vec::new();
    for (index, line) in list.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let station =
            parse_station(line).map_err(|problem| ParseError { line: index + 1, problem })?;
        stations.push(station);
    }
    Ok(stations)
}

/// Parses one station's line.
pub fn parse_station(line: &str) -> Result<Station, &'static str> {
    let mut fields = line.split('|').map(str::trim);
    let mut signal = fields.next().unwrap_or_default().split_whitespace();
    let khz = parse_frequency(signal.next().unwrap_or_default())?;
    let level = match signal.next() {
        Some(level) => {
            level.parse().ok().filter(|level: &f32| level.is_finite()).ok_or("not a level")?
        }
        None => DEFAULT_LEVEL,
    };
    let multipath = match signal.next() {
        Some(multipath) => {
            multipath.parse().ok().filter(|&m| m <= 100).ok_or("multipath is 0 to 100")?
        }
        None => DEFAULT_MULTIPATH,
    };
    if signal.next().is_some() {
        return Err("expected frequency, level and multipath before the first |");
    }
    let rest: Vec<&str> = fields.collect();
    let programme = match rest.as_slice() {
        [] => None,
        [pi, pty, name, more @ ..] if more.len() <= 3 => {
            let pi = u16::from_str_radix(pi, 16).map_err(|_| "PI isn't hex")?;
            let (pty, tp) = match pty.strip_suffix(" TP") {
                Some(number) => (number, true),
                None => (*pty, false),
            };
            let pty: u8 = pty.parse().map_err(|_| "PTY isn't a number")?;
            if pty > 31 {
                return Err("PTY is 0 to 31");
            }
            let text = more.first().copied().unwrap_or_default();
            let af = match more.get(1) {
                Some(af) => {
                    af.split_whitespace().map(parse_frequency).collect::<Result<Vec<_>, _>>()?
                }
                None => Vec::new(),
            };
            let mut programme = Programme::new(pi, pty, name, text).with_af(af);
            programme.tp = tp;
            if let Some(messages) = more.get(2) {
                programme.traffic =
                    messages.split(',').map(parse_traffic).collect::<Result<_, _>>()?;
            }
            Some(programme)
        }
        _ => return Err("expected frequency | PI | PTY | name | text | AF | traffic"),
    };
    if programme.is_some() && Band::of(khz) == Band::Am {
        return Err("RDS is for FM stations");
    }
    Ok(Station { khz, level, multipath, programme })
}

/// Parses the event, location, extent and direction of a message in a station's traffic field.
fn parse_traffic(message: &str) -> Result<Traffic, &'static str> {
    let mut fields = message.split_whitespace();
    let event = fields.next().and_then(|v| v.parse().ok()).ok_or("expected traffic event")?;
    let location = fields.next().and_then(|v| v.parse().ok()).ok_or("expected traffic location")?;
    let extent = fields.next().and_then(|v| v.parse().ok()).ok_or("expected traffic extent")?;
    let direction = match fields.next() {
        Some("+") => Direction::Positive,
        Some("-") => Direction::Negative,
        _ => return Err("expected + or - for traffic direction"),
    };
    if fields.next().is_some() {
        return Err("extra field after traffic direction");
    }
    Traffic::new(event, location, extent, direction)
}

/// A frequency: FM in MHz (with a decimal point), AM in kHz.
pub fn parse_frequency(frequency: &str) -> Result<u32, &'static str> {
    if frequency.contains('.') {
        let mhz: f64 = frequency.parse().map_err(|_| "not a frequency")?;
        if !(30.0..=200.0).contains(&mhz) {
            return Err("not a frequency");
        }
        Ok((mhz * 1000.0).round() as u32)
    } else {
        frequency.parse().ok().filter(|&khz| khz < FM_FROM_KHZ).ok_or("not a frequency")
    }
}

/// A frequency as a list (and the radio link) writes it: FM in MHz, AM in kHz.
pub fn frequency(khz: u32) -> String {
    match Band::of(khz) {
        Band::Fm => format!("{}.{:02}", khz / 1000, khz % 1000 / 10),
        Band::Am => khz.to_string(),
    }
}

/// The station as a line of a list, which [`parse_station`] reads back (a `|` in its name or
/// text becomes a `/`).
impl fmt::Display for Station {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} {:.1} {}", frequency(self.khz), self.level, self.multipath)?;
        if let Some(programme) = &self.programme {
            // one line of the list: no `|` or control characters (line breaks) in a field
            let text = |bytes: &[u8]| {
                let text = String::from_utf8_lossy(bytes).replace('|', "/");
                text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>()
            };
            let af: Vec<String> = programme.af.iter().map(|&khz| frequency(khz)).collect();
            write!(
                f,
                " | {:04X} | {}{} | {} | {} | {}",
                programme.pi,
                programme.pty,
                if programme.tp { " TP" } else { "" },
                text(&programme.ps).trim_end(),
                text(&programme.text),
                af.join(" ")
            )?;
            for (index, message) in programme.traffic.iter().enumerate() {
                let Traffic { event, location, extent, direction } = message;
                let separator = if index == 0 { " |" } else { "," };
                let sign = if *direction == Direction::Positive { '+' } else { '-' };
                write!(f, "{separator} {event} {location} {extent} {sign}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_list_parses() {
        let stations = parse(DEFAULT).unwrap();
        assert_eq!(stations.len(), 6);
        assert_eq!((stations[0].khz, stations[0].level), (87_600, DEFAULT_LEVEL));
        let programme = stations[0].programme.as_ref().unwrap();
        assert_eq!((programme.pi, programme.pty, &programme.ps), (0xf201, 10, b"TWIN FM "));
        assert_eq!(stations[5], Station::new(1440, None));
        assert_eq!(Band::of(stations[5].khz), Band::Am);
    }

    #[test]
    fn levels_multipath_and_alternative_frequencies() {
        let station =
            parse_station("90.3 61.5 12 | D451 | 0 | NDR 90,3 | Hamburg | 89.5 92.3").unwrap();
        assert_eq!((station.khz, station.level, station.multipath), (90_300, 61.5, 12));
        assert_eq!(station.programme.as_ref().unwrap().af, [89_500, 92_300]);
        assert_eq!(parse_station("1440 42").unwrap().level, 42.0);
        assert_eq!(parse_station("88.0 -3.5").unwrap().level, -3.5);
    }

    #[test]
    fn a_station_reads_back_as_written() {
        let programme = Programme::new(0xd451, 1, "NDR 90,3", "a | b\nc").with_af([89_500, 92_300]);
        let station =
            Station { khz: 90_300, level: 61.5, multipath: 12, programme: Some(programme) };
        let line = station.to_string();
        assert_eq!(line, "90.30 61.5 12 | D451 | 1 | NDR 90,3 | a / b c | 89.50 92.30");
        let back = parse_station(&line).unwrap();
        assert_eq!(back.programme.unwrap().text, b"a / b c");
        let am = Station { khz: 1440, level: 40.0, multipath: 0, programme: None };
        assert_eq!(parse_station(&am.to_string()).unwrap(), am);
    }

    #[test]
    fn traffic_messages_survive_the_radio_link() {
        let station =
            parse_station("91.3 | D123 | 0 TP | ROAD | | | 401 42 2 +, 108 43 0 -").unwrap();
        assert_eq!(parse_station(&station.to_string()).unwrap(), station);
        let programme = station.programme.unwrap();
        assert!(programme.tp);
        let directions: Vec<_> =
            programme.traffic.iter().map(|message| message.direction).collect();
        assert_eq!(directions, [Direction::Positive, Direction::Negative]);
    }

    #[test]
    fn malformed_traffic_cannot_spill_into_other_rds_fields() {
        for bad in [
            "0 1 0 +",
            "1 0 0 +",
            "2048 1 0 +",
            "1 65536 0 +",
            "1 1 8 +",
            "1 1 1 ?",
            "1 1",
            "1 1 1 + x",
            "1 1 1 +,",
        ] {
            assert!(parse_station(&format!("91.3 | D123 | 0 | ROAD | | | {bad}")).is_err());
        }
    }

    #[test]
    fn broken_lines_are_named() {
        assert_eq!(parse("\n87.x").unwrap_err().line, 2);
        assert!(parse("87.6 | XYZ | 1 | A | B").is_err());
        assert!(parse("87.6 | F201 | 40 | A | B").is_err());
        assert!(parse("1440 | F201 | 1 | AM | B").is_err());
        assert!(parse("87.6 | F201").is_err());
        assert!(parse("87.6 50 101").is_err());
        assert!(parse("87.6 50 5 7").is_err());
        assert!(parse("87.6 loud").is_err());
        assert!(parse("40000").is_err(), "kHz are AM");
        assert!(parse("87.6 | 1 | 0 | A | B | 88.x").is_err());
        assert_eq!(
            parse("88.0 | 1 | 0 | NOTEXT").unwrap()[0].programme.as_ref().unwrap().text,
            b""
        );
    }
}
