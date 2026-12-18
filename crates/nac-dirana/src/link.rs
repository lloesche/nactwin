//! The radio link: what is on air where the emulated car is, and what its tuners are on.
//!
//! Text lines framed by `nac_link`, a keyword and its arguments separated by spaces. Each side
//! says `hello <version>` (this is version [`VERSION`]): the host when it connects, the guest
//! when it starts and in answer to the host's. Lines a side doesn't know are ignored.
//!
//! | From | Line | Meaning |
//! |---|---|---|
//! | both | `hello 1` | the link is up |
//! | host | `air` | a new set of stations follows; the old one stays on air until `end` |
//! | host | `station <station>` | one station of the set, as a line of a station list ([`crate::stations`]): frequency, level at the antenna, multipath, RDS |
//! | host | `end` | the set is complete: the tuners receive it from now on |
//! | guest | `tuner <n> <frequency> <snr>` | tuner `n` (1 or 2) is on `frequency` (MHz with a decimal point, AM in kHz) and receives a station at `snr` dB, or `-` for none |
//! | guest | `tuner <n> off` | tuner `n` is off |
//! | guest | `primary <source> <open\|muted> <gain>` | the audio DSP's primary channel, the first tuner's way to the speakers: the input feeding it (its ID, `-` for none yet), open or muted, at a gain (linear, 1 for full volume) |
//!
//! The host sends a set when it connects and whenever the car's surroundings change (it
//! moved, a station's radio text changed); the guest reports each tuner when it is tuned or
//! receives differently, and the primary channel when the firmware changes it; all of them
//! after `hello`. Without a host the chip receives its built-in
//! list, a host that goes away leaves the last set on air.

use std::fmt;

use crate::dsp::Primary;
use crate::radio::Channel;
use crate::stations::{self, Band, Station};

/// The protocol version this crate speaks.
pub const VERSION: u32 = 1;

/// A message from the host.
#[derive(Clone, Debug, PartialEq)]
pub enum HostMessage {
    Hello {
        version: u32,
    },
    /// A new set of stations begins.
    Air,
    Station(Station),
    /// The set is complete.
    End,
}

/// What a tuner receives, as the guest reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TunerState {
    /// The frequency, if the tuner is on.
    pub channel: Option<Channel>,
    /// The SNR of the station received there (dB), if it receives one.
    pub snr: Option<f32>,
}

/// A message from the guest.
#[derive(Clone, Debug, PartialEq)]
pub enum GuestMessage {
    Hello {
        version: u32,
    },
    /// Tuner `tuner` (0 for the first) is in `state`.
    Tuner {
        tuner: usize,
        state: TunerState,
    },
    /// The audio DSP's primary channel.
    Primary(Primary),
}

/// A line that names a known message but doesn't fit it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("malformed message {line:?}: {problem}")]
pub struct MalformedMessage {
    pub line: String,
    pub problem: &'static str,
}

impl fmt::Display for HostMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostMessage::Hello { version } => write!(f, "hello {version}"),
            HostMessage::Air => f.write_str("air"),
            HostMessage::Station(station) => write!(f, "station {station}"),
            HostMessage::End => f.write_str("end"),
        }
    }
}

impl fmt::Display for GuestMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuestMessage::Hello { version } => write!(f, "hello {version}"),
            GuestMessage::Tuner { tuner, state: TunerState { channel: None, .. } } => {
                write!(f, "tuner {} off", tuner + 1)
            }
            GuestMessage::Tuner { tuner, state: TunerState { channel: Some(channel), snr } } => {
                let frequency = stations::frequency(channel.khz);
                let snr = snr.map_or_else(|| "-".to_owned(), |snr| format!("{snr:.1}"));
                write!(f, "tuner {} {frequency} {snr}", tuner + 1)
            }
            GuestMessage::Primary(Primary { source, muted, gain }) => {
                let source = source.map_or_else(|| "-".to_owned(), |source| source.to_string());
                let mute = if *muted { "muted" } else { "open" };
                write!(f, "primary {source} {mute} {gain:.4}")
            }
        }
    }
}

impl HostMessage {
    /// The message on `line` (without its newline), or `None` for one this version doesn't
    /// know.
    pub fn parse(line: &str) -> Result<Option<Self>, MalformedMessage> {
        let malformed = |problem| MalformedMessage { line: line.to_owned(), problem };
        let (keyword, rest) = line.split_once(' ').unwrap_or((line, ""));
        let message = match (keyword, rest) {
            ("hello", version) => HostMessage::Hello {
                version: version.parse().map_err(|_| malformed("not a version"))?,
            },
            ("air", "") => HostMessage::Air,
            ("end", "") => HostMessage::End,
            ("station", station) => {
                HostMessage::Station(stations::parse_station(station).map_err(malformed)?)
            }
            ("air" | "end", _) => return Err(malformed("takes no arguments")),
            _ => return Ok(None),
        };
        Ok(Some(message))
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
        let malformed = |problem| MalformedMessage { line: line.to_owned(), problem };
        let words: Vec<&str> = line.split(' ').collect();
        let tuner = |n: &str| match n {
            "1" => Ok(0),
            "2" => Ok(1),
            _ => Err(malformed("tuners are 1 and 2")),
        };
        let message = match words[..] {
            ["hello", version] => GuestMessage::Hello {
                version: version.parse().map_err(|_| malformed("not a version"))?,
            },
            ["tuner", n, "off"] => GuestMessage::Tuner {
                tuner: tuner(n)?,
                state: TunerState { channel: None, snr: None },
            },
            ["tuner", n, frequency, snr] => {
                let khz = stations::parse_frequency(frequency).map_err(malformed)?;
                let channel = Channel { band: Band::of(khz), khz };
                let snr = match snr {
                    "-" => None,
                    snr => Some(
                        snr.parse()
                            .ok()
                            .filter(|snr: &f32| snr.is_finite())
                            .ok_or_else(|| malformed("not an SNR"))?,
                    ),
                };
                GuestMessage::Tuner {
                    tuner: tuner(n)?,
                    state: TunerState { channel: Some(channel), snr },
                }
            }
            ["primary", source, mute, gain] => GuestMessage::Primary(Primary {
                source: match source {
                    "-" => None,
                    source => Some(source.parse().map_err(|_| malformed("not an input"))?),
                },
                muted: match mute {
                    "open" => false,
                    "muted" => true,
                    _ => return Err(malformed("open or muted")),
                },
                gain: gain
                    .parse()
                    .ok()
                    .filter(|gain: &f32| (0.0..=1.0).contains(gain))
                    .ok_or_else(|| malformed("not a gain"))?,
            }),
            ["hello" | "tuner" | "primary", ..] => {
                return Err(malformed("wrong number of arguments"));
            }
            _ => return Ok(None),
        };
        Ok(Some(message))
    }

    /// The message as a line, newline included.
    pub fn line(&self) -> String {
        format!("{self}\n")
    }
}

/// The guest's end: collects a set of stations as it arrives.
#[derive(Debug, Default)]
pub struct Reception {
    incoming: Option<Vec<Station>>,
}

/// The most stations a set holds; a host sending more is cut off there (a whole country's
/// transmitters are a few thousand, what reaches one place some hundred).
pub const MAX_STATIONS: usize = 4000;

impl Reception {
    /// Takes a message of the host; returns the new set of stations when one is complete.
    pub fn take(&mut self, message: HostMessage) -> Option<Vec<Station>> {
        match message {
            HostMessage::Air => self.incoming = Some(Vec::new()),
            HostMessage::Station(station) => {
                // a station outside a set (the host's `air` lost) is dropped
                if let Some(incoming) = &mut self.incoming
                    && incoming.len() < MAX_STATIONS
                {
                    incoming.push(station);
                }
            }
            HostMessage::End => return self.incoming.take(),
            HostMessage::Hello { .. } => {}
        }
        None
    }

    /// The host went away: a set it didn't finish is void.
    pub fn reset(&mut self) {
        self.incoming = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rds::Programme;

    #[test]
    fn messages_round_trip() {
        let programme = Programme::new(0xd451, 0, "NDR 90,3", "Hamburg").with_af([89_500]);
        let station =
            Station { khz: 90_300, level: 61.5, multipath: 12, programme: Some(programme) };
        for message in [
            HostMessage::Hello { version: VERSION },
            HostMessage::Air,
            HostMessage::Station(station),
            HostMessage::End,
        ] {
            assert_eq!(HostMessage::parse(message.line().trim_end()), Ok(Some(message)));
        }
        let fm = Channel { band: Band::Fm, khz: 90_300 };
        let am = Channel { band: Band::Am, khz: 1440 };
        for message in [
            GuestMessage::Hello { version: VERSION },
            GuestMessage::Tuner {
                tuner: 0,
                state: TunerState { channel: Some(fm), snr: Some(38.5) },
            },
            GuestMessage::Tuner { tuner: 1, state: TunerState { channel: Some(am), snr: None } },
            GuestMessage::Tuner { tuner: 1, state: TunerState { channel: None, snr: None } },
            GuestMessage::Primary(Primary { source: Some(0), muted: true, gain: 0.25 }),
            GuestMessage::Primary(Primary { source: None, muted: false, gain: 1.0 }),
        ] {
            assert_eq!(GuestMessage::parse(message.line().trim_end()), Ok(Some(message)));
        }
        let tuned = GuestMessage::Tuner {
            tuner: 0,
            state: TunerState { channel: Some(fm), snr: Some(38.46) },
        };
        assert_eq!(tuned.to_string(), "tuner 1 90.30 38.5");
    }

    #[test]
    fn unknown_lines_are_ignored_and_malformed_ones_reported() {
        assert_eq!(HostMessage::parse("fix 1 2 3 4 5"), Ok(None));
        assert_eq!(GuestMessage::parse("receiver running"), Ok(None));
        for line in ["hello", "air now", "station", "station 90.3 | XYZ | 0 | A"] {
            assert!(HostMessage::parse(line).is_err(), "{line}");
        }
        for line in [
            "tuner 3 off",
            "tuner 1 90.3",
            "tuner 1 90.3 loud",
            "tuner 1 radio -",
            "tuner 1 90.30 NaN",
            "tuner 1 90.30 inf",
            "primary open 1",
            "primary 0 loud 1",
            "primary 0 open 2",
            "primary x open 1",
        ] {
            assert!(GuestMessage::parse(line).is_err(), "{line}");
        }
    }

    #[test]
    fn a_set_of_stations_arrives_whole() {
        let mut reception = Reception::default();
        let station = |khz| HostMessage::Station(Station::new(khz, None));
        assert_eq!(reception.take(station(1440)), None, "outside a set");
        assert_eq!(reception.take(HostMessage::Air), None);
        assert_eq!(reception.take(station(1440)), None);
        assert_eq!(reception.take(station(1503)), None);
        let set = reception.take(HostMessage::End).unwrap();
        assert_eq!(set.iter().map(|s| s.khz).collect::<Vec<_>>(), [1440, 1503]);
        assert_eq!(reception.take(HostMessage::End), None, "nothing new");
        reception.take(HostMessage::Air);
        reception.take(station(1440));
        reception.reset();
        assert_eq!(reception.take(HostMessage::End), None, "a set cut short is void");
        // a set is cut off at its most
        reception.take(HostMessage::Air);
        for _ in 0..MAX_STATIONS + 10 {
            reception.take(station(1440));
        }
        assert_eq!(reception.take(HostMessage::End).unwrap().len(), MAX_STATIONS);
        // an empty set is a set: nothing on air
        reception.take(HostMessage::Air);
        assert_eq!(reception.take(HostMessage::End), Some(Vec::new()));
    }
}
