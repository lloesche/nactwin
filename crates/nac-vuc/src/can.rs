//! The CAN channel (2): the vehicle's CAN frames for the sensor framework.
//!
//! The VUC sits on the car's comfort CAN bus and passes the frames the head unit needs to
//! `libCanPlugIn.so`, the sensor framework's plug-in, which decodes them into signals (speed,
//! ignition, reverse gear, lights, …) for the HMI and the navigation.
//!
//! | Frame | Direction | Meaning |
//! |---|---|---|
//! | `42 00 00 00 00 01` | firmware | the plug-in is ready to receive |
//! | `42 0d` | firmware | the plug-in shuts down |
//! | `42 <op> <id> <len> <data>` | firmware | a frame for the bus (`op` 1 standard, `op` 2 segmented USDT / diagnosis), 11-bit id big-endian |
//! | `02 01 <id> <len> <data>` | VUC | a frame from the bus |
//!
//! The plug-in only starts once the driver reports the link synchronised
//! (`/sys/bus/vuc/drivers/vuc_rtp/sync_state` reads `1`), and then announces itself. The
//! sensor framework keeps every signal's last value and expects no repetition, so the emulated
//! VUC sends the vehicle's frames when the plug-in announces itself and whenever the vehicle
//! changes, not at the bus's own rates.
//!
//! The frames' layouts are the sensor framework's (it decodes each frame as a big-endian 64-bit
//! value); value encodings marked "PSA" follow the manufacturer's common practice, which the
//! firmware doesn't show.

use std::fmt;
use std::num::NonZeroU8;

use crate::devices;

/// The CAN channel.
pub const CHANNEL: u8 = 0x02;
/// Highest standard 11-bit CAN identifier.
pub const MAX_CAN_ID: u16 = 0x7ff;

/// Message type of the plug-in's announcement.
const TYPE_READY: u8 = 0x00;
/// Message type of a standard CAN frame (to or from the bus).
const TYPE_FRAME: u8 = 0x01;
/// Message type of a segmented USDT / diagnostic CAN frame from the firmware.
const TYPE_USDT: u8 = 0x02;
/// Message type of the plug-in's farewell.
const TYPE_SHUTDOWN: u8 = 0x0d;

/// What the firmware wrote on the CAN channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirmwareFrame {
    Ready,
    Shutdown,
    /// A frame for the bus.
    Transmit {
        id: u16,
        data: Vec<u8>,
    },
}

impl FirmwareFrame {
    /// The frame, if it is one the plug-in writes.
    pub fn parse(frame: &[u8]) -> Option<Self> {
        match devices::from_head_unit(frame, CHANNEL)? {
            (TYPE_READY, _) => Some(FirmwareFrame::Ready),
            (TYPE_SHUTDOWN, _) => Some(FirmwareFrame::Shutdown),
            (TYPE_FRAME | TYPE_USDT, [high, low, len, data @ ..])
                if data.len() == usize::from(*len) =>
            {
                let id = u16::from_be_bytes([*high, *low]);
                (id <= MAX_CAN_ID).then(|| FirmwareFrame::Transmit { id, data: data.to_vec() })
            }
            _ => None,
        }
    }
}

/// Selected transmission gear of the simulated vehicle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gear {
    /// Parked (`P`).
    Park,
    /// Reverse (`R`).
    Reverse,
    /// Neutral (`N`).
    Neutral,
    /// Forward drive (`D`, or `D1`.. when an automatic gear number is active).
    Drive(Option<NonZeroU8>),
}

/// Each row gives a BSI code, link and settings name, English label and calibration suffix.
/// The firmware uses some unexpected spellings for its public resource switches.
macro_rules! languages {
    ($($(#[$attr:meta])* $language:ident = $code:literal, $name:literal, $label:literal,
        $switch:literal;)*) => {
        /// The display languages enabled by the emulated car's calibration.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum Language {
            $($(#[$attr])* $language = $code,)*
        }

        impl Language {
            /// The installed translations in English alphabetical order.
            pub const ALL: &[Self] = &[$(Self::$language,)*];

            /// The public calibration switches for the car's installed translations.
            pub const SWITCHES: &[&str] = &[$(concat!("ERG_OVIP_DAT_DG_", $switch),)*];

            /// The language's name in the car settings and VUC protocol.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$language => $name,)*
                }
            }

            /// The English name of the language in the car's settings panel.
            pub const fn label(self) -> &'static str {
                match self {
                    $(Self::$language => $label,)*
                }
            }
        }
    };
}

languages! {
    Arabic = 18, "arabic", "Arabic", "ARAB";
    BrazilianPortuguese = 8, "brazilian_portuguese", "Brazilian Portuguese", "BRAZILIAN";
    Bulgarian = 19, "bulgarian", "Bulgarian", "BULGARIAN";
    Croatian = 16, "croatian", "Croatian", "CROAT";
    Czech = 15, "czech", "Czech", "CZECH";
    Danish = 21, "danish", "Danish", "DANE";
    Dutch = 6, "dutch", "Dutch", "DUTCH";
    English = 1, "english", "English", "ENGLISH";
    Estonian = 22, "estonian", "Estonian", "ESTONIAN";
    Finnish = 24, "finnish", "Finnish", "FINOIS";
    French = 0, "french", "French", "FRENCH";
    #[default]
    German = 2, "german", "German", "GERMAN";
    Greek = 7, "greek", "Greek", "GREEK";
    Hungarian = 17, "hungarian", "Hungarian", "HUNGARIAN";
    Italian = 4, "italian", "Italian", "ITALIAN";
    Norwegian = 26, "norwegian", "Norwegian", "NORWEGIAN";
    Polish = 9, "polish", "Polish", "POLISH";
    Portuguese = 5, "portuguese", "Portuguese", "PORTUGUESE";
    Romanian = 27, "romanian", "Romanian", "ROUMANIAN";
    Russian = 14, "russian", "Russian", "RUSSIAN";
    Serbian = 28, "serbian", "Serbian", "SERB";
    SimplifiedChinese = 11, "simplified_chinese", "Simplified Chinese", "SIMPLIFIED_CHINESE";
    Spanish = 3, "spanish", "Spanish", "SPANISH";
    Swedish = 29, "swedish", "Swedish", "SWEDE";
    Turkish = 12, "turkish", "Turkish", "TURKISH";
    Ukrainian = 30, "ukrainian", "Ukrainian", "UKRANIAN";
    Vietnamese = 31, "vietnamese", "Vietnamese", "VIETNAMESE";
}

impl Language {
    /// Reads the name used in the car settings and VUC protocol.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|language| language.name() == name)
    }
}

/// Video output mode requested by the instrument cluster on CAN `0x2d7` (`B0.4`, 2 bits).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClusterDisplayMode {
    /// No LVDS2 video requested (`0`).
    #[default]
    NoVideo = 0,
    /// Full-screen 800×480 navigation map (`1`).
    FullScreen = 1,
    /// Pop-up map window (`2`).
    PopUp = 2,
    /// Embedded map window (`3`).
    Window = 3,
}

impl ClusterDisplayMode {
    /// The mode's name in the VUC link protocol.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoVideo => "off",
            Self::FullScreen => "full",
            Self::PopUp => "popup",
            Self::Window => "window",
        }
    }

    /// Reads the name used in the VUC link protocol.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "off" => Some(Self::NoVideo),
            "full" => Some(Self::FullScreen),
            "popup" => Some(Self::PopUp),
            "window" => Some(Self::Window),
            _ => None,
        }
    }
}

/// The vehicle's network life phase from the BSI (`PHASE_VIE` in CAN `0x036`, bits 37–39).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LifePhase {
    /// Bus asleep (`0`).
    Standby,
    /// Normal vehicle activity (`1`).
    #[default]
    Normal,
    /// Preparing to enter standby (`2`).
    SwitchToStandby,
    /// Waking the comfort CAN bus (`3`).
    Wakeup,
    /// Communication off while still active (`4`).
    ComOff,
}

impl LifePhase {
    /// Every life phase the VUC recognises.
    pub const ALL: [LifePhase; 5] = [
        LifePhase::Standby,
        LifePhase::Normal,
        LifePhase::SwitchToStandby,
        LifePhase::Wakeup,
        LifePhase::ComOff,
    ];

    /// Wire value in `PHASE_VIE` (bits 37–39 of `0x036`).
    pub const fn code(self) -> u8 {
        match self {
            LifePhase::Standby => 0,
            LifePhase::Normal => 1,
            LifePhase::SwitchToStandby => 2,
            LifePhase::Wakeup => 3,
            LifePhase::ComOff => 4,
        }
    }

    /// Canonical name on the VUC link.
    pub const fn name(self) -> &'static str {
        match self {
            LifePhase::Standby => "standby",
            LifePhase::Normal => "normal",
            LifePhase::SwitchToStandby => "switch-to-standby",
            LifePhase::Wakeup => "wakeup",
            LifePhase::ComOff => "com-off",
        }
    }

    /// Parses a canonical VUC-link name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|phase| phase.name() == name)
    }

    /// Returns `true` when the network allows the head unit to enter or stay in `UserOn`
    /// (`Normal` or `ComOff`, matching the VUC's network-active guard).
    pub const fn is_active(self) -> bool {
        matches!(self, LifePhase::Normal | LifePhase::ComOff)
    }

    /// Returns `true` when the bus is awake (any phase other than `Standby`).
    pub const fn is_awake(self) -> bool {
        !matches!(self, LifePhase::Standby)
    }
}

impl fmt::Display for LifePhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Main electrical / ignition state from the BSI (`ETAT_PRINCIP_SEV` in CAN `0x0F6`, bits 3–4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Ignition {
    /// Ignition off (`0`, `Arret`).
    Off,
    /// Ignition on (`1`, `Contact`).
    #[default]
    On,
    /// Starter / cranking (`2`, `DEM`).
    Starter,
    /// Undefined / reserved (`3`).
    Undefined,
}

impl Ignition {
    /// Every 2-bit `ETAT_PRINCIP_SEV` value.
    pub const ALL: [Ignition; 4] =
        [Ignition::Off, Ignition::On, Ignition::Starter, Ignition::Undefined];

    /// Wire value in `ETAT_PRINCIP_SEV` (bits 3–4 of `0x0F6`).
    pub const fn code(self) -> u8 {
        match self {
            Ignition::Off => 0,
            Ignition::On => 1,
            Ignition::Starter => 2,
            Ignition::Undefined => 3,
        }
    }

    /// Canonical name on the VUC link.
    pub const fn name(self) -> &'static str {
        match self {
            Ignition::Off => "off",
            Ignition::On => "on",
            Ignition::Starter => "starter",
            Ignition::Undefined => "undefined",
        }
    }

    /// Parses a canonical VUC-link name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.name() == name)
    }

    /// Returns `true` for any non-zero `ETAT_PRINCIP_SEV` value.
    pub const fn is_on(self) -> bool {
        !matches!(self, Ignition::Off)
    }
}

impl fmt::Display for Ignition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Electrical network / energy economy mode from the BSI (`ETAT_RESEAU_ELEC` in CAN `0x236`,
/// bits 0–3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ElectricalNetwork {
    /// Normal power budget (`0`, economy mode off).
    #[default]
    Normal,
    /// Energy economy mode active (`1`).
    Economy,
    /// Secondary energy economy mode (`2`, treated identically to `1` by the VUC).
    EconomySecondary,
}

impl ElectricalNetwork {
    /// Every electrical-network value the VUC distinguishes.
    pub const ALL: [ElectricalNetwork; 3] = [
        ElectricalNetwork::Normal,
        ElectricalNetwork::Economy,
        ElectricalNetwork::EconomySecondary,
    ];

    /// Wire value in `ETAT_RESEAU_ELEC` (bits 0–3 of `0x236`).
    pub const fn code(self) -> u8 {
        match self {
            ElectricalNetwork::Normal => 0,
            ElectricalNetwork::Economy => 1,
            ElectricalNetwork::EconomySecondary => 2,
        }
    }

    /// Canonical name on the VUC link.
    pub const fn name(self) -> &'static str {
        match self {
            ElectricalNetwork::Normal => "off",
            ElectricalNetwork::Economy => "on",
            ElectricalNetwork::EconomySecondary => "secondary",
        }
    }

    /// Parses a canonical VUC-link name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }

    /// Returns `true` when Energy Economy Mode is active (`ETAT_RESEAU_ELEC` is `1` or `2`).
    pub const fn is_economy(self) -> bool {
        matches!(self, ElectricalNetwork::Economy | ElectricalNetwork::EconomySecondary)
    }
}

impl fmt::Display for ElectricalNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The vehicle as the head unit's CAN frames and the instrument cluster describe it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vehicle {
    /// Ignition state (`ETAT_PRINCIP_SEV` in `0x0F6`).
    pub ignition: Ignition,
    /// Comfort CAN life phase (`PHASE_VIE` in `0x036`).
    pub life_phase: LifePhase,
    /// BSI request to shut off media (`DMD_EXTINCTION_MEDIA`, bit 48 of `0x036`).
    pub shutdown_media: bool,
    /// Facade ON/OFF button toggle (`CDE_M_A_RADIO`, bit 54 of `0x036`; inhibit bit 55 stays 0).
    pub radio_toggle: bool,
    /// Electrical network / economy mode (`ETAT_RESEAU_ELEC` in `0x236`).
    pub electrical_network: ElectricalNetwork,
    /// The display language the BSI broadcasts on the comfort bus (`0x260`).
    pub language: Language,
    /// LVDS2 video output mode requested by the instrument cluster (`0x2d7`).
    pub cluster_display: ClusterDisplayMode,
    /// Speed in 0.01 km/h.
    pub speed: u16,
    /// Selected transmission gear (source of truth for CAN reverse-gear state).
    pub gear: Gear,
    pub handbrake: bool,
    /// Trip distance in 0.1 km.
    pub trip: u32,
    /// Odometer in 0.1 km.
    pub odometer: u32,
    /// Outside temperature in °C.
    pub outside_temperature: i8,
}

impl Default for Vehicle {
    /// Parked with the ignition on: the state that powers the head unit.
    fn default() -> Self {
        Vehicle {
            ignition: Ignition::On,
            life_phase: LifePhase::Normal,
            shutdown_media: false,
            radio_toggle: false,
            electrical_network: ElectricalNetwork::Normal,
            language: Language::default(),
            cluster_display: ClusterDisplayMode::default(),
            speed: 0,
            gear: Gear::Park,
            handbrake: true,
            trip: 0,
            odometer: 100_000,
            outside_temperature: 20,
        }
    }
}

/// Coolant temperature in °C: the engine is off and cold.
const COOLANT_TEMPERATURE: i16 = 20;

/// A signal's place in a frame, as the sensor framework decodes it: the frame's 8 bytes are one
/// big-endian 64-bit number whose bit 0 is the top bit of byte 0, and a signal is the unsigned
/// big-endian value of bits `start..start + len`.
#[derive(Clone, Copy, Debug)]
struct Signal {
    start: u32,
    len: u32,
}

impl Signal {
    const fn new(start: u32, len: u32) -> Self {
        Self { start, len }
    }

    /// Writes `value` into the signal's bits of `frame`.
    fn set(self, frame: &mut [u8; 8], value: u64) {
        let shift = 64 - self.start - self.len;
        let mask = (u64::MAX >> (64 - self.len)) << shift;
        let bits = u64::from_be_bytes(*frame);
        *frame = ((bits & !mask) | ((value << shift) & mask)).to_be_bytes();
    }

    /// The signal's value in `frame`.
    #[cfg(test)]
    fn get(self, frame: &[u8; 8]) -> u64 {
        let shift = 64 - self.start - self.len;
        (u64::from_be_bytes(*frame) >> shift) & (u64::MAX >> (64 - self.len))
    }
}

/// 0x036, the body controller (`COMMANDES_BSI`).
pub const ID_BSI: u16 = 0x036;
/// Day (0) or night (`ETAT_JN`).
const NIGHT: Signal = Signal::new(26, 1);
/// The dashboard's brightness, 0–15 (`LUMINOSITE`).
const BRIGHTNESS: Signal = Signal::new(28, 4);
/// The vehicle's life phase (`PHASE_VIE`, byte 4 `& 0x07`).
const LIFE_PHASE: Signal = Signal::new(37, 3);
/// BSI media shutoff request (`DMD_EXTINCTION_MEDIA`, byte 6 `& 0x80`).
const SHUTDOWN_MEDIA: Signal = Signal::new(48, 1);
/// Facade ON/OFF button toggle (`CDE_M_A_RADIO`, byte 6 `& 0x02`; inhibit bit 55 stays 0).
const RADIO_TOGGLE: Signal = Signal::new(54, 1);

/// The BSI's units and language (`0x260`). This car's read-only coding lets only the BSI choose.
const VEHICLE_SETTINGS: u16 = 0x260;
const UNITS_AVAILABLE: Signal = Signal::new(0, 1);
const LANGUAGE: Signal = Signal::new(1, 5);

/// 0x0F6, the slow BSI status frame (`DONNEES_BSI_LENTES`).
pub const ID_ENGINE_STATUS: u16 = 0x0f6;
/// The ignition (`ETAT_PRINCIP_SEV`, `(byte 0 & 0x18) >> 3`).
const IGNITION: Signal = Signal::new(3, 2);
/// Coolant temperature (`TEAU`; PSA: °C + 39).
const COOLANT: Signal = Signal::new(8, 8);
/// Odometer in 0.1 km (`KM_TOTAL`).
const ODOMETER: Signal = Signal::new(16, 24);
/// Outside temperature (`T_EXT_FILT`; PSA: (°C + 40) × 2).
const OUTSIDE: Signal = Signal::new(48, 8);
/// Reverse gear engaged (`ETAT_MA`).
const REVERSE: Signal = Signal::new(56, 1);

/// 0x236, electrical network status (`INFOS_BSI_236`).
pub const ID_ELECTRICAL_NETWORK: u16 = 0x236;
/// Electrical network / economy mode (`ETAT_RESEAU_ELEC`, `(byte 0 & 0xF0) >> 4`).
const ELECTRICAL_NETWORK: Signal = Signal::new(0, 4);

/// 0x0B6: the vehicle's speed.
const SPEED_FRAME: u16 = 0x0b6;
/// Speed in 0.01 km/h (`VITV`).
const SPEED: Signal = Signal::new(16, 16);

/// 0x128, the instrument cluster's lamps.
const CLUSTER: u16 = 0x128;
/// The parking brake (`FRPK`).
const PARKING_BRAKE: Signal = Signal::new(30, 1);

/// 0x2D7, the instrument cluster's video-output display mode request.
const CLUSTER_DISPLAY: u16 = 0x2d7;
/// Requested cluster LVDS2 mode (`0` none, `1` full-screen, `2` pop-up, `3` window).
const CLUSTER_DISPLAY_MODE: Signal = Signal::new(4, 2);

/// 0x0E6, the rear wheels' tick counters, and 0x3F0, the engine's speed and torque: all zero
/// for a standing car with the engine off.
const WHEEL_TICKS: u16 = 0x0e6;
const ENGINE: u16 = 0x3f0;

/// A frame with `signals` set and every other bit clear.
fn frame(signals: &[(Signal, u64)]) -> [u8; 8] {
    let mut frame = [0; 8];
    for &(signal, value) in signals {
        signal.set(&mut frame, value);
    }
    frame
}

impl Vehicle {
    /// Returns `true` when the ignition is on (`ETAT_PRINCIP_SEV != 0`).
    pub const fn is_ignition_on(&self) -> bool {
        self.ignition.is_on()
    }

    /// Returns `true` when reverse gear is engaged.
    pub fn is_reverse(&self) -> bool {
        self.gear == Gear::Reverse
    }

    /// Current vehicle speed rounded to the nearest whole km/h.
    pub fn speed_kmh(&self) -> u16 {
        ((u32::from(self.speed) + 50) / 100) as u16
    }

    /// The vehicle's frames from the bus, as the VUC sends them: what the sensor framework
    /// decodes is set, every other bit clear.
    pub fn frames(&self) -> Vec<Vec<u8>> {
        let outside = ((i64::from(self.outside_temperature) + 40) * 2).clamp(0, 255) as u64;
        [
            (
                ID_BSI,
                frame(&[
                    (NIGHT, 0),
                    (BRIGHTNESS, 15),
                    (LIFE_PHASE, u64::from(self.life_phase.code())),
                    (SHUTDOWN_MEDIA, u64::from(self.shutdown_media)),
                    (RADIO_TOGGLE, u64::from(self.radio_toggle)),
                ]),
            ),
            (
                ID_ENGINE_STATUS,
                frame(&[
                    (IGNITION, u64::from(self.ignition.code())),
                    (COOLANT, (COOLANT_TEMPERATURE + 39) as u64),
                    (ODOMETER, u64::from(self.odometer)),
                    (OUTSIDE, outside),
                    (REVERSE, u64::from(self.is_reverse())),
                ]),
            ),
            (VEHICLE_SETTINGS, frame(&[(UNITS_AVAILABLE, 1), (LANGUAGE, self.language as u64)])),
            (
                ID_ELECTRICAL_NETWORK,
                frame(&[(ELECTRICAL_NETWORK, u64::from(self.electrical_network.code()))]),
            ),
            (SPEED_FRAME, frame(&[(SPEED, u64::from(self.speed))])),
            (CLUSTER, frame(&[(PARKING_BRAKE, u64::from(self.handbrake))])),
            (CLUSTER_DISPLAY, frame(&[(CLUSTER_DISPLAY_MODE, self.cluster_display as u64)])),
            (WHEEL_TICKS, [0; 8]),
            (ENGINE, [0; 8]),
        ]
        .into_iter()
        .map(|(id, data)| bus_frame(id, &data))
        .collect()
    }
}

/// A frame from the bus with the 11-bit `id`, on the CAN channel.
pub fn bus_frame(id: u16, data: &[u8]) -> Vec<u8> {
    let mut parameters = id.to_be_bytes().to_vec();
    parameters.push(data.len() as u8);
    parameters.extend(data);
    devices::to_head_unit(CHANNEL, TYPE_FRAME, &parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plug_ins_frames_are_recognised() {
        assert_eq!(FirmwareFrame::parse(&[0x42, 0, 0, 0, 0, 1]), Some(FirmwareFrame::Ready));
        assert_eq!(FirmwareFrame::parse(&[0x42, 0x0d]), Some(FirmwareFrame::Shutdown));
        assert_eq!(
            FirmwareFrame::parse(&[0x42, 0x01, 0x01, 0xe5, 2, 0xaa, 0xbb]),
            Some(FirmwareFrame::Transmit { id: 0x1e5, data: vec![0xaa, 0xbb] })
        );
        let mut usdt = vec![0x42, 0x02, 0x03, 0x28, 12];
        usdt.extend_from_slice(&[0x00, 0x01, 0x24, 0x0a, b'S', b'W', b'R', b'3', 0, 0, 0, 0]);
        assert_eq!(
            FirmwareFrame::parse(&usdt),
            Some(FirmwareFrame::Transmit { id: 0x328, data: usdt[5..].to_vec() })
        );
        // Malformed / truncated / out-of-range frames are rejected without panicking.
        for bad in [
            &[][..],
            &[0x42],
            &[0x02, 0x00],
            &[0x42, 0x01],
            &[0x42, 0x01, 0x01, 0xe5],
            &[0x42, 0x01, 0x01, 0xe5, 3, 0xaa],
            &[0x42, 0x01, 0x01, 0xe5, 1, 0xaa, 0xbb],
            &[0x42, 0x01, 0x08, 0x00, 1, 0xaa],
            &[0x42, 0x99, 0x00],
        ] {
            assert_eq!(FirmwareFrame::parse(bad), None, "{bad:02x?}");
        }
    }

    /// The data of the frame with `id` among `frames`.
    fn data(frames: &[Vec<u8>], id: u16) -> [u8; 8] {
        let frame = frames.iter().find(|frame| frame[2..4] == id.to_be_bytes()).unwrap();
        frame[5..].try_into().unwrap()
    }

    #[test]
    fn signals_are_numbered_from_the_top_bit_of_byte_0() {
        let mut frame = [0; 8];
        Signal::new(0, 1).set(&mut frame, 1);
        Signal::new(16, 16).set(&mut frame, 0x1234);
        Signal::new(30, 1).set(&mut frame, 1);
        Signal::new(56, 8).set(&mut frame, 0xab);
        assert_eq!(frame, [0x80, 0, 0x12, 0x34 | 0x02, 0, 0, 0, 0xab]);
        assert_eq!(Signal::new(28, 4).get(&[0, 0, 0, 0x0f, 0, 0, 0, 0]), 15);
        Signal::new(0, 1).set(&mut frame, 0);
        assert_eq!(frame[0], 0, "cleared");
    }

    #[test]
    fn a_parked_vehicle_reports_ignition_on_and_no_speed() {
        let frames = Vehicle::default().frames();
        assert_eq!(frames.len(), 9);
        assert!(frames.iter().all(|frame| frame[..2] == [0x02, 0x01] && frame[4] == 8));

        let engine = data(&frames, ID_ENGINE_STATUS);
        assert_eq!(IGNITION.get(&engine), 1, "ignition on");
        assert_eq!(ODOMETER.get(&engine), 100_000, "10 000.0 km");
        assert_eq!(OUTSIDE.get(&engine), 120, "20 °C outside");
        assert_eq!(CLUSTER_DISPLAY_MODE.get(&data(&frames, CLUSTER_DISPLAY)), 0, "no video");

        let nav = Vehicle { cluster_display: ClusterDisplayMode::FullScreen, ..Vehicle::default() };
        let nav_frame = data(&nav.frames(), CLUSTER_DISPLAY);
        assert_eq!(nav_frame[0], 0x04, "B0.4 2-bit field set to FULL_SCREEN (1)");
        assert_eq!(CLUSTER_DISPLAY_MODE.get(&nav_frame), 1);
        assert_eq!(COOLANT.get(&engine), 59, "20 °C coolant");
        assert_eq!(REVERSE.get(&engine), 0);
        assert_eq!(SPEED.get(&data(&frames, SPEED_FRAME)), 0, "standing");
        assert_eq!(PARKING_BRAKE.get(&data(&frames, CLUSTER)), 1);
        let bsi = data(&frames, ID_BSI);
        assert_eq!((NIGHT.get(&bsi), BRIGHTNESS.get(&bsi), LIFE_PHASE.get(&bsi)), (0, 15, 1));
        assert_eq!(bsi, [0, 0, 0, 0x0f, 0x01, 0, 0, 0], "nothing but the signals");
        assert_eq!(data(&frames, ID_ELECTRICAL_NETWORK), [0; 8], "normal electrical network");

        let off =
            Vehicle { ignition: Ignition::Off, gear: Gear::Reverse, ..Vehicle::default() }.frames();
        let engine = data(&off, ID_ENGINE_STATUS);
        assert_eq!((IGNITION.get(&engine), REVERSE.get(&engine)), (0, 1));
    }

    #[test]
    fn the_bsi_reports_german_by_default_and_encodes_every_installed_language() {
        assert_eq!(data(&Vehicle::default().frames(), 0x260), [0x88, 0, 0, 0, 0, 0, 0, 0]);
        for &language in Language::ALL {
            assert_eq!(Language::from_name(language.name()), Some(language));
            let car = Vehicle { language, ..Vehicle::default() };
            let settings = data(&car.frames(), 0x260);
            assert_eq!(UNITS_AVAILABLE.get(&settings), 1);
            assert_eq!(LANGUAGE.get(&settings), language as u64);
        }
    }

    #[test]
    fn bsi_power_signals_sit_at_the_exact_vuc_wire_positions() {
        let vehicle = Vehicle {
            ignition: Ignition::Starter,
            life_phase: LifePhase::SwitchToStandby,
            shutdown_media: true,
            radio_toggle: true,
            electrical_network: ElectricalNetwork::Economy,
            ..Vehicle::default()
        };
        let frames = vehicle.frames();
        let bsi = data(&frames, ID_BSI);
        assert_eq!(bsi[4] & 0x07, 2, "PHASE_VIE = SwitchToStandby");
        assert_eq!(bsi[6], 0x80 | 0x02, "DMD_EXTINCTION_MEDIA | CDE_M_A_RADIO (inhibit bit 0)");
        assert_eq!(SHUTDOWN_MEDIA.get(&bsi), 1);
        assert_eq!(RADIO_TOGGLE.get(&bsi), 1);

        let engine = data(&frames, ID_ENGINE_STATUS);
        assert_eq!((engine[0] & 0x18) >> 3, 2, "ETAT_PRINCIP_SEV = DEM");

        let net = data(&frames, ID_ELECTRICAL_NETWORK);
        assert_eq!((net[0] & 0xf0) >> 4, 1, "ETAT_RESEAU_ELEC = Economy");
        assert_eq!(net, [0x10, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn bsi_enums_round_trip_names_and_predicates() {
        for phase in LifePhase::ALL {
            assert_eq!(LifePhase::from_name(phase.name()), Some(phase));
        }
        assert!(LifePhase::Normal.is_active() && LifePhase::ComOff.is_active());
        assert!(!LifePhase::Standby.is_active() && !LifePhase::SwitchToStandby.is_active());

        for ign in Ignition::ALL {
            assert_eq!(Ignition::from_name(ign.name()), Some(ign));
        }
        assert!(!Ignition::Off.is_on());
        assert!(Ignition::On.is_on() && Ignition::Starter.is_on() && Ignition::Undefined.is_on());

        for net in ElectricalNetwork::ALL {
            assert_eq!(ElectricalNetwork::from_name(net.name()), Some(net));
        }
        assert!(!ElectricalNetwork::Normal.is_economy());
        assert!(ElectricalNetwork::Economy.is_economy());
        assert!(ElectricalNetwork::EconomySecondary.is_economy());
    }

    #[test]
    fn speed_rounding_and_parked_defaults() {
        let parked = Vehicle::default();
        assert_eq!(parked.gear, Gear::Park);
        assert_eq!(parked.trip, 0);
        assert_eq!(parked.speed_kmh(), 0);

        let at = |speed| Vehicle { speed, ..Vehicle::default() };
        assert_eq!(at(49).speed_kmh(), 0);
        assert_eq!(at(50).speed_kmh(), 1);
        assert_eq!(at(7_400).speed_kmh(), 74);
        assert_eq!(at(12_800).speed_kmh(), 128);
        assert_eq!(at(u16::MAX).speed_kmh(), 655);
    }
}
