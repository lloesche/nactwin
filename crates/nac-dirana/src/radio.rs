//! The Dirana3's AM/FM tuners: what they receive where they are tuned.
//!
//! The host tunes a tuner by writing its MODE register (the tuning action in bits 6–4, the band
//! in bits 2–0) and the frequency after it (FM in 10 kHz, AM in kHz). It never asks the tuner
//! for a station: to search, it tunes frequency after frequency and judges each by the
//! reception quality it reads.
//!
//! What a tuner receives is worked out from the stations on air ([`crate::stations`]), each with
//! its level at the antenna, as a receiver sees them ([`Reception::at`]): the strongest station
//! within the capture range is the wanted one; the others on the same channel and, weakened by
//! the tuner's selectivity, on the neighbouring ones interfere with it, as does the noise floor.
//! The level the tuner reports is all of that together, the quality follows the wanted signal's
//! distance from the rest (its signal-to-noise ratio, SNR) and its echoes (multipath): stereo
//! from [`STEREO_SNR`] on, RDS from [`RDS_SNR`], every group only from [`RDS_CLEAN_SNR`] on.
//! When the stations change (the car moves), the tuners keep their frequency and receive anew.
//!
//! An AF update is the exception to tuning: the tuner looks at the frequency for a few
//! milliseconds and goes back to its own. The status then says that the quality registers hold
//! that sample, until the host has read them or tunes.
//!
//! The tuner's read registers, from subaddress 0 (FM; AM stops after the quality):
//!
//! | Byte | Register | Here |
//! |---|---|---|
//! | 0 | status: quality read status (bits 7–5: 5 for FM, 7 for AM once measured; 7 on FM for an AF update's sample), RDS data available (bit 4), stereo (bit 3) | measured at once |
//! | 1 | level, 16 + 2 × dBµV (0.5 dB/LSB from −8 dBµV) | everything at the frequency, wanted or not |
//! | 2 | ultrasonic noise | from the SNR: low on a clean signal, high on noise |
//! | 3 | multipath | the wanted station's, high on noise |
//! | 4 | frequency offset | 0 on a station |
//! | 5 | IF bandwidth (bits 7–4) | wide |
//! | 6 | modulation | |
//! | 7 | RDS status: data available (bit 7), synchronised (bit 4) | while a group waits |
//! | 8–15 | RDS blocks A–D, big-endian | the group |
//! | 16 | RDS block errors, two bits a block | none: a damaged group is lost |
//!
//! A station sends an RDS group every 87.6 ms (11.4 groups a second); one waits to be read at
//! most, as in the chip's buffer: a host that reads slowly misses groups, as a real one would.

use std::ops::Range;
use std::time::{Duration, Instant};

use crate::rds::{Group, Transmitter};
use crate::stations::{Band, Station};

/// The read registers from subaddress 0.
pub const STATUS_SIZE: usize = 19;
/// Where the RDS blocks are among them.
const RDS_BLOCKS: Range<usize> = 8..16;
/// Where the quality registers are among them.
const QUALITY: Range<usize> = 1..7;
/// The time between two RDS groups.
const GROUP_INTERVAL: Duration = Duration::from_micros(87_600);

/// The SNR (dB) from which an FM station is received in stereo.
pub const STEREO_SNR: f32 = 20.0;
/// The SNR from which RDS is decoded, and from which no group is lost.
pub const RDS_SNR: f32 = 10.0;
pub const RDS_CLEAN_SNR: f32 = 22.0;
/// Below this SNR the tuner hears no station, only noise.
const DETECT_SNR: f32 = 3.0;

/// A band as the tuner receives it.
struct BandModel {
    /// How far off a station the tuner still takes it for the one tuned (kHz).
    capture_khz: u32,
    /// The level of the noise the tuner reads on an empty channel (dBµV): its own and the
    /// car's.
    noise_floor: f32,
    /// How much weaker a station `n` channels away comes through (dB), for n = 1, 2, …
    selectivity: &'static [f32],
    channel_khz: u32,
}

impl BandModel {
    fn of(band: Band) -> &'static BandModel {
        // FM input noise floor (14.3 dBµV): thermal noise kT0B over a 120 kHz IF bandwidth in
        // 50 Ω (-16.2 dBµV) plus ITU-R P.372-16 residential man-made noise at 100 MHz
        // (Fam = 17.1 dB, combined with the reference active aerial's 3.5 dB LNA noise figure ->
        // 17.2 dB), amplified by the same active aerial gain less RG174 cable loss (+13.3 dB)
        // applied to incoming signals.
        // Adjacent-channel rejection (12, 38, 52, 65 dB at ±100, ±200, ±300, ±400 kHz):
        // ITU-R BS.412-9 Table 3 stereophonic steady-interference protection ratios (±75 kHz
        // maximum deviation, curve S1) relative to co-channel (45 dB): 45 - 33, 45 - 7,
        // 45 - (-7), and 45 - (-20) dB.
        const FM: BandModel = BandModel {
            capture_khz: 25,
            noise_floor: 14.3,
            selectivity: &[12.0, 38.0, 52.0, 65.0],
            channel_khz: 100,
        };
        const AM: BandModel = BandModel {
            capture_khz: 2,
            noise_floor: 20.0,
            selectivity: &[35.0, 60.0],
            channel_khz: 9,
        };
        match band {
            Band::Fm => &FM,
            Band::Am => &AM,
        }
    }

    /// How much weaker a station `distance` kHz off the tuned frequency comes through, if at
    /// all.
    fn attenuation(&self, distance: u32) -> Option<f32> {
        if distance <= self.capture_khz {
            return Some(0.0);
        }
        let channels = ((distance + self.capture_khz) / self.channel_khz).max(1);
        self.selectivity.get(channels.checked_sub(1)? as usize).copied()
    }
}

/// A tuner's write registers: 32 subaddresses, MODE (tuning action and band), then FREQ (two
/// bytes, big-endian), then its other settings.
pub const REGISTERS: usize = 0x20;
const MODE: usize = 0;
const FREQ: usize = 1;

/// What a write of MODE asks for: its action (bits 6–4: 0 none, then preset, search, AF update,
/// jump, check) and band (bits 2–0: 0 FM, 2–4 the AM bands, 7 off).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    /// No tuning action, or a band the firmware doesn't use (1, 5, 6): the tuner stays.
    Keep,
    Off,
    /// Samples another frequency's quality; the tuner stays on its own.
    Sample(Channel),
    Tune(Channel),
}

impl Command {
    fn decode(mode: u8, frequency: u16) -> Self {
        let frequency = u32::from(frequency);
        match ((mode >> 4) & 7, mode & 7) {
            (_, 7) => Command::Off,
            (0, _) => Command::Keep,
            (3, 0) => Command::Sample(Channel { band: Band::Fm, khz: frequency * 10 }),
            (_, 0) => Command::Tune(Channel { band: Band::Fm, khz: frequency * 10 }),
            (_, 2..=4) => Command::Tune(Channel { band: Band::Am, khz: frequency }),
            _ => Command::Keep,
        }
    }
}

/// A frequency in a band.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    pub band: Band,
    pub khz: u32,
}

/// What a tuner receives at a frequency.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reception {
    /// Everything at the frequency (dBµV).
    pub level: f32,
    /// The station received, by its index in the list, and its SNR (dB); `None` on noise.
    pub station: Option<(usize, f32)>,
    /// The station's multipath (%).
    multipath: u8,
}

impl Reception {
    /// What a tuner at `channel` receives of `stations`.
    pub fn at(channel: Channel, stations: &[Station]) -> Self {
        let model = BandModel::of(channel.band);
        // Each station's level as it comes through, by index.
        let heard: Vec<(usize, f32)> = stations
            .iter()
            .enumerate()
            .filter(|(_, station)| Band::of(station.khz) == channel.band)
            .filter_map(|(index, station)| {
                let attenuation = model.attenuation(station.khz.abs_diff(channel.khz))?;
                Some((index, station.level - attenuation))
            })
            .collect();
        let floor = power(model.noise_floor);
        let total = heard.iter().map(|&(_, level)| power(level)).sum::<f64>() + floor;
        let wanted = heard
            .iter()
            .filter(|&&(index, _)| stations[index].khz.abs_diff(channel.khz) <= model.capture_khz)
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let station = wanted.and_then(|&(index, level)| {
            let snr = level - decibels(total - power(level));
            (snr >= DETECT_SNR).then_some((index, snr))
        });
        Reception {
            level: decibels(total),
            station,
            multipath: station.map_or(0, |(index, _)| stations[index].multipath),
        }
    }

    /// The SNR of the station received, if one is.
    pub fn snr(&self) -> Option<f32> {
        self.station.map(|(_, snr)| snr)
    }

    /// The quality registers, bytes 1 to 6.
    fn registers(&self) -> [u8; 6] {
        // Dirana3 (SAF775x / TEF6638) LEVEL register: 0.5 dB/LSB with −8 dBµV at 0 (0 dBµV at 16).
        let level = (16.0 + 2.0 * self.level).round().clamp(0.0, 255.0) as u8;
        match self.snr() {
            Some(snr) => {
                let noise = (90.0 - (snr - 6.0) * 2.2).round().clamp(4.0, 90.0) as u8;
                [level, noise, self.multipath, 0, 0x80, 0x50]
            }
            None => [level, 90, 70, 45, 0x80, 0x08],
        }
    }
}

/// Whether a read of `range` takes in any of `registers`.
fn overlap(range: &Range<usize>, registers: &Range<usize>) -> bool {
    range.start < registers.end && range.end > registers.start
}

/// Signal power relative to 1 µV², from dBµV, and back.
fn power(dbuv: f32) -> f64 {
    10f64.powf(f64::from(dbuv) / 10.0)
}

fn decibels(power: f64) -> f32 {
    (10.0 * power.max(1e-12).log10()) as f32
}

/// One tuner: its write registers, and what it receives while it is on.
#[derive(Debug, Default)]
pub struct Tuner {
    registers: [u8; REGISTERS],
    on: Option<Tuned>,
}

/// A tuner that is on.
#[derive(Debug)]
struct Tuned {
    channel: Channel,
    reception: Reception,
    /// What an AF update found at another frequency, until the host reads it or tunes.
    sample: Option<Reception>,
    /// The station's RDS, where it sends any.
    rds: Option<Transmitter>,
    /// The group waiting to be read, and when the next one comes.
    waiting: Option<Group>,
    next_group: Instant,
    /// Decides which groups a weak signal loses (a xorshift generator's state).
    fading: u32,
}

impl Tuner {
    /// The frequency the tuner is on, if it is on.
    pub fn channel(&self) -> Option<Channel> {
        self.on.as_ref().map(|tuned| tuned.channel)
    }

    /// The frequency the tuner is on (kHz), if it is on.
    pub fn khz(&self) -> Option<u32> {
        self.channel().map(|channel| channel.khz)
    }

    /// What the tuner receives, if it is on.
    pub fn reception(&self) -> Option<Reception> {
        self.on.as_ref().map(|tuned| tuned.reception)
    }

    /// The name of the station received, if it sends one the tuner decodes.
    pub fn station_name(&self) -> Option<String> {
        let programme = self.on.as_ref()?.rds.as_ref()?.programme();
        Some(String::from_utf8_lossy(&programme.ps).trim_end().to_owned())
    }

    /// The write registers, as written.
    pub fn registers(&self) -> &[u8; REGISTERS] {
        &self.registers
    }

    /// The host writes `data` from register `register` on (what runs past the last one is
    /// lost). Writing MODE tunes, or samples another frequency, with the frequency written with
    /// it or before. Returns whether the tuner went to another frequency or off.
    pub fn write(
        &mut self,
        register: usize,
        data: &[u8],
        stations: &[Station],
        now: Instant,
    ) -> bool {
        let end = (register + data.len()).min(REGISTERS);
        let Some(written) = data.get(..end.saturating_sub(register)) else { return false };
        self.registers[register..end].copy_from_slice(written);
        if register != MODE || data.is_empty() {
            return false;
        }
        let frequency = u16::from_be_bytes([self.registers[FREQ], self.registers[FREQ + 1]]);
        match Command::decode(self.registers[MODE], frequency) {
            Command::Keep => false,
            Command::Off => self.on.take().is_some(),
            Command::Sample(channel) => {
                if let Some(tuned) = &mut self.on {
                    tuned.sample = Some(Reception::at(channel, stations));
                }
                false
            }
            Command::Tune(channel) => {
                if let Some(tuned) = self.on.as_mut().filter(|tuned| tuned.channel == channel) {
                    tuned.sample = None;
                    return false;
                }
                self.on = Some(Tuned::new(channel, stations, now));
                true
            }
        }
    }

    /// The stations on air changed: the tuner receives anew where it is.
    pub fn receive(&mut self, stations: &[Station]) {
        if let Some(tuned) = &mut self.on {
            tuned.receive(stations);
        }
    }

    /// The read registers from subaddress 0; a read of `range` that covers the RDS blocks takes
    /// the waiting group.
    pub fn read(&mut self, range: Range<usize>, now: Instant) -> [u8; STATUS_SIZE] {
        match &mut self.on {
            Some(tuned) => tuned.read(range, now),
            None => [0; STATUS_SIZE],
        }
    }
}

impl Tuned {
    fn new(channel: Channel, stations: &[Station], now: Instant) -> Self {
        let mut tuned = Tuned {
            channel,
            reception: Reception::at(channel, stations),
            sample: None,
            rds: None,
            waiting: None,
            next_group: now + GROUP_INTERVAL,
            fading: channel.khz | 1,
        };
        tuned.receive(stations);
        tuned
    }

    /// Receives `stations`: the station decoded goes on sending where it is the same (its
    /// programme identification), with what it now sends.
    fn receive(&mut self, stations: &[Station]) {
        self.reception = Reception::at(self.channel, stations);
        let programme = self
            .reception
            .station
            .filter(|&(_, snr)| snr >= RDS_SNR)
            .and_then(|(index, _)| stations[index].programme.clone());
        match (programme, &mut self.rds) {
            (Some(programme), Some(rds)) if rds.programme().pi == programme.pi => {
                rds.update(programme);
            }
            (programme, rds) => {
                *rds = programme.map(Transmitter::new);
                self.waiting = None;
            }
        }
    }

    fn read(&mut self, range: Range<usize>, now: Instant) -> [u8; STATUS_SIZE] {
        self.receive_rds(now);
        let measured: u8 = match (self.channel.band, self.sample) {
            (Band::Fm, None) => 5,
            (Band::Am, _) | (Band::Fm, Some(_)) => 7,
        };
        let stereo = self.channel.band == Band::Fm
            && self.reception.snr().is_some_and(|snr| snr >= STEREO_SNR);
        let mut registers = [0; STATUS_SIZE];
        registers[0] =
            measured << 5 | u8::from(self.waiting.is_some()) << 4 | u8::from(stereo) << 3;
        registers[QUALITY].copy_from_slice(&self.sample.unwrap_or(self.reception).registers());
        if overlap(&range, &QUALITY) {
            self.sample = None;
        }
        if let Some(group) = self.waiting {
            // available and synchronised
            registers[7] = 0x90;
            for (i, block) in group.iter().enumerate() {
                registers[8 + 2 * i..10 + 2 * i].copy_from_slice(&block.to_be_bytes());
            }
            if overlap(&range, &RDS_BLOCKS) {
                self.waiting = None;
            }
        }
        registers
    }

    /// The groups the station has sent until `now`: the latest waits, earlier ones are lost,
    /// as are those a weak signal damages.
    fn receive_rds(&mut self, now: Instant) {
        let Some(transmitter) = &mut self.rds else { return };
        let snr = self.reception.snr().unwrap_or(0.0);
        let clean = ((snr - RDS_SNR) / (RDS_CLEAN_SNR - RDS_SNR)).clamp(0.0, 1.0);
        // A host that stopped reading for long doesn't make the transmitter catch up.
        if now.saturating_duration_since(self.next_group) > GROUP_INTERVAL * 4 {
            self.next_group = now;
        }
        while self.next_group <= now {
            let group = transmitter.next_group();
            if chance(&mut self.fading) < clean {
                self.waiting = Some(group);
            }
            self.next_group += GROUP_INTERVAL;
        }
    }
}

/// The next number of a xorshift generator, in `0.0..1.0`.
fn chance(state: &mut u32) -> f32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    (*state >> 8) as f32 / (1u32 << 24) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rds::Programme;
    use crate::stations;

    /// MODE and FREQ written: a preset of `frequency` in band `band`.
    fn tune_in(
        tuner: &mut Tuner,
        band: u8,
        frequency: u16,
        list: &[Station],
        now: Instant,
    ) -> bool {
        let [high, low] = frequency.to_be_bytes();
        tuner.write(MODE, &[1 << 4 | band, high, low], list, now)
    }

    fn tune(tuner: &mut Tuner, band: u8, frequency: u16, now: Instant) -> bool {
        tune_in(tuner, band, frequency, &stations::parse(stations::DEFAULT).unwrap(), now)
    }

    fn tuned(mhz_10khz: u16) -> (Tuner, Instant) {
        let now = Instant::now();
        let mut tuner = Tuner::default();
        assert!(tune(&mut tuner, 0, mhz_10khz, now));
        (tuner, now)
    }

    fn fm(khz: u32, level: f32) -> Station {
        Station { level, ..Station::new(khz, Some(Programme::new(khz as u16, 0, "S", ""))) }
    }

    fn at(khz: u32, stations: &[Station]) -> Reception {
        Reception::at(Channel { band: Band::Fm, khz }, stations)
    }

    #[test]
    fn a_station_is_received_where_it_is_on_air() {
        let (mut tuner, now) = tuned(8760);
        assert_eq!(tuner.khz(), Some(87_600));
        let status = tuner.read(0..6, now);
        assert_eq!(status[0] >> 5, 5, "FM quality measured");
        assert_ne!(status[0] & 0x08, 0, "stereo");
        assert_eq!(status[1], 116, "16 + 2 * 50 dBµV");
        assert!(status[2] < 30 && status[3] < 20);
        assert_eq!(tuner.station_name().as_deref(), Some("TWIN FM"));
    }

    #[test]
    fn level_register_uses_dirana3_half_db_scale() {
        let now = Instant::now();
        let level_byte = |dbuv: f32| {
            let mut tuner = Tuner::default();
            tune_in(&mut tuner, 0, 9030, &[fm(90_300, dbuv)], now);
            tuner.read(0..2, now)[1]
        };
        // 0.5 dB/LSB from -8 dBµV (0 dBµV = 16, 45 dBµV = 106, clamped at 255).
        assert_eq!(level_byte(45.0), 106);
        assert_eq!(level_byte(67.9), 152);
        assert_eq!(level_byte(87.6), 191);
        assert_eq!(level_byte(130.0), 255);
    }

    #[test]
    fn noise_between_stations() {
        let (mut tuner, now) = tuned(8800);
        let status = tuner.read(0..6, now);
        assert_eq!(status[0] & 0x18, 0, "no stereo, no RDS");
        assert_eq!(status[1], 45, "16 + 2 * 14.3 dBµV FM noise floor");
        assert!(status[2] > 50);
        assert!(tuner.station_name().is_none());
        assert_eq!(tuner.reception().unwrap().snr(), None);
    }

    #[test]
    fn the_strongest_station_on_a_channel_wins_and_the_others_interfere() {
        let alone = at(90_300, &[fm(90_300, 60.0)]);
        assert!((alone.snr().unwrap() - 45.7).abs() < 0.1, "60 dBµV over the 14.3 dBµV floor");
        // a weaker one on the same channel: the stronger one is heard, at a lower SNR
        let both = [fm(90_300, 40.0), fm(90_300, 60.0)];
        let shared = at(90_300, &both);
        assert_eq!(shared.station.unwrap().0, 1);
        assert!((shared.snr().unwrap() - 20.0).abs() < 0.1);
        assert!(shared.level > 60.0, "the level is everything at the frequency");
        // ITU-R BS.412-9 Table 3 (stereo steady S1): 12 dB at 100 kHz, 38 dB at 200 kHz,
        // 52 dB at 300 kHz, 65 dB at 400 kHz, and negligible beyond 400 kHz.
        let adj1 = at(90_300, &[fm(90_300, 40.0), fm(90_400, 42.0)]);
        assert!((adj1.snr().unwrap() - 9.9).abs() < 0.2, "{:?}", adj1.snr());
        let adj2 = at(90_300, &[fm(90_300, 40.0), fm(90_500, 68.0)]);
        assert!((adj2.snr().unwrap() - 9.9).abs() < 0.2, "{:?}", adj2.snr());
        let adj3 = at(90_300, &[fm(90_300, 40.0), fm(90_600, 82.0)]);
        assert!((adj3.snr().unwrap() - 9.9).abs() < 0.2, "{:?}", adj3.snr());
        let adj4 = at(90_300, &[fm(90_300, 40.0), fm(90_700, 95.0)]);
        assert!((adj4.snr().unwrap() - 9.9).abs() < 0.2, "{:?}", adj4.snr());
        assert!(at(90_300, &[fm(90_300, 40.0), fm(90_800, 110.0)]).snr().unwrap() > 25.6);
        // a station drowned by a stronger neighbour isn't heard at all
        assert_eq!(at(90_300, &[fm(90_300, 30.0), fm(90_400, 60.0)]).station, None);
        // nor is one below the noise
        assert_eq!(at(90_300, &[fm(90_300, 10.0)]).station, None);
    }

    #[test]
    fn a_strong_neighbour_raises_the_level_but_not_the_quality() {
        let now = Instant::now();
        let mut tuner = Tuner::default();
        let stations = [fm(90_300, 75.0), fm(90_400, 30.0)];
        tune_in(&mut tuner, 0, 9040, &stations, now);
        let status = tuner.read(0..7, now);
        assert!(status[1] > 140, "the neighbour's level: {}", status[1]);
        assert!(status[2] > 50, "noise");
        assert!(status[3] > 50, "multipath");
    }

    #[test]
    fn moving_to_another_station_on_the_same_frequency_discards_the_waiting_group() {
        let now = Instant::now();
        let mut tuner = Tuner::default();
        let north = stations::parse("90.3 | F101 | 0 | NORTH").unwrap();
        let south = stations::parse("90.3 | F102 | 0 | SOUTH FM").unwrap();
        tune_in(&mut tuner, 0, 9030, &north, now);
        let moved = now + GROUP_INTERVAL;
        assert_ne!(tuner.read(0..1, moved)[0] & 0x10, 0);
        tuner.receive(&south);
        assert_eq!(tuner.read(0..STATUS_SIZE, moved)[0] & 0x10, 0);
        let next = tuner.read(0..STATUS_SIZE, moved + GROUP_INTERVAL);
        assert_eq!(&next[8..10], &[0xf1, 0x02], "the new PI");
    }

    #[test]
    fn quality_follows_the_signal() {
        let now = Instant::now();
        let read = |level: f32| {
            let mut tuner = Tuner::default();
            tune_in(&mut tuner, 0, 9030, &[fm(90_300, level)], now);
            tuner.read(0..7, now)
        };
        let (strong, fair, weak) = (read(70.0), read(38.0), read(26.0));
        assert_ne!(strong[0] & 0x08, 0, "stereo");
        assert_ne!(fair[0] & 0x08, 0, "stereo from 20 dB SNR");
        assert_eq!(weak[0] & 0x08, 0, "mono");
        assert!(strong[2] < fair[2] && fair[2] < weak[2], "noise rises as the signal falls");
        assert!(strong[1] > fair[1] && fair[1] > weak[1]);
    }

    #[test]
    fn rds_comes_with_a_clean_enough_signal() {
        let now = Instant::now();
        let groups = |level: f32| {
            let mut tuner = Tuner::default();
            tune_in(&mut tuner, 0, 9030, &[fm(90_300, level)], now);
            (1..=200)
                .filter(|&i| {
                    let later = now + GROUP_INTERVAL * i;
                    tuner.read(0..STATUS_SIZE, later)[0] & 0x10 != 0
                })
                .count()
        };
        assert_eq!(groups(60.0), 200, "every group");
        let some = groups(14.3 + 16.0);
        assert!((50..170).contains(&some), "a weak signal loses some ({some})");
        assert_eq!(groups(14.3 + 8.0), 0, "below the threshold none");
    }

    #[test]
    fn a_moving_car_receives_anew_where_it_is_tuned() {
        let now = Instant::now();
        let mut tuner = Tuner::default();
        let near = [fm(90_300, 60.0)];
        tune_in(&mut tuner, 0, 9030, &near, now);
        assert!(tuner.station_name().is_some());
        let mut faded = near.clone();
        faded[0].level = 9.0;
        tuner.receive(&faded);
        assert_eq!(tuner.reception().unwrap().snr(), None);
        assert!(tuner.station_name().is_none(), "no RDS without a station");
        // a new text from the same station keeps it going
        let mut changed = near.clone();
        changed[0].programme.as_mut().unwrap().text = b"news".to_vec();
        tuner.receive(&near);
        tuner.receive(&changed);
        assert_eq!(tuner.khz(), Some(90_300));
        assert_eq!(tuner.on.as_ref().unwrap().rds.as_ref().unwrap().programme().text, b"news");
    }

    #[test]
    fn rds_groups_arrive_at_the_station_rate() {
        let (mut tuner, start) = tuned(8760);
        assert_eq!(tuner.read(0..1, start)[0] & 0x10, 0, "nothing yet");
        let later = start + GROUP_INTERVAL;
        assert_ne!(tuner.read(0..1, later)[0] & 0x10, 0, "a group waits");
        let full = tuner.read(0..STATUS_SIZE, later);
        assert_eq!(full[7], 0x90);
        assert_eq!(u16::from_be_bytes([full[8], full[9]]), 0xf201, "block A is the PI");
        assert_eq!(&full[14..16], b"TW", "the first name segment");
        assert_eq!(full[16], 0, "no errors");
        assert_eq!(tuner.read(0..1, later)[0] & 0x10, 0, "taken");
        // a slow reader gets the latest group only
        let much_later = later + GROUP_INTERVAL * 20;
        tuner.read(0..STATUS_SIZE, much_later);
        assert_eq!(tuner.read(0..1, much_later)[0] & 0x10, 0);
    }

    #[test]
    fn am_reads_in_kilohertz() {
        let now = Instant::now();
        let mut tuner = Tuner::default();
        tune(&mut tuner, 4, 1440, now);
        let status = tuner.read(0..5, now);
        assert_eq!(status[0] >> 5, 7, "AM quality measured");
        assert_eq!(status[1], 116, "16 + 2 * 50 dBµV");
        assert!(tune(&mut tuner, 7, 0, now), "off");
        assert_eq!(tuner.khz(), None);
        assert_eq!(tuner.read(0..5, now)[0], 0);
    }

    #[test]
    fn an_af_update_samples_another_frequency_and_stays() {
        let now = Instant::now();
        let mut tuner = Tuner::default();
        let list = [fm(94_200, 68.0), fm(95_600, 39.0)];
        let af_update = [3 << 4, 0x25, 0x58];
        assert!(!tuner.write(MODE, &af_update, &list, now), "off, there is nothing to go back to");
        assert_eq!(tuner.khz(), None);
        tune_in(&mut tuner, 0, 9420, &list, now);
        assert!(!tuner.write(MODE, &af_update, &list, now));
        assert_eq!(tuner.khz(), Some(94_200));
        assert_eq!(tuner.read(0..1, now)[0] >> 5, 7, "the sample is there");
        let sample = tuner.read(0..5, now);
        assert_eq!((sample[0] >> 5, sample[1]), (7, 94), "95.6 MHz, until it is read");
        let own = tuner.read(0..5, now);
        assert_eq!((own[0] >> 5, own[1]), (5, 152), "94.2 MHz again");
    }

    #[test]
    fn tuning_to_the_same_frequency_drops_an_unread_sample() {
        let now = Instant::now();
        let mut tuner = Tuner::default();
        let list = [fm(94_200, 68.0), fm(95_600, 39.0)];
        tune_in(&mut tuner, 0, 9420, &list, now);
        tuner.write(MODE, &[3 << 4, 0x25, 0x58], &list, now);
        assert!(!tune_in(&mut tuner, 0, 9420, &list, now), "it stays where it is");
        let own = tuner.read(0..5, now);
        assert_eq!((own[0] >> 5, own[1]), (5, 152), "94.2 MHz, not the sample of 95.6 MHz");
    }

    #[test]
    fn mode_decides_what_a_write_does() {
        let (mut tuner, now) = tuned(8760);
        let list = stations::parse(stations::DEFAULT).unwrap();
        assert!(!tuner.write(MODE, &[0x00, 0x23, 0x9e], &list, now), "no action");
        assert!(!tuner.write(FREQ, &[0x23, 0x9e], &list, now), "a frequency alone");
        assert!(!tune(&mut tuner, 0, 8760, now), "the same frequency again");
        assert!(!tune(&mut tuner, 5, 1000, now), "a band the firmware doesn't use");
        assert_eq!(tuner.khz(), Some(87_600));
        assert_eq!(tuner.registers()[..3], [0x15, 0x03, 0xe8], "kept as written");
        assert!(!tuner.write(0x1e, &[1, 2, 3], &list, now), "past the last register");
        assert_eq!(tuner.registers()[0x1e..], [1, 2]);
    }
}
