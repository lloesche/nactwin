//! The Dirana3's AM/FM tuners: what they receive where they are tuned.
//!
//! The host tunes a tuner by writing its MODE register (the tuning action in bits 6–4, the band
//! in bits 2–0) and the frequency after it (FM in 10 kHz, AM in kHz). It never asks the tuner
//! for a station: to search, it tunes frequency after frequency and judges each by the
//! reception quality it reads. A tuner reads a station from the station list where one is on
//! air, noise elsewhere.
//!
//! The tuner's read registers, from subaddress 0 (FM; AM stops after the quality):
//!
//! | Byte | Register | Here |
//! |---|---|---|
//! | 0 | status: quality read status (bits 7–5: 5 for FM, 7 for AM once measured), RDS data available (bit 4), stereo (bit 3) | measured at once |
//! | 1 | level, 16 + dBµV | the station's, or the noise floor |
//! | 2, 3 | ultrasonic noise, multipath | low on a station, high on noise |
//! | 4 | frequency offset | 0 on a station |
//! | 5 | IF bandwidth (bits 7–4) | wide |
//! | 6 | modulation | |
//! | 7 | RDS status: data available (bit 7), synchronised (bit 4) | while a group waits |
//! | 8–15 | RDS blocks A–D, big-endian | the group |
//! | 16 | RDS block errors, two bits a block | none |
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
/// How far off a station a tuner still receives it (kHz).
const FM_CAPTURE_KHZ: u32 = 25;
const AM_CAPTURE_KHZ: u32 = 2;
/// The time between two RDS groups.
const GROUP_INTERVAL: Duration = Duration::from_micros(87_600);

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
    Tune(Channel),
}

impl Command {
    fn decode(mode: u8, frequency: u16) -> Self {
        let frequency = u32::from(frequency);
        match ((mode >> 4) & 7, mode & 7) {
            (_, 7) => Command::Off,
            (0, _) => Command::Keep,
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

/// The reception at a frequency, in register units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reception {
    level: u8,
    noise: u8,
    multipath: u8,
    offset: u8,
}

/// A station's reception, and the noise between stations.
const ON_AIR: Reception = Reception { level: 16 + 50, noise: 8, multipath: 6, offset: 0 };
const NOISE: Reception = Reception { level: 16 + 8, noise: 90, multipath: 70, offset: 45 };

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
    /// The station's RDS, where it sends any.
    rds: Option<Transmitter>,
    /// The group waiting to be read, and when the next one comes.
    waiting: Option<Group>,
    next_group: Instant,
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

    /// The name of the station received, if it sends one.
    pub fn station_name(&self) -> Option<String> {
        let programme = self.on.as_ref()?.rds.as_ref()?.programme();
        Some(String::from_utf8_lossy(&programme.ps).trim_end().to_owned())
    }

    /// The write registers, as written.
    pub fn registers(&self) -> &[u8; REGISTERS] {
        &self.registers
    }

    /// The host writes `data` from register `register` on (what runs past the last one is
    /// lost). Writing MODE tunes, with the frequency written with it or before. Returns whether
    /// the tuner went to another frequency or off.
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
            Command::Tune(channel) if self.channel() == Some(channel) => false,
            Command::Tune(channel) => {
                self.on = Some(Tuned::new(channel, stations, now));
                true
            }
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
        let capture = match channel.band {
            Band::Fm => FM_CAPTURE_KHZ,
            Band::Am => AM_CAPTURE_KHZ,
        };
        let station = stations.iter().find(|station| {
            Band::of(station.khz) == channel.band && station.khz.abs_diff(channel.khz) <= capture
        });
        Tuned {
            channel,
            reception: if station.is_some() { ON_AIR } else { NOISE },
            rds: station.and_then(|station| station.programme.clone()).map(Transmitter::new),
            waiting: None,
            next_group: now + GROUP_INTERVAL,
        }
    }

    fn read(&mut self, range: Range<usize>, now: Instant) -> [u8; STATUS_SIZE] {
        self.receive_rds(now);
        let reception = self.reception;
        let measured: u8 = match self.channel.band {
            Band::Fm => 5,
            Band::Am => 7,
        };
        let stereo = self.channel.band == Band::Fm && reception == ON_AIR;
        let mut registers = [0; STATUS_SIZE];
        registers[0] =
            measured << 5 | u8::from(self.waiting.is_some()) << 4 | u8::from(stereo) << 3;
        registers[1] = reception.level;
        registers[2] = reception.noise;
        registers[3] = reception.multipath;
        registers[4] = reception.offset;
        registers[5] = 0x80;
        registers[6] = if reception == ON_AIR { 0x50 } else { 0x08 };
        if let Some(group) = self.waiting {
            // available and synchronised
            registers[7] = 0x90;
            for (i, block) in group.iter().enumerate() {
                registers[8 + 2 * i..10 + 2 * i].copy_from_slice(&block.to_be_bytes());
            }
            if range.start < RDS_BLOCKS.end && range.end > RDS_BLOCKS.start {
                self.waiting = None;
            }
        }
        registers
    }

    /// The groups the station has sent until `now`: the latest waits, earlier ones are lost.
    fn receive_rds(&mut self, now: Instant) {
        let Some(transmitter) = &mut self.rds else { return };
        // A host that stopped reading for long doesn't make the transmitter catch up.
        if now.saturating_duration_since(self.next_group) > GROUP_INTERVAL * 4 {
            self.next_group = now;
        }
        while self.next_group <= now {
            self.waiting = Some(transmitter.next_group());
            self.next_group += GROUP_INTERVAL;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stations;

    /// MODE and FREQ written: a preset of `frequency` in band `band`.
    fn tune(tuner: &mut Tuner, band: u8, frequency: u16, now: Instant) -> bool {
        let list = stations::parse(stations::DEFAULT).unwrap();
        let [high, low] = frequency.to_be_bytes();
        tuner.write(MODE, &[1 << 4 | band, high, low], &list, now)
    }

    fn tuned(mhz_10khz: u16) -> (Tuner, Instant) {
        let now = Instant::now();
        let mut tuner = Tuner::default();
        assert!(tune(&mut tuner, 0, mhz_10khz, now));
        (tuner, now)
    }

    #[test]
    fn a_station_is_received_where_it_is_on_air() {
        let (mut tuner, now) = tuned(8760);
        assert_eq!(tuner.khz(), Some(87_600));
        let status = tuner.read(0..6, now);
        assert_eq!(status[0] >> 5, 5, "FM quality measured");
        assert_ne!(status[0] & 0x08, 0, "stereo");
        assert_eq!(status[1], 66);
        assert!(status[2] < 20 && status[3] < 20);
        assert_eq!(tuner.station_name().as_deref(), Some("TWIN FM"));
    }

    #[test]
    fn noise_between_stations() {
        let (mut tuner, now) = tuned(8800);
        let status = tuner.read(0..6, now);
        assert_eq!(status[0] & 0x18, 0, "no stereo, no RDS");
        assert!(status[1] < 30 && status[2] > 50);
        assert!(tuner.station_name().is_none());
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
        assert_eq!(status[1], 66);
        assert!(tune(&mut tuner, 7, 0, now), "off");
        assert_eq!(tuner.khz(), None);
        assert_eq!(tuner.read(0..5, now)[0], 0);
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
