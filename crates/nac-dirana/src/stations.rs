//! The stations on air around the emulated unit.
//!
//! A station list is text, one station a line: its frequency (FM in MHz, `87.6`; AM in kHz,
//! `1440`), and for FM its RDS: programme identification (hex), programme type, programme service
//! name and radio text, separated by `|`. Blank lines and lines starting with `#` are skipped.
//!
//! ```text
//! # frequency | PI   | PTY | name     | radio text
//! 87.6        | F201 | 10  | TWIN FM  | nactwin, the virtual head unit
//! 1440
//! ```

use crate::rds::Programme;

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

/// A station on air.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Station {
    pub khz: u32,
    /// What it sends with its signal (FM stations).
    pub programme: Option<Programme>,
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
        let error = |problem| ParseError { line: index + 1, problem };
        let mut fields = line.split('|').map(str::trim);
        let frequency = fields.next().unwrap_or_default();
        let khz = if frequency.contains('.') {
            let mhz: f64 = frequency.parse().map_err(|_| error("not a frequency"))?;
            (mhz * 1000.0).round() as u32
        } else {
            frequency.parse().map_err(|_| error("not a frequency"))?
        };
        let rest: Vec<&str> = fields.collect();
        let programme = match rest.as_slice() {
            [] => None,
            [pi, pty, name, text @ ..] if text.len() <= 1 => {
                let pi = u16::from_str_radix(pi, 16).map_err(|_| error("PI isn't hex"))?;
                let pty: u8 = pty.parse().map_err(|_| error("PTY isn't a number"))?;
                if pty > 31 {
                    return Err(error("PTY is 0 to 31"));
                }
                Some(Programme::new(pi, pty, name, text.first().copied().unwrap_or_default()))
            }
            _ => return Err(error("expected frequency | PI | PTY | name | text")),
        };
        if programme.is_some() && Band::of(khz) == Band::Am {
            return Err(error("RDS is for FM stations"));
        }
        stations.push(Station { khz, programme });
    }
    Ok(stations)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_list_parses() {
        let stations = parse(DEFAULT).unwrap();
        assert_eq!(stations.len(), 6);
        assert_eq!(stations[0].khz, 87_600);
        let programme = stations[0].programme.as_ref().unwrap();
        assert_eq!((programme.pi, programme.pty, &programme.ps), (0xf201, 10, b"TWIN FM "));
        assert_eq!(stations[5], Station { khz: 1440, programme: None });
        assert_eq!(Band::of(stations[5].khz), Band::Am);
    }

    #[test]
    fn broken_lines_are_named() {
        assert_eq!(parse("\n87.x").unwrap_err().line, 2);
        assert!(parse("87.6 | XYZ | 1 | A | B").is_err());
        assert!(parse("87.6 | F201 | 40 | A | B").is_err());
        assert!(parse("1440 | F201 | 1 | AM | B").is_err());
        assert!(parse("87.6 | F201").is_err());
        assert_eq!(
            parse("88.0 | 1 | 0 | NOTEXT").unwrap()[0].programme.as_ref().unwrap().text,
            b""
        );
    }
}
