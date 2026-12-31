//! The Dirana3 on the I2C bus: what it answers.
//!
//! Every message to the chip starts with an address, its first byte telling what kind:
//!
//! | First byte | Address | Write | Read |
//! |---|---|---|---|
//! | `00`–`1f`, `60`–`7f` | a tuner's register (tuner 1 from `00`, tuner 2 from `60`) | its settings: MODE, FREQ, … ([`crate::radio`]) | its status and RDS, and the identification after tuner 1's |
//! | other `20`–`df` | an audio register | its setting (and the next ones') | what was written |
//! | `e0`, register | a tuner's register, read back | | the settings written |
//! | `e1`–`ef` | the chip's control: boot commands and patches (`e1`, `ea`, `ee`, …) | accepted | firmware versions (`e2`), processing status (`e3`) |
//! | `f0`–`ff`, three bytes | a word in the chip's memories (DSP coefficients, tables) | data, word after word | what was written there |
//!
//! A read is a write of the address alone followed by the read, after a repeated start.
//! Registers and memory words go on with the next address as a message goes on, so a read finds
//! what was written at its address, whatever message wrote it.
//!
//! The chip's GPIO4 tells whether it can take a message: low while the SoC holds it in reset
//! ([`Dirana::hold_reset`]), and for a moment after each control message (boot commands,
//! patches), until it has carried it out ([`Dirana::settle`]); [`ChipEvent::Ready`] reports
//! each change.

use std::collections::BTreeMap;
use std::time::Instant;

use nac_i2c::{Device, Nack};

use crate::dsp::{self, Primary};
use crate::radio::{self, Channel, STATUS_SIZE, Tuner};
use crate::stations::Station;

/// The tuners' registers: tuner 1's from `00`, tuner 2's from `60`.
const TUNER_BASES: [u8; 2] = [0x00, 0x60];
const TUNERS: usize = TUNER_BASES.len();
/// The prefix of a read-back of tuner registers.
const READ_BACK: u8 = 0xe0;
/// The identification follows tuner 1's status registers.
const IDENTIFICATION_AT: usize = STATUS_SIZE;

/// The chip's own registers.
mod register {
    /// Firmware versions of the ARM core and the radio and audio DSPs: 19 bytes.
    pub const FIRMWARE: u8 = 0xe2;
    /// Processing status: 0 when the chip has finished what it was asked.
    pub const PROCESSING: u8 = 0xe3;
}

/// The identification: hardware type 4 (Dirana3) in the top five bits, then its variant (8,
/// the SAF775x the NAC carries) and the software ID.
const IDENTIFICATION: [u8; 3] = [4 << 3, 8 << 4, 1];

/// The firmware versions: the ARM core (major, minor, build), then three radio DSPs and two
/// audio DSPs (three bytes each). The AM/FM core knows the ARM firmware 5.2, the audio driver
/// the audio DSPs' 0.7.
const FIRMWARE: [u8; 19] = [
    0x05, 0x02, 0x00, 0x00, // ARM
    0x00, 0x05, 0x00, // radio DSP 0
    0x00, 0x05, 0x00, // radio DSP 1
    0x00, 0x05, 0x00, // radio DSP 2
    0x00, 0x07, 0x02, // audio DSP 0
    0x00, 0x07, 0x02, // audio DSP 1
];

/// What a message's address names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Address {
    Tuner { tuner: usize, register: usize },
    ReadBack { tuner: usize, register: usize },
    Audio(u8),
    Chip(u8),
    Memory(u32),
}

impl Address {
    /// Splits a message into its address and the data after it; `None` if it is too short to
    /// hold one or names nothing.
    fn split(message: &[u8]) -> Option<(Address, &[u8])> {
        let (&first, rest) = message.split_first()?;
        if let Some((tuner, register)) = tuner_register(first) {
            return Some((Address::Tuner { tuner, register }, rest));
        }
        match *message {
            [READ_BACK, sub, ref data @ ..] => {
                let (tuner, register) = tuner_register(sub)?;
                Some((Address::ReadBack { tuner, register }, data))
            }
            [sub @ 0x20..=0xdf, ref data @ ..] => Some((Address::Audio(sub), data)),
            [first @ 0xe1..=0xef, ref data @ ..] => Some((Address::Chip(first), data)),
            [a @ 0xf0..=0xff, b, c, ref data @ ..] => {
                Some((Address::Memory(u32::from_be_bytes([0, a, b, c])), data))
            }
            _ => None,
        }
    }
}

/// The tuner and register a subaddress names, if it names one.
fn tuner_register(sub: u8) -> Option<(usize, usize)> {
    TUNER_BASES.iter().enumerate().find_map(|(tuner, &base)| {
        let register = usize::from(sub.checked_sub(base)?);
        (register < radio::REGISTERS).then_some((tuner, register))
    })
}

/// The size of a memory word at `address`: the X memories (`f0`–`f3`) hold 24-bit words, the
/// Y memories (`f4`–`f7`) 16-bit ones, as the firmware's DSP library writes them; the others
/// are taken byte by byte.
fn word_size(address: u32) -> usize {
    match address >> 16 {
        0xf0..=0xf3 => 3,
        0xf4..=0xf7 => 2,
        _ => 1,
    }
}

/// Registers or memory words by address, written and read with the address going on as a
/// message does.
#[derive(Debug, Default)]
struct Cells(BTreeMap<u32, Vec<u8>>);

impl Cells {
    /// Stores `data` from `address` on, `size` bytes a cell.
    fn write(&mut self, address: u32, size: usize, data: &[u8]) {
        for (cell, bytes) in (address..).zip(data.chunks(size)) {
            self.0.insert(cell, bytes.to_vec());
        }
    }

    /// The bytes from `address` on, `size` bytes a cell; cells never written read as zeros.
    fn read(&self, address: u32, size: usize, len: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(len + size);
        for cell in address.. {
            if data.len() >= len {
                break;
            }
            let mut bytes = self.0.get(&cell).cloned().unwrap_or_default();
            bytes.resize(size, 0);
            data.extend(bytes);
        }
        data
    }
}

/// What the chip tells its owner, who drives its lines and logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipEvent {
    /// The level the chip drives on its GPIO4 changed ([`Dirana::ready`]): high, it can take a
    /// message. The boot
    /// program waits for the rising edge after reset and after its boot commands and patches;
    /// the high-speed I2C library checks the line before each message it sends.
    Ready,
    /// A tuner went to another frequency (`None`: off), receiving the station named, if it
    /// sends a name.
    Tuned { tuner: usize, channel: Option<Channel>, station: Option<String> },
}

/// The emulated chip.
#[derive(Debug)]
pub struct Dirana {
    stations: Vec<Station>,
    tuners: [Tuner; TUNERS],
    /// The audio registers and the memories.
    audio: Cells,
    memory: Cells,
    /// Whether the SoC holds the chip in reset.
    held: bool,
    /// Whether it is carrying out a control message.
    busy: bool,
    /// The level last reported on its GPIO4.
    ready: bool,
    /// What happened since the owner last asked.
    events: Vec<ChipEvent>,
    /// The address the next read starts at.
    pointer: Option<Address>,
    /// The clock, which RDS runs on.
    clock: fn() -> Instant,
}

impl Dirana {
    /// A chip receiving `stations`.
    pub fn new(stations: Vec<Station>) -> Self {
        Self::with_clock(stations, Instant::now)
    }

    fn with_clock(stations: Vec<Station>, clock: fn() -> Instant) -> Self {
        Dirana {
            stations,
            tuners: Default::default(),
            audio: Cells::default(),
            memory: Cells::default(),
            held: false,
            busy: false,
            ready: true,
            events: Vec::new(),
            pointer: None,
            clock,
        }
    }

    /// The tuners, for reports.
    pub fn tuners(&self) -> &[Tuner] {
        &self.tuners
    }

    /// What the audio DSP does with the primary channel, the first tuner's way to the
    /// speakers, as the firmware set it.
    pub fn primary(&self) -> Primary {
        Primary::read(|at| self.audio_byte(at), |at| self.y_word(at))
    }

    /// Calibrated linear gain (`0.0..=1.0`) for each of the six `nac-audio` playback streams.
    pub fn stream_gains(&self) -> [f32; dsp::STREAMS.len()] {
        if self.held {
            return [0.0; dsp::STREAMS.len()];
        }
        dsp::stream_gains(|dest| self.audio_byte(dest), |at| self.y_word(at))
    }

    fn audio_byte(&self, at: u8) -> Option<u8> {
        self.audio.0.get(&u32::from(at))?.first().copied()
    }

    fn y_word(&self, at: u32) -> Option<i16> {
        match self.memory.0.get(&at)?.as_slice() {
            &[high, low] => Some(i16::from_be_bytes([high, low])),
            _ => None,
        }
    }

    /// The stations on air from now on (the car moved, or the host told what is on air): the
    /// tuners receive them where they are.
    pub fn set_stations(&mut self, stations: Vec<Station>) {
        self.stations = stations;
        for tuner in &mut self.tuners {
            tuner.receive(&self.stations);
        }
    }

    /// What happened since the last call: control messages carried out, tuners tuned.
    pub fn take_events(&mut self) -> Vec<ChipEvent> {
        std::mem::take(&mut self.events)
    }

    /// The level of its GPIO4: high when it can take a message.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// Whether the SoC holds the chip in reset.
    pub fn held(&self) -> bool {
        self.held
    }

    /// The SoC holds the chip in reset (`true`) or releases it: held, it answers nothing; on
    /// release it starts afresh, its tuners off and its memories as at power-on.
    pub fn hold_reset(&mut self, held: bool) {
        if held == self.held {
            return;
        }
        if held {
            let on = self.tuners.iter().enumerate().filter(|(_, tuner)| tuner.khz().is_some());
            let off: Vec<_> = on
                .map(|(tuner, _)| ChipEvent::Tuned { tuner, channel: None, station: None })
                .collect();
            self.events.extend(off);
        } else {
            let fresh = Self::with_clock(std::mem::take(&mut self.stations), self.clock);
            // what was reported while held stays reported until it changes
            let (events, ready) = (std::mem::take(&mut self.events), self.ready);
            *self = Self { events, ready, ..fresh };
        }
        self.held = held;
        self.report_ready();
    }

    /// The chip has carried out the control message it took: ready again.
    pub fn settle(&mut self) {
        self.busy = false;
        self.report_ready();
    }

    /// Reports the level of GPIO4 if it changed.
    fn report_ready(&mut self) {
        let ready = !self.held && !self.busy;
        if ready != self.ready {
            self.ready = ready;
            self.events.push(ChipEvent::Ready);
        }
    }

    /// A message written to the chip: its address and the data after it.
    fn receive(&mut self, message: &[u8]) {
        let Some((address, data)) = Address::split(message) else {
            self.pointer = None;
            return;
        };
        self.pointer = Some(address);
        match address {
            Address::Tuner { tuner, register } => {
                let now = (self.clock)();
                let receiver = &mut self.tuners[tuner];
                if receiver.write(register, data, &self.stations, now) {
                    let (channel, station) = (receiver.channel(), receiver.station_name());
                    self.events.push(ChipEvent::Tuned { tuner, channel, station });
                }
            }
            Address::Audio(register) => {
                if register == dsp::SELECT_SOURCE
                    && let &[dest, input, ..] = data
                {
                    self.audio.write(dest.into(), 1, &[input]);
                }
                self.audio.write(register.into(), 1, data);
            }
            Address::Memory(at) => self.memory.write(at, word_size(at), data),
            // A control message: the chip is busy until it has carried it out.
            Address::Chip(_) if !data.is_empty() => {
                self.busy = true;
                self.report_ready();
            }
            _ => {}
        }
    }

    /// A message read from the chip, from the address last written.
    fn send(&mut self, buffer: &mut [u8]) {
        let data: Vec<u8> = match self.pointer {
            Some(Address::Tuner { tuner, register }) => {
                let mut map = [0; IDENTIFICATION_AT + IDENTIFICATION.len()];
                let range = register..register + buffer.len();
                let status = self.tuners[tuner].read(range, (self.clock)());
                map[..STATUS_SIZE].copy_from_slice(&status);
                if tuner == 0 {
                    map[IDENTIFICATION_AT..].copy_from_slice(&IDENTIFICATION);
                }
                map.get(register..).unwrap_or_default().to_vec()
            }
            Some(Address::ReadBack { tuner, register }) => {
                self.tuners[tuner].registers()[register..].to_vec()
            }
            Some(Address::Chip(register::FIRMWARE)) => FIRMWARE.to_vec(),
            Some(Address::Chip(register::PROCESSING)) => vec![0],
            Some(Address::Audio(register)) => self.audio.read(register.into(), 1, buffer.len()),
            Some(Address::Memory(at)) => self.memory.read(at, word_size(at), buffer.len()),
            Some(Address::Chip(_)) | None => Vec::new(),
        };
        for (i, byte) in buffer.iter_mut().enumerate() {
            *byte = data.get(i).copied().unwrap_or(0);
        }
    }
}

/// The chip on the bus: each message of a transfer, in order ([`nac_i2c::Bus`] addresses it).
/// Held in reset, it acknowledges nothing.
impl Device for Dirana {
    fn write(&mut self, data: &[u8]) -> Result<(), Nack> {
        if self.held {
            return Err(Nack);
        }
        self.receive(data);
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), Nack> {
        if self.held {
            return Err(Nack);
        }
        self.send(buf);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stations::{self, Band};

    fn chip() -> Dirana {
        Dirana::new(stations::parse(stations::DEFAULT).unwrap())
    }

    /// Writes `address`, then reads `length` bytes, as one transfer.
    fn read(chip: &mut Dirana, address: &[u8], length: usize) -> Vec<u8> {
        let mut data = vec![0; length];
        Device::write(chip, address).unwrap();
        Device::read(chip, &mut data).unwrap();
        data
    }

    fn write(chip: &mut Dirana, message: &[u8]) {
        Device::write(chip, message).unwrap();
    }

    #[test]
    fn the_chip_identifies_itself_as_the_firmware_expects() {
        let mut chip = chip();
        let id = read(&mut chip, &[0x13], 3);
        assert_eq!(id[0] >> 3, 4, "Dirana3");
        assert!((8..=11).contains(&(id[1] >> 4)), "a variant the AM/FM core knows");
        let firmware = read(&mut chip, &[0xe2], 19);
        assert_eq!((firmware[0], firmware[1]), (5, 2));
        assert_eq!((firmware[13], firmware[14], firmware[16], firmware[17]), (0, 7, 0, 7));
        assert_eq!(read(&mut chip, &[0xe3], 1), [0]);
    }

    #[test]
    fn tuning_is_writing_mode_and_frequency() {
        let mut chip = chip();
        // preset mode, FM, 99.9 MHz
        write(&mut chip, &[0x00, 0x10, 0x27, 0x06]);
        assert_eq!(chip.tuners()[0].khz(), Some(99_900));
        assert_eq!(chip.tuners()[0].station_name().as_deref(), Some("POP HITS"));
        let status = read(&mut chip, &[0x00], 6);
        assert_eq!(status[1], 116, "the station's level");
        assert_eq!(read(&mut chip, &[0xe0, 0x00], 3), [0x10, 0x27, 0x06], "read back");
        // the second tuner is apart
        assert_eq!(chip.tuners()[1].khz(), None);
        write(&mut chip, &[0x60, 0x10, 0x22, 0x38]);
        assert_eq!(chip.tuners()[1].khz(), Some(87_600));
        assert_eq!(chip.tuners()[0].khz(), Some(99_900));
    }

    #[test]
    fn new_stations_on_air_are_received_where_the_tuners_are() {
        let mut chip = chip();
        write(&mut chip, &[0x00, 0x10, 0x27, 0x06]);
        assert_eq!(read(&mut chip, &[0x00], 2)[1], 116);
        chip.take_events();
        let louder = stations::parse_station("99.9 70 3 | D451 | 0 | NDR 90,3").unwrap();
        chip.set_stations(vec![louder]);
        assert_eq!(read(&mut chip, &[0x00], 2)[1], 156, "the new level");
        assert_eq!(chip.tuners()[0].station_name().as_deref(), Some("NDR 90,3"));
        assert_eq!(chip.take_events(), [], "the tuner stayed where it was");
        chip.set_stations(Vec::new());
        assert_eq!(read(&mut chip, &[0x00], 2)[1], 45, "noise");
    }

    #[test]
    fn the_primary_channel_is_as_the_firmware_set_it_in_the_memories() {
        let mut chip = chip();
        assert_eq!(chip.primary(), Primary::RESET);
        assert_eq!(chip.primary().level(), 0.0, "silent after reset");
        write(&mut chip, &[0xf4, 0x40, 0x84, 0x07, 0xff]);
        assert_eq!(chip.primary().level(), 0.0, "silent until both volume stages are written");
        write(&mut chip, &[0xf4, 0x40, 0x85, 0x02, 0x00]);
        assert!((chip.primary().level() - 0.25).abs() < 0.001);
        // Updating both stages in one multi-word Y-memory transfer works too.
        write(&mut chip, &[0xf4, 0x40, 0x84, 0x07, 0xff, 0x04, 0x00]);
        assert!((chip.primary().level() - 0.5).abs() < 0.001);
        write(&mut chip, &[0xf4, 0x40, 0x9b, 0x00, 0x00]);
        assert!(chip.primary().muted);
        assert_eq!(chip.primary().level(), 0.0);
        write(&mut chip, &[0xf4, 0x40, 0x9b, 0x07, 0xff]);
        assert!(!chip.primary().muted);
        assert!((chip.primary().level() - 0.5).abs() < 0.001);
        assert_eq!(chip.primary().source, None);
        write(&mut chip, &[0x20, 0x00]);
        assert_eq!(chip.primary().source, Some(0));
        assert!((chip.primary().radio_level() - 0.5).abs() < 0.001);
    }

    #[test]
    fn a_frequency_alone_doesnt_retune() {
        let mut chip = chip();
        write(&mut chip, &[0x00, 0x10, 0x27, 0x06]);
        write(&mut chip, &[0x01, 0x22, 0x38]);
        assert_eq!(chip.tuners()[0].khz(), Some(99_900));
        // nor does MODE without a tuning action
        write(&mut chip, &[0x00, 0x00, 0x22, 0x38]);
        assert_eq!(chip.tuners()[0].khz(), Some(99_900));
    }

    #[test]
    fn memory_and_audio_registers_read_back_at_any_address() {
        let mut chip = chip();
        // two 24-bit X words, then the second one alone
        write(&mut chip, &[0xf2, 0x01, 0x40, 0xaa, 0xbb, 0xcc, 0x11, 0x22, 0x33]);
        assert_eq!(read(&mut chip, &[0xf2, 0x01, 0x40], 3), [0xaa, 0xbb, 0xcc]);
        assert_eq!(read(&mut chip, &[0xf2, 0x01, 0x41], 3), [0x11, 0x22, 0x33]);
        assert_eq!(read(&mut chip, &[0xf2, 0x01, 0x42], 2), [0, 0], "never written");
        // a 16-bit Y word written alone, read with its neighbour
        write(&mut chip, &[0xf4, 0x41, 0x28, 0x0f, 0x8d]);
        write(&mut chip, &[0xf4, 0x41, 0x27, 0x01, 0x02]);
        assert_eq!(read(&mut chip, &[0xf4, 0x41, 0x27], 4), [0x01, 0x02, 0x0f, 0x8d]);
        // audio registers go on byte by byte
        write(&mut chip, &[0xa9, 0x30, 0x00]);
        assert_eq!(read(&mut chip, &[0xaa], 1), [0x00]);
        assert_eq!(read(&mut chip, &[0xa9], 2), [0x30, 0x00]);
        assert_eq!(chip.tuners()[0].khz(), None, "not a tuner register");
    }

    #[test]
    fn the_chip_is_busy_while_it_carries_out_a_control_message() {
        let mut chip = chip();
        assert!(chip.ready());
        write(&mut chip, &[0xea, 0x80, 0x00, 0x00, 0x12, 0x9c]);
        assert_eq!(chip.take_events(), [ChipEvent::Ready], "a boot command");
        assert!(!chip.ready());
        chip.settle();
        assert_eq!(chip.take_events(), [ChipEvent::Ready]);
        assert!(chip.ready());
        read(&mut chip, &[0xe2], 19);
        write(&mut chip, &[0xf2, 0x01, 0x40, 0xaa, 0xbb, 0xcc]);
        chip.settle();
        assert_eq!(chip.take_events(), [], "reads and memory take no time");
    }

    #[test]
    fn held_in_reset_the_chip_answers_nothing_and_starts_afresh() {
        let mut chip = chip();
        write(&mut chip, &[0x00, 0x10, 0x22, 0x38]);
        let tuned = ChipEvent::Tuned {
            tuner: 0,
            channel: Some(Channel { band: Band::Fm, khz: 87_600 }),
            station: Some("TWIN FM".into()),
        };
        assert_eq!(chip.take_events(), [tuned]);
        write(&mut chip, &[0xf2, 0x01, 0x40, 0xaa, 0xbb, 0xcc]);
        chip.hold_reset(true);
        let off = ChipEvent::Tuned { tuner: 0, channel: None, station: None };
        assert_eq!(chip.take_events(), [off, ChipEvent::Ready]);
        assert!(!chip.ready());
        assert_eq!(Device::write(&mut chip, &[0x13]), Err(Nack));
        assert_eq!(Device::read(&mut chip, &mut [0; 3]), Err(Nack));
        chip.hold_reset(false);
        assert_eq!(chip.take_events(), [ChipEvent::Ready]);
        assert!(chip.ready());
        assert_eq!(chip.tuners()[0].khz(), None);
        assert_eq!(read(&mut chip, &[0xf2, 0x01, 0x40], 3), [0, 0, 0], "memory as at power-on");
    }

    #[test]
    fn malformed_messages_are_taken_without_harm() {
        let mut chip = chip();
        for message in [&[][..], &[0xe0], &[0xe0, 0x30], &[0xf0, 0x01], &[0x1e, 1, 2, 3, 4, 5]] {
            write(&mut chip, message);
            let mut data = [0xff; 4];
            Device::read(&mut chip, &mut data).unwrap();
            if message.first() != Some(&0x1e) {
                assert_eq!(data, [0; 4], "{message:02x?} names nothing to read");
            }
        }
        // a read with nothing written before it
        let mut fresh = Dirana::new(Vec::new());
        let mut data = [0xff; 2];
        Device::read(&mut fresh, &mut data).unwrap();
        assert_eq!(data, [0, 0]);
        // the tuner write ran past its registers: the last two were kept
        assert_eq!(read(&mut chip, &[0xe0, 0x1e], 2), [1, 2]);
    }

    #[test]
    fn rds_is_read_from_the_status_registers() {
        fn later() -> Instant {
            Instant::now() + std::time::Duration::from_secs(1)
        }
        let mut chip = Dirana::with_clock(stations::parse(stations::DEFAULT).unwrap(), later);
        write(&mut chip, &[0x00, 0x10, 0x22, 0x38]);
        chip.clock = || Instant::now() + std::time::Duration::from_secs(2);
        let status = read(&mut chip, &[0x00], 1);
        assert_ne!(status[0] & 0x10, 0, "a group waits");
        // reading the identification doesn't take the waiting group
        read(&mut chip, &[0x13], 3);
        assert_ne!(read(&mut chip, &[0x00], 1)[0] & 0x10, 0, "still waiting");
        let full = read(&mut chip, &[0x00], 19);
        assert_eq!(u16::from_be_bytes([full[8], full[9]]), 0xf201);
        assert_eq!(read(&mut chip, &[0x00], 1)[0] & 0x10, 0, "taken");
    }

    #[test]
    fn nav_and_phone_sources_on_0xac_do_not_overwrite_each_other_and_clear_on_reset() {
        let mut chip = chip();
        // Connect Nav (sub 0) -> TTS (16) and Phone (sub 1) -> Bluetooth (24), both via 0xAC.
        write(&mut chip, &[0xac, 0x00, 16]);
        write(&mut chip, &[0xac, 0x01, 24]);
        // Set both Nav (0xf440bd) and Phone (0xf440c2) to 524/2048 (~0.2559 -> 1.0 calibrated),
        // and Primary (0x20) -> ESAI (17) at half max.
        write(&mut chip, &[0x20, 17]);
        write(&mut chip, &[0xf4, 0x40, 0x84, 0x02, 0x00]); // 512
        write(&mut chip, &[0xf4, 0x40, 0x85, 0x01, 0x02]); // 258
        write(&mut chip, &[0xf4, 0x40, 0xbd, 0x02, 0x0c]); // 524
        write(&mut chip, &[0xf4, 0x40, 0xc2, 0x02, 0x0c]); // 524
        let gains = chip.stream_gains();
        assert!((gains[0] - 0.5).abs() < 0.01, "imxesai,0: {}", gains[0]);
        assert!((gains[1] - 0.5).abs() < 0.01, "imxesai,1: {}", gains[1]);
        assert!((gains[2] - 1.0).abs() < 0.01, "soundbluetooth,0: {}", gains[2]);
        assert!((gains[3] - 1.0).abs() < 0.01, "soundtexttospee,0: {}", gains[3]);
        assert_eq!(gains[4], 0.0, "soundsoundgener,0 not connected");

        // `0xAC <dest> <id> <slot>` also updates primary/secondary channels (TDM inputs).
        write(&mut chip, &[0xac, 0x20, 0, 3]);
        assert_eq!(chip.primary().source, Some(0));
        assert_eq!(chip.stream_gains()[0], 0.0, "primary switched away from ESAI");

        // A multi-byte audio register write running over 0x28 updates Secondary 1's source too.
        write(&mut chip, &[0x20, 0, 0, 0, 0, 0, 0, 0, 0, 29]); // 0x20=0, ..., 0x28=29 (sound gen)
        write(&mut chip, &[0xf4, 0x40, 0xb6, 0x02, 0x00]); // 512
        write(&mut chip, &[0xf4, 0x40, 0xb7, 0x02, 0x04]); // 516 -> ~0.0630 -> 1.0 calibrated
        assert!((chip.stream_gains()[4] - 1.0).abs() < 0.01, "soundsoundgener via 0x28");

        // Holding reset already silences stream gains, before release clears the registers.
        chip.hold_reset(true);
        assert_eq!(chip.stream_gains(), [0.0; dsp::STREAMS.len()]);
        chip.hold_reset(false);
        assert_eq!(chip.stream_gains(), [0.0; dsp::STREAMS.len()]);
    }
}
