//! Broadcast transmitters, and the catalogue of them that reception is worked out from.
//!
//! The catalogue is a text file, one transmitter a line, its fields separated by tabs, written
//! by the importer ([`crate::import`]) and kept out of the repository (it is third-party data).
//! Lines starting with `#` say where the data came from. The fields, in order:
//!
//! | Field | Example | |
//! |---|---|---|
//! | frequency | `90300` | kHz |
//! | latitude, longitude | `53.519228`, `10.102836` | degrees |
//! | antenna height | `280` | metres above ground |
//! | power | `80` | effective radiated power, kW |
//! | polarisation | `H` | `H`, `V` or `M` (mixed) |
//! | pattern | `ND` or `280-40,100-130` | omnidirectional, or the sectors of main radiation (degrees from north, clockwise) |
//! | PI | `D451` or `-` | RDS programme identification |
//! | PS | `NDR 90,3` or `-` | RDS programme service name |
//! | programme | `NDR 90,3` | the programme's name |
//! | site | `Sender Billwerder-Moorfleet` | where the transmitter is |

use std::collections::HashMap;
use std::fmt::{self, Write as _};

use crate::geo::Position;

/// How a transmitter's wave is polarised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polarisation {
    Horizontal,
    Vertical,
    Mixed,
}

/// Where a transmitter radiates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// All around alike.
    Omnidirectional,
    /// Mainly into these sectors: from and to, degrees clockwise from north.
    Directional(Vec<(u16, u16)>),
}

impl Pattern {
    /// Whether `bearing` (degrees from north) is in a direction of main radiation.
    pub fn covers(&self, bearing: f64) -> bool {
        match self {
            Pattern::Omnidirectional => true,
            Pattern::Directional(sectors) => sectors.iter().any(|&(from, to)| {
                let (from, to) = (f64::from(from), f64::from(to));
                if from <= to {
                    (from..=to).contains(&bearing)
                } else {
                    bearing >= from || bearing <= to
                }
            }),
        }
    }
}

/// A transmitter on air.
#[derive(Clone, Debug, PartialEq)]
pub struct Transmitter {
    pub khz: u32,
    pub position: Position,
    /// The antenna's height above ground (m).
    pub height: f32,
    /// The effective radiated power (kW).
    pub erp_kw: f32,
    pub polarisation: Polarisation,
    pub pattern: Pattern,
    /// The RDS programme identification, if it sends RDS.
    pub pi: Option<u16>,
    /// The RDS programme service name, if known.
    pub ps: Option<String>,
    /// The programme's name.
    pub programme: String,
    /// The site's name.
    pub site: String,
}

/// A catalogue line that isn't a transmitter.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("transmitter catalogue, line {line}: {problem}")]
pub struct ParseError {
    pub line: usize,
    pub problem: &'static str,
}

/// Programmes' frequencies are each other's alternatives within this distance (km): the
/// neighbouring transmitters of a network.
const AF_RANGE_KM: f64 = 120.0;

/// The transmitters known, with the alternative frequencies of each.
#[derive(Clone, Debug, Default)]
pub struct Catalogue {
    transmitters: Vec<Transmitter>,
    /// Where the data came from (the file's `#` lines).
    pub source: Vec<String>,
    /// By transmitter index: the other frequencies of its programme nearby (kHz), nearest
    /// first.
    alternatives: Vec<Vec<u32>>,
}

impl Catalogue {
    pub fn new(transmitters: Vec<Transmitter>, source: Vec<String>) -> Self {
        let alternatives = alternatives(&transmitters);
        Catalogue { transmitters, source, alternatives }
    }

    pub fn transmitters(&self) -> &[Transmitter] {
        &self.transmitters
    }

    /// The alternative frequencies of transmitter `index`: the frequencies of the other
    /// transmitters with its programme identification within [`AF_RANGE_KM`], nearest first.
    pub fn alternatives(&self, index: usize) -> &[u32] {
        &self.alternatives[index]
    }

    /// Reads a catalogue file's text.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let mut transmitters = Vec::new();
        let mut source = Vec::new();
        for (index, line) in text.lines().enumerate() {
            if let Some(comment) = line.strip_prefix('#') {
                source.push(comment.trim().to_owned());
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            let transmitter =
                parse_line(line).map_err(|problem| ParseError { line: index + 1, problem })?;
            transmitters.push(transmitter);
        }
        Ok(Catalogue::new(transmitters, source))
    }
}

/// The catalogue as a file's text, which [`Catalogue::parse`] reads back.
impl fmt::Display for Catalogue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for line in &self.source {
            writeln!(f, "# {line}")?;
        }
        for t in &self.transmitters {
            let polarisation = match t.polarisation {
                Polarisation::Horizontal => 'H',
                Polarisation::Vertical => 'V',
                Polarisation::Mixed => 'M',
            };
            let pattern = match &t.pattern {
                Pattern::Omnidirectional => "ND".to_owned(),
                Pattern::Directional(sectors) => {
                    let sectors: Vec<String> =
                        sectors.iter().map(|(from, to)| format!("{from}-{to}")).collect();
                    sectors.join(",")
                }
            };
            let pi = t.pi.map_or_else(|| "-".to_owned(), |pi| format!("{pi:04X}"));
            let field = |text: &str| text.replace(['\t', '\n'], " ");
            let mut line = String::new();
            write!(
                line,
                "{}\t{:.6}\t{:.6}\t{}\t{}\t{polarisation}\t{pattern}\t{pi}\t{}\t{}\t{}",
                t.khz,
                t.position.latitude,
                t.position.longitude,
                t.height,
                t.erp_kw,
                t.ps.as_deref().map_or_else(|| "-".to_owned(), field),
                field(&t.programme),
                field(&t.site)
            )?;
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

fn parse_line(line: &str) -> Result<Transmitter, &'static str> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [khz, lat, lon, height, erp, polarisation, pattern, pi, ps, programme, site] = fields[..]
    else {
        return Err("expected eleven fields separated by tabs");
    };
    let number =
        |text: &str, problem| text.parse::<f64>().ok().filter(|n| n.is_finite()).ok_or(problem);
    let position = Position::new(number(lat, "not a latitude")?, number(lon, "not a longitude")?);
    if !position.is_valid() {
        return Err("not a place on Earth");
    }
    Ok(Transmitter {
        khz: khz.parse().map_err(|_| "not a frequency")?,
        position,
        height: number(height, "not a height")? as f32,
        erp_kw: number(erp, "not a power")? as f32,
        polarisation: match polarisation {
            "H" => Polarisation::Horizontal,
            "V" => Polarisation::Vertical,
            "M" => Polarisation::Mixed,
            _ => return Err("polarisation is H, V or M"),
        },
        pattern: match pattern {
            "ND" => Pattern::Omnidirectional,
            sectors => Pattern::Directional(
                sectors
                    .split(',')
                    .map(|sector| {
                        let (from, to) = sector.split_once('-')?;
                        Some((from.parse().ok()?, to.parse().ok()?))
                    })
                    .collect::<Option<_>>()
                    .ok_or("not a pattern")?,
            ),
        },
        pi: match pi {
            "-" => None,
            pi => Some(u16::from_str_radix(pi, 16).map_err(|_| "PI isn't hex")?),
        },
        ps: (ps != "-").then(|| ps.to_owned()),
        programme: programme.to_owned(),
        site: site.to_owned(),
    })
}

/// The alternative frequencies of each transmitter: those of its programme's other
/// transmitters nearby, nearest first.
fn alternatives(transmitters: &[Transmitter]) -> Vec<Vec<u32>> {
    let mut by_pi: HashMap<u16, Vec<usize>> = HashMap::new();
    for (index, transmitter) in transmitters.iter().enumerate() {
        if let Some(pi) = transmitter.pi {
            by_pi.entry(pi).or_default().push(index);
        }
    }
    transmitters
        .iter()
        .map(|transmitter| {
            let Some(network) = transmitter.pi.and_then(|pi| by_pi.get(&pi)) else {
                return Vec::new();
            };
            let mut others: Vec<(f64, u32)> = network
                .iter()
                .map(|&other| &transmitters[other])
                .filter(|other| other.khz != transmitter.khz)
                .map(|other| (transmitter.position.distance_km(&other.position), other.khz))
                .filter(|&(km, _)| km <= AF_RANGE_KM)
                .collect();
            others.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut frequencies: Vec<u32> = Vec::new();
            for (_, khz) in others {
                if !frequencies.contains(&khz) {
                    frequencies.push(khz);
                }
            }
            frequencies
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A small synthetic catalogue: two sites of one network, a local station, a medium wave
    /// station.
    pub const CATALOGUE: &str = "\
# synthetic test data
90300\t53.519228\t10.102836\t280\t80\tH\tND\tD451\tNDR 90,3\tNDR 90,3\tTower East
89500\t53.519228\t10.102836\t280\t10\tH\t280-40\tD8E1\tNDR 1 SH\tNDR 1 Welle Nord\tTower East
92300\t53.519228\t10.102836\t280\t6.3\tH\t350-310\tD384\tNDR Info\tNDR Info\tTower East
92300\t53.090000\t8.800000\t200\t25\tH\tND\tD384\tNDR Info\tNDR Info\tTower South
93000\t53.563056\t9.975833\t230\t0.05\tH\t40-130,160-250\t1054\t-\tLocal FM\tCity Tower
1440\t53.300000\t10.000000\t100\t100\tV\tND\t-\t-\tAM Service\tAM Site
";

    pub fn catalogue() -> Catalogue {
        Catalogue::parse(CATALOGUE).unwrap()
    }

    #[test]
    fn a_catalogue_reads_back_as_written() {
        let catalogue = catalogue();
        assert_eq!(catalogue.transmitters().len(), 6);
        assert_eq!(catalogue.source, ["synthetic test data"]);
        let local = &catalogue.transmitters()[4];
        assert_eq!(local.pattern, Pattern::Directional(vec![(40, 130), (160, 250)]));
        assert_eq!((local.pi, local.ps.as_deref()), (Some(0x1054), None));
        let again = Catalogue::parse(&catalogue.to_string()).unwrap();
        assert_eq!(again.transmitters(), catalogue.transmitters());
    }

    #[test]
    fn broken_lines_are_named() {
        assert_eq!(Catalogue::parse("#x\n\n1\t2").unwrap_err().line, 3);
        let line = CATALOGUE.lines().nth(1).unwrap();
        for (field, bad) in [(1, "91.5"), (5, "X"), (6, "10-"), (7, "XYZW")] {
            let mut fields: Vec<&str> = line.split('\t').collect();
            fields[field] = bad;
            assert!(Catalogue::parse(&fields.join("\t")).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_programme_s_other_frequencies_nearby_are_its_alternatives() {
        let catalogue = catalogue();
        assert_eq!(catalogue.alternatives(0), [] as [u32; 0], "alone in its network");
        assert_eq!(catalogue.alternatives(2), [] as [u32; 0], "the same frequency elsewhere");
        assert_eq!(catalogue.alternatives(5), [] as [u32; 0], "no PI");
        let far = Transmitter {
            khz: 95_000,
            position: Position::new(48.0, 11.0),
            ..catalogue.transmitters()[3].clone()
        };
        let near = Transmitter { khz: 91_700, ..catalogue.transmitters()[3].clone() };
        let mut transmitters = catalogue.transmitters().to_vec();
        transmitters.extend([far, near]);
        let catalogue = Catalogue::new(transmitters, Vec::new());
        assert_eq!(catalogue.alternatives(2), [91_700], "the near one, not the far one");
        assert_eq!(catalogue.alternatives(7), [92_300]);
    }

    #[test]
    fn sectors_cover_their_directions() {
        let pattern = Pattern::Directional(vec![(280, 40), (100, 130)]);
        assert!(pattern.covers(0.0) && pattern.covers(300.0) && pattern.covers(110.0));
        assert!(!pattern.covers(200.0) && !pattern.covers(60.0));
        assert!(Pattern::Omnidirectional.covers(200.0));
    }
}
