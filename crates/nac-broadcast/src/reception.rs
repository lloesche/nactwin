//! What reaches the car's antenna: the stations on air where it is, as the radio link carries
//! them to the emulated tuners ([`nac_dirana::stations::Station`]).
//!
//! Each transmitter's field strength ([`crate::propagation`]) becomes a level at the tuner's
//! input through the car's antenna. A horizontally polarised wave reaches the car's vertical
//! rod antenna [`HORIZONTAL_LOSS_DB`] weaker. Transmitters that arrive below [`LEVEL_FLOOR`]
//! are left out: well below the tuner's noise, they change nothing. The tuners work out the
//! rest (which station wins a channel, what interferes) from the levels.
//!
//! Multipath depends on the hills and buildings around the car, which the model doesn't know:
//! it is a stand-in that grows with the distance to the transmitter and varies from place to
//! place (every 100 m or so), so that it changes as the car drives.
//!
//! A station's RDS is its programme identification and name from the catalogue, its programme
//! type unknown (0), its alternative frequencies those of its network nearby
//! ([`Catalogue::alternatives`]); its radio text is the programme's name unless the host knows
//! better (what the station is playing). The traffic messages are the host's to add too.

use nac_dirana::rds::Programme;
use nac_dirana::stations::{Band, Station};

use crate::geo::Position;
use crate::propagation::field_strength;
use crate::transmitter::{Catalogue, Polarisation};

/// AM: field strength to tuner input (dB), an emulator choice.
const AM_ANTENNA_GAIN_DB: f64 = -10.0;
/// The reference FM aerial's own gain before its amplifier (ATBB 4570.02 datasheet), in dBi.
const FM_AERIAL_GAIN_DBI: f64 = 0.0;
/// The FM amplifier on the reference aerial (ATBB 4570.02), in dB.
const FM_AMPLIFIER_DB: f64 = 14.0;
/// The aerial's 2.5 m of RG174 at about 100 MHz (Fairview Microwave, 8.4 dB/100 ft).
const FM_CABLE_LOSS_DB: f64 = 0.7;
/// AF = 20·log10(f in MHz) − G (dBi) − 29.79 dB/m for a 50 Ω receiver (EMC Fundamentals Guide,
/// 2024).
const FACTOR_50_OHM_DB: f64 = 29.79;
/// What a horizontally polarised wave loses on the car's vertical antenna (dB); a mixed one
/// loses nothing.
pub const HORIZONTAL_LOSS_DB: f64 = 3.0;
/// Stations weaker than this at the tuner's input are left out (dBµV).
pub const LEVEL_FLOOR: f32 = 0.0;

/// What to add to the field strength (dBµV/m) to get the tuner's input level (dBµV).
fn antenna_gain(khz: u32) -> f64 {
    match Band::of(khz) {
        Band::Am => AM_ANTENNA_GAIN_DB,
        Band::Fm => {
            let mhz = f64::from(khz) / 1000.0;
            let factor = 20.0 * mhz.log10() - FM_AERIAL_GAIN_DBI - FACTOR_50_OHM_DB;
            FM_AMPLIFIER_DB - FM_CABLE_LOSS_DB - factor
        }
    }
}

/// A station on air at the car, and the transmitter it comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct Received {
    /// The transmitter's index in the catalogue.
    pub transmitter: usize,
    pub station: Station,
}

/// The stations on air at `place`, by frequency.
pub fn on_air(catalogue: &Catalogue, place: &Position) -> Vec<Received> {
    let mut received: Vec<Received> = catalogue
        .transmitters()
        .iter()
        .enumerate()
        .filter_map(|(index, transmitter)| {
            let polarisation = match transmitter.polarisation {
                Polarisation::Horizontal => -HORIZONTAL_LOSS_DB,
                Polarisation::Vertical | Polarisation::Mixed => 0.0,
            };
            let level = (field_strength(transmitter, place)
                + antenna_gain(transmitter.khz)
                + polarisation) as f32;
            if level < LEVEL_FLOOR {
                return None;
            }
            let km = transmitter.position.distance_km(place);
            let fm = Band::of(transmitter.khz) == Band::Fm;
            let programme = transmitter.pi.filter(|_| fm).map(|pi| {
                let name = transmitter.ps.as_deref().unwrap_or(&transmitter.programme);
                let mut programme =
                    Programme::new(pi, 0, &ascii(name), &ascii(&transmitter.programme))
                        .with_af(catalogue.alternatives(index).iter().copied());
                programme.tp = transmitter.tmc;
                programme
            });
            let station = Station {
                khz: transmitter.khz,
                level: (level * 10.0).round() / 10.0,
                // the ground wave of AM comes without echoes
                multipath: if fm { multipath(index, km, place) } else { 0 },
                programme,
            };
            Some(Received { transmitter: index, station })
        })
        .collect();
    received.sort_by_key(|received| received.station.khz);
    received
}

/// How far a station's level may move before the tuners are told again (dB): a car's
/// receiver doesn't hear less.
const LEVEL_STEP: f32 = 0.5;

/// Whether the tuners would receive `new` differently from `old`: other stations, or one
/// whose level, multipath or RDS changed.
pub fn differs(old: &[Received], new: &[Received]) -> bool {
    old.len() != new.len()
        || old.iter().zip(new).any(|(old, new)| {
            let (old, new) = (&old.station, &new.station);
            old.khz != new.khz
                || (old.level - new.level).abs() >= LEVEL_STEP
                || old.multipath != new.multipath
                || old.programme != new.programme
        })
}

/// A title as radio text: in the characters every RDS decoder shows alike (German letters
/// written out, others dropped), at most 64.
pub fn rds_text(title: &str) -> Vec<u8> {
    ascii(title).bytes().take(64).collect()
}

/// `text` in printable ASCII: umlauts and ß written out, other letters without their accents
/// where that is plain, the rest dropped.
fn ascii(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            ' '..='~' => out.push(c),
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'Ä' => out.push_str("Ae"),
            'Ö' => out.push_str("Oe"),
            'Ü' => out.push_str("Ue"),
            'ß' => out.push_str("ss"),
            'à' | 'á' | 'â' | 'å' => out.push('a'),
            'è' | 'é' | 'ê' | 'ë' => out.push('e'),
            'ì' | 'í' | 'î' | 'ï' => out.push('i'),
            'ò' | 'ó' | 'ô' | 'ø' => out.push('o'),
            'ù' | 'ú' | 'û' => out.push('u'),
            'ç' => out.push('c'),
            'ñ' => out.push('n'),
            'É' => out.push('E'),
            '–' | '—' => out.push('-'),
            '‘' | '’' => out.push('\''),
            _ if c.is_whitespace() => out.push(' '),
            _ => {}
        }
    }
    out
}

/// The multipath of transmitter `index`'s signal `km` away, at `place` (%).
fn multipath(index: usize, km: f64, place: &Position) -> u8 {
    // the place to about 100 m
    let tile =
        ((place.latitude * 1000.0).round() as i64, (place.longitude * 1000.0).round() as i64);
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for value in [index as i64, tile.0, tile.1] {
        for byte in value.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    let local = (hash >> 40) as f64 / f64::from(1u32 << 24) * 15.0;
    (3.0 + km / 50.0 * 8.0 + local).clamp(0.0, 60.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transmitter::tests::catalogue;

    #[test]
    fn the_active_fm_aerial_adds_about_four_db_at_87_6_mhz() {
        assert!((antenna_gain(87_600) - 4.24).abs() < 0.01);
    }

    #[test]
    fn the_active_fm_aerial_adds_less_at_108_mhz() {
        assert!((antenna_gain(108_000) - 2.42).abs() < 0.01);
    }

    #[test]
    fn the_am_aerial_loses_ten_db() {
        assert!((antenna_gain(1440) + 10.0).abs() < 0.01);
    }

    #[test]
    fn near_the_towers_everything_is_received_far_away_nothing() {
        let catalogue = catalogue();
        let tower = catalogue.transmitters()[0].position;
        let near = on_air(&catalogue, &tower.moved(90.0, 5.0));
        let frequencies: Vec<u32> = near.iter().map(|r| r.station.khz).collect();
        assert_eq!(frequencies, [1440, 89_500, 90_300, 92_300, 92_300, 93_000]);
        let ndr = &near[2].station;
        assert!((ndr.level - 93.0).abs() < 0.1, "{}", ndr.level);
        let programme = ndr.programme.as_ref().unwrap();
        assert_eq!(
            (programme.pi, &programme.ps, programme.text.as_slice(), programme.tp),
            (0xd451, b"NDR 90,3", &b"NDR 90,3"[..], true)
        );
        assert!(
            !near[1].station.programme.as_ref().unwrap().tp,
            "stations without the TMC flag keep TP clear"
        );
        assert!(near[0].station.programme.is_none(), "no RDS on AM");
        assert_eq!(
            near[5].station.programme.as_ref().unwrap().ps,
            *b"Local FM",
            "the name without a PS"
        );
        assert!(on_air(&catalogue, &Position::new(40.0, 0.0)).is_empty());
    }

    #[test]
    fn only_a_change_the_tuners_would_notice_counts() {
        let catalogue = catalogue();
        let tower = catalogue.transmitters()[0].position;
        let stations = |place: &Position| on_air(&catalogue, place);
        let here = stations(&tower.moved(90.0, 20.0));
        assert!(!differs(&here, &here.clone()));
        assert!(differs(&[], &here));
        let mut louder = here.clone();
        louder[1].station.level += LEVEL_STEP;
        assert!(differs(&here, &louder));
        let mut nearly = here.clone();
        nearly[1].station.level += LEVEL_STEP / 2.0;
        assert!(!differs(&here, &nearly));
        assert!(differs(&here, &stations(&tower.moved(90.0, 60.0))));
    }

    #[test]
    fn radio_text_is_plain_ascii() {
        assert_eq!(
            rds_text("Die Ärzte – Männer sind Schweine"),
            b"Die Aerzte - Maenner sind Schweine"
        );
        assert_eq!(rds_text("Café\tdel Mar ★"), b"Cafe del Mar ");
        assert_eq!(rds_text(&"x".repeat(80)).len(), 64);
    }

    #[test]
    fn levels_fall_with_distance_and_multipath_varies_from_place_to_place() {
        let catalogue = catalogue();
        let tower = catalogue.transmitters()[0].position;
        let level = |km: f64| {
            let place = tower.moved(45.0, km);
            on_air(&catalogue, &place)
                .into_iter()
                .find(|r| r.transmitter == 0)
                .map(|r| r.station.level)
        };
        assert!(level(10.0) > level(50.0) && level(50.0) > level(100.0));
        assert_eq!(level(800.0), None);
        let multipaths: Vec<u8> = (0..20)
            .map(|step| multipath(0, 30.0, &tower.moved(0.0, 30.0 + f64::from(step) * 0.2)))
            .collect();
        assert!(multipaths.iter().any(|&m| m != multipaths[0]), "{multipaths:?}");
        assert!(multipaths.iter().all(|&m| (7..=23).contains(&m)), "{multipaths:?}");
        assert_eq!(multipath(0, 30.0, &tower), multipath(0, 30.0, &tower), "the same place alike");
    }
}
