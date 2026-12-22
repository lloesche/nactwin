//! Broadcast transmitters, and the catalogue of them that reception is worked out from.
//!
//! The catalogue is a text file, one transmitter a line, its fields separated by tabs, written
//! by the importer ([`crate::import`]) and bundled under CC BY-SA 4.0 ([`crate::bundled`]).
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
//! | TMC (optional) | `TMC` or `-` | whether the transmitter carries RDS-TMC traffic messages |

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
    /// Whether this transmitter carries RDS-TMC traffic messages.
    pub tmc: bool,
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
    /// transmitters within [`AF_RANGE_KM`] matching its PI or its IEC 62106 supra-regional /
    /// regional network key, nearest first.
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
            if t.tmc {
                line.push_str("\tTMC");
            }
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

fn parse_line(line: &str) -> Result<Transmitter, &'static str> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [khz, lat, lon, height, erp, polarisation, pattern, pi, ps, programme, site, rest @ ..] =
        fields.as_slice()
    else {
        return Err("expected eleven or twelve fields separated by tabs");
    };
    let tmc = match rest {
        [] | ["-"] => false,
        ["TMC"] => true,
        [_] => return Err("TMC flag is TMC or -"),
        _ => return Err("expected eleven or twelve fields separated by tabs"),
    };
    let number =
        |text: &str, problem| text.parse::<f64>().ok().filter(|n| n.is_finite()).ok_or(problem);
    let position = Position::new(number(lat, "not a latitude")?, number(lon, "not a longitude")?);
    if !position.is_valid() {
        return Err("not a place on Earth");
    }
    let pi = match *pi {
        "-" => None,
        pi => Some(u16::from_str_radix(pi, 16).map_err(|_| "PI isn't hex")?),
    };
    if tmc && pi.is_none() {
        return Err("TMC requires a PI");
    }
    Ok(Transmitter {
        khz: khz.parse().map_err(|_| "not a frequency")?,
        position,
        height: number(height, "not a height")? as f32,
        erp_kw: number(erp, "not a power")? as f32,
        polarisation: match *polarisation {
            "H" => Polarisation::Horizontal,
            "V" => Polarisation::Vertical,
            "M" => Polarisation::Mixed,
            _ => return Err("polarisation is H, V or M"),
        },
        pattern: match *pattern {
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
        pi,
        ps: (*ps != "-").then(|| (*ps).to_owned()),
        programme: (*programme).to_owned(),
        site: (*site).to_owned(),
        tmc,
    })
}

/// Identifies a transmitter's AF network: either an exact 16-bit PI or an IEC 62106 §3.2.1.1
/// supra-regional/regional variant (coverage area `3..=15` sharing country nibble, programme
/// reference byte and alphanumeric programme name, e.g. NDR 2 across `D382`/`D582`/`D882`/`DE82`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum NetworkKey {
    Exact(u16),
    Regional { country: u8, reference: u8, programme: String },
}

impl NetworkKey {
    fn regional(transmitter: &Transmitter) -> Option<Self> {
        let pi = transmitter.pi?;
        let coverage = (pi >> 8) & 0x0f;
        if coverage < 3 {
            return None;
        }
        let programme = transmitter.programme.trim().to_lowercase();
        programme.chars().any(char::is_alphanumeric).then_some(Self::Regional {
            country: (pi >> 12) as u8,
            reference: pi as u8,
            programme,
        })
    }
}

/// The alternative frequencies of each transmitter: those of its programme's other
/// transmitters nearby (matching exact PI, or sharing an IEC 62106 supra-regional/regional
/// network key), nearest first.
fn alternatives(transmitters: &[Transmitter]) -> Vec<Vec<u32>> {
    let regional_keys: Vec<Option<NetworkKey>> =
        transmitters.iter().map(NetworkKey::regional).collect();
    let mut by_network: HashMap<NetworkKey, Vec<usize>> = HashMap::new();
    for (index, (transmitter, regional)) in transmitters.iter().zip(&regional_keys).enumerate() {
        if let Some(pi) = transmitter.pi {
            by_network.entry(NetworkKey::Exact(pi)).or_default().push(index);
        }
        if let Some(key) = regional {
            by_network.entry(key.clone()).or_default().push(index);
        }
    }
    transmitters
        .iter()
        .zip(&regional_keys)
        .map(|(transmitter, regional)| {
            let Some(pi) = transmitter.pi else {
                return Vec::new();
            };
            let exact = by_network.get(&NetworkKey::Exact(pi)).map_or(&[][..], Vec::as_slice);
            let regional =
                regional.as_ref().and_then(|k| by_network.get(k)).map_or(&[][..], Vec::as_slice);
            let mut others: Vec<(f64, u32)> = exact
                .iter()
                .copied()
                .chain(regional.iter().copied().filter(|&i| transmitters[i].pi != Some(pi)))
                .map(|other| &transmitters[other])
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
90300\t53.519228\t10.102836\t280\t80\tH\tND\tD451\tNDR 90,3\tNDR 90,3\tTower East\tTMC
89500\t53.519228\t10.102836\t280\t10\tH\t280-40\tD8E1\tNDR 1 SH\tNDR 1 Welle Nord\tTower East\t-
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
        assert!(catalogue.transmitters()[0].tmc);
        assert!(!catalogue.transmitters()[1].tmc);
        assert!(!catalogue.transmitters()[2].tmc);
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
        for (field, bad) in [(1, "91.5"), (5, "X"), (6, "10-"), (7, "XYZW"), (11, "YES")] {
            let mut fields: Vec<&str> = line.split('\t').collect();
            fields[field] = bad;
            assert!(Catalogue::parse(&fields.join("\t")).is_err(), "{bad}");
        }
        // TMC without RDS PI is rejected at parse time.
        let mut no_pi_tmc: Vec<&str> = line.split('\t').collect();
        no_pi_tmc[7] = "-";
        assert!(Catalogue::parse(&no_pi_tmc.join("\t")).is_err());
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
    fn regional_network_variants_share_alternatives_without_cross_talk() {
        let base = catalogue().transmitters()[0].clone();
        let make = |khz, pi, programme: &str, km_north| Transmitter {
            khz,
            pi: Some(pi),
            programme: programme.to_owned(),
            position: base.position.moved(0.0, km_north),
            ..base.clone()
        };
        let catalogue = Catalogue::new(
            vec![
                make(87_600, 0xd582, "NDR 2", 0.0),
                // Case and whitespace differences still fold to the same regional network.
                make(90_700, 0xde82, " ndr 2 ", 50.0),
                make(98_300, 0xd382, "NDR 2", 90.0),
                // Duplicate frequency from exact + regional overlap keeps the nearest distance.
                make(98_300, 0xd582, "NDR 2", 30.0),
                // Unrelated station reusing country D + reference 0x82 must stay separate.
                make(99_900, 0xd782, "Other FM", 20.0),
                // Coverage code < 3 (national D282) matches exact PI only.
                make(101_100, 0xd282, "NDR 2", 10.0),
                // Placeholder programme names must never merge unrelated regional PIs.
                make(102_000, 0xaa40, "-", 15.0),
                make(102_400, 0xab40, "-", 25.0),
                make(102_800, 0xac40, "–", 35.0),
                make(103_200, 0xad40, "", 45.0),
            ],
            Vec::new(),
        );
        assert_eq!(catalogue.alternatives(0), [98_300, 90_700]);
        assert_eq!(catalogue.alternatives(1), [98_300, 87_600]);
        assert_eq!(catalogue.alternatives(4), [] as [u32; 0]);
        assert_eq!(catalogue.alternatives(5), [] as [u32; 0]);
        for i in 6..=9 {
            assert_eq!(catalogue.alternatives(i), [] as [u32; 0], "placeholder {i}");
        }
    }

    #[test]
    fn sectors_cover_their_directions() {
        let pattern = Pattern::Directional(vec![(280, 40), (100, 130)]);
        assert!(pattern.covers(0.0) && pattern.covers(300.0) && pattern.covers(110.0));
        assert!(!pattern.covers(200.0) && !pattern.covers(60.0));
        assert!(Pattern::Omnidirectional.covers(200.0));
    }
}
