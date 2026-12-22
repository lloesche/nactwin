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
//! | `02 03 <ts:u32be> <id> <len> <data>` | VUC | a timestamped frame from the bus (VUC clock ms, big-endian) |
//! | `02 0a <ts:u32le>` | VUC | clock synchronization for timestamped frames (VUC clock ms, little-endian) |
//!
//! The plug-in only starts once the driver reports the link synchronised
//! (`/sys/bus/vuc/drivers/vuc_rtp/sync_state` reads `1`), and then announces itself. The
//! sensor framework keeps every signal's last value and expects no repetition for static vehicle
//! state, so the emulated VUC sends the vehicle's state frames when the plug-in announces itself
//! and whenever the vehicle changes. The body controller's date/time frame (`0x276`) is broadcast
//! periodically at the car's 1 Hz rate ([`CLOCK_PERIOD`]).
//!
//! The frames' layouts are the sensor framework's (it decodes each frame as a big-endian 64-bit
//! value); value encodings marked "PSA" follow the manufacturer's common practice, which the
//! firmware doesn't show.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
/// Message type of a standard CAN frame carrying a 32-bit big-endian VUC millisecond timestamp.
const TYPE_TIMESTAMPED_FRAME: u8 = 0x03;
/// Message type of the VUC-to-SoC clock synchronization frame (32-bit little-endian milliseconds).
const TYPE_TIME_SYNC: u8 = 0x0a;
/// Message type of the plug-in's farewell.
const TYPE_SHUTDOWN: u8 = 0x0d;

/// The two kinds of transmission the head unit sends to the bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transmission {
    Standard,
    Diagnostic,
}

/// What the firmware wrote on the CAN channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirmwareFrame {
    Ready,
    Shutdown,
    /// A frame for the bus.
    Transmit {
        kind: Transmission,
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
            (op @ (TYPE_FRAME | TYPE_USDT), [high, low, len, data @ ..])
                if data.len() == usize::from(*len) =>
            {
                let id = u16::from_be_bytes([*high, *low]);
                (id <= MAX_CAN_ID).then(|| FirmwareFrame::Transmit {
                    kind: if op == TYPE_USDT {
                        Transmission::Diagnostic
                    } else {
                        Transmission::Standard
                    },
                    id,
                    data: data.to_vec(),
                })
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
    /// Forward drive (`D1`..`D6`).
    Drive(ForwardGear),
    /// Manual selector mode (`M1`..`M6`).
    Manual(ForwardGear),
}

/// Each row gives a BSI code, link and settings name, English label and calibration suffix.
/// The firmware uses some unexpected spellings for its public resource switches.
macro_rules! languages {
    ($($(#[$attr:meta])* $language:ident = $code:literal, $name:literal, $label:literal,
        $switch:literal;)*) => {
        /// The display languages supported by the car's BSI and firmware.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum Language {
            $($(#[$attr])* $language = $code,)*
        }

        impl Language {
            /// The installed translations in English alphabetical order.
            pub const ALL: &[Self] = &[$(Self::$language,)*];

            /// The public calibration switch for this translation.
            pub const fn switch(self) -> &'static str {
                match self {
                    $(Self::$language => concat!("ERG_OVIP_DAT_DG_", $switch),)*
                }
            }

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
    /// Full-screen navigation map (`1`, rendered at `768 × 400` in the `800 × 480` surface).
    FullScreen = 1,
    /// Pop-up map window (`2`).
    PopUp = 2,
    /// Embedded map window (`3`).
    Window = 3,
}

impl ClusterDisplayMode {
    /// Physical LVDS2 framebuffer surface width in pixels (`800 × 480`).
    pub const SURFACE_WIDTH_PX: u16 = 800;
    /// Physical LVDS2 framebuffer surface height in pixels (`800 × 480`).
    pub const SURFACE_HEIGHT_PX: u16 = 480;
    /// Full-screen LVDS2 cluster map viewport width in pixels (`768`, matching
    /// `ERG_OVIP_EXPORT_NAV_VIDEO_FULL_WIDTH = 0x0300`).
    pub const FULL_WIDTH_PX: u16 = 768;
    /// Full-screen LVDS2 cluster map viewport height in pixels (`400`, matching
    /// `ERG_OVIP_EXPORT_NAV_VIDEO_FULL_HEIGHT = 0x0190`).
    pub const FULL_HEIGHT_PX: u16 = 400;
    /// Embedded `Window` LVDS2 map viewport width in pixels (`384`, matching
    /// `ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_WIDTH = 0x0180`).
    pub const WINDOW_WIDTH_PX: u16 = 384;
    /// Embedded `Window` LVDS2 map viewport height in pixels (`400`, matching
    /// `ERG_OVIP_EXPORT_NAV_VIDEO_FENETRE_HEIGHT = 0x0190`).
    pub const WINDOW_HEIGHT_PX: u16 = 400;

    /// Horizontal and vertical fractions `(u_max, v_max)` of the `800 × 480` LVDS2 surface
    /// occupied by active map video in this mode (`None` when no LVDS2 video stream is requested).
    pub const fn video_uv_bounds(self) -> Option<(f32, f32)> {
        match self {
            Self::FullScreen => Some((
                Self::FULL_WIDTH_PX as f32 / Self::SURFACE_WIDTH_PX as f32,
                Self::FULL_HEIGHT_PX as f32 / Self::SURFACE_HEIGHT_PX as f32,
            )),
            Self::Window => Some((
                Self::WINDOW_WIDTH_PX as f32 / Self::SURFACE_WIDTH_PX as f32,
                Self::WINDOW_HEIGHT_PX as f32 / Self::SURFACE_HEIGHT_PX as f32,
            )),
            Self::NoVideo | Self::PopUp => None,
        }
    }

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

/// One-based instrument cluster theme index shared with the NAC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClusterTheme(u8);

impl ClusterTheme {
    /// Only the eight theme slots advertised on 0x2e7 are addressable.
    pub fn new(index: u8) -> Option<Self> {
        (1..=8).contains(&index).then_some(Self(index))
    }

    /// The active theme byte on 0x217.
    pub fn index(self) -> u8 {
        self.0
    }
}

impl Default for ClusterTheme {
    fn default() -> Self {
        Self(3) // Blue on the reference vehicle.
    }
}

/// The digital instrument cluster (DNH) shares the touchscreen's eight themes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClusterThemeState {
    pub(crate) current: ClusterTheme,
    requested: Option<ClusterTheme>,
}

pub mod climate;
mod drive;
mod driving;
mod settings;
/// Only live, standard transmissions can operate vehicle and climate controls.
pub(crate) fn is_switch_command(id: u16) -> bool {
    matches!(id, CLUSTER_COMMAND | drive::ASSISTANCE_COMMAND | SETTINGS_REQUEST | climate::COMMAND)
}
pub use drive::{DriveButton, DrivingAids};
pub use driving::{
    DEFAULT_FUEL_PCT, DEFAULT_RANGE_KM, DrivingState, DrivingTelemetry, ForwardGear,
    IGNITION_OFF_VOLTAGE_DV, MAX_ACCEL_PEDAL, MAX_CONSO_TENTHS, MAX_ODOMETER_TENTHS, MAX_RANGE_KM,
    MAX_RPM, MAX_STT_SECS, MAX_TRIP_DISTANCE_KM, MAX_TRIP_SPEED_KMH, OBC_INVALID_U8,
    OBC_INVALID_U16, PARKED_IDLE_RPM, RUNNING_VOLTAGE_DV, TripReading, WHEEL_TICK_MODULUS,
    trip_reset_levels,
};
pub use settings::{SETTINGS_REQUEST, VehicleSettings};

/// The vehicle as the head unit's CAN frames and the instrument cluster describe it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vehicle {
    /// Ignition state (`ETAT_PRINCIP_SEV` in `0x0F6`).
    pub ignition: Ignition,
    /// Comfort CAN life phase (`PHASE_VIE` in `0x036`).
    pub life_phase: LifePhase,
    /// BSI request to shut off media (`DMD_EXTINCTION_MEDIA`, bit 48 of `0x036`).
    pub shutdown_media: bool,
    /// Display blackout / dark-screen state (`BLACK_PANEL`, bit 27 of `0x036`).
    pub black_panel: bool,
    /// Facade ON/OFF button toggle (`CDE_M_A_RADIO`, bit 54 of `0x036`; inhibit bit 55 stays 0).
    pub radio_toggle: bool,
    /// Electrical network / economy mode (`ETAT_RESEAU_ELEC` in `0x236`).
    pub electrical_network: ElectricalNetwork,
    /// The display language the BSI broadcasts on the comfort bus (`0x260`).
    pub language: Language,
    /// Current driving aid settings.
    pub aids: DrivingAids,
    /// Front and rear climate feedback. Only the VUC updates this field.
    /// The dashboard keeps climate state in its HVAC controller, separate from the BSI.
    pub climate: climate::Climate,
    /// Lighting, access, comfort and safety preferences reported by the BSI.
    pub settings: VehicleSettings,
    /// LVDS2 video output mode requested by the instrument cluster (`0x2d7`).
    pub cluster_display: ClusterDisplayMode,
    /// Theme shown on the instrument cluster.
    pub cluster_themes: ClusterThemeState,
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
    /// Extended chassis, powertrain, OBC, and 12 V supply telemetry (`speed`, `gear`, `handbrake`,
    /// and `odometer` live above).
    pub driving: DrivingTelemetry,
    /// Set once non-baseline driving telemetry has been applied; read only where CAN frames are
    /// chosen so an untouched parked car stays byte-for-byte on its 16-frame baseline.
    pub has_been_driven: bool,
}

impl Default for Vehicle {
    /// Parked with the ignition on: the state that powers the head unit.
    fn default() -> Self {
        Vehicle {
            ignition: Ignition::On,
            life_phase: LifePhase::Normal,
            shutdown_media: false,
            black_panel: false,
            radio_toggle: false,
            electrical_network: ElectricalNetwork::Normal,
            language: Language::default(),
            aids: DrivingAids::default(),
            climate: Default::default(),
            settings: VehicleSettings::default(),
            cluster_display: ClusterDisplayMode::default(),
            cluster_themes: ClusterThemeState::default(),
            speed: 0,
            gear: Gear::Park,
            handbrake: true,
            trip: 0,
            odometer: 100_000,
            outside_temperature: 20,
            driving: DrivingTelemetry::default(),
            has_been_driven: false,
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
    fn get(self, frame: &[u8; 8]) -> u64 {
        let shift = 64 - self.start - self.len;
        (u64::from_be_bytes(*frame) >> shift) & (u64::MAX >> (64 - self.len))
    }
}

/// 0x036, the body controller (`COMMANDES_BSI`).
pub const ID_BSI: u16 = 0x036;
/// Day (0) or night (`ETAT_JN`).
const NIGHT: Signal = Signal::new(26, 1);
/// Display blackout / dark-screen request (`BLACK_PANEL`, byte 3 `& 0x10`).
const BLACK_PANEL: Signal = Signal::new(27, 1);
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
/// Whole Celsius degrees representable in the BSI's unsigned half-degree byte.
pub const OUTSIDE_TEMPERATURE: std::ops::RangeInclusive<i8> = -40..=87;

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
/// The six Personal-view widgets this cluster advertises on `0x2d7` (`B0.7..B2.3`, MSB-first).
const PERSONAL_WIDGET_BITS: [Signal; 6] = [
    Signal::new(7, 1),  // B0.7: tachometer (Drehzahlmesser)
    Signal::new(8, 1),  // B1.0: driving aids (Fahrassistenzsysteme)
    Signal::new(9, 1),  // B1.1: blank (Leer)
    Signal::new(12, 1), // B1.4: engine temperature (Motortemperat.)
    Signal::new(17, 1), // B2.1: navigation (Navigation)
    Signal::new(19, 1), // B2.3: trip computer (Bordcomputer)
];
// 0x2d7 acknowledges a change at bit 2. The cluster advertises one byte
// per theme on 0x2e7 and the active index in byte 7 on 0x217. The head
// unit requests an index in byte 0 on 0x2e9.
const THEME_ACK: Signal = Signal::new(2, 1);
const AVAILABLE_THEMES: u16 = 0x2e7;
const ACTIVE_THEME: u16 = 0x217;
const REQUESTED_THEME: u16 = 0x2e9;
const CLUSTER_COMMAND: u16 = 0x1a9;
/// 0x1a9 byte 6, mask 0x60. A value of three requests a theme change.
const THEME_CHANGE: Signal = Signal::new(49, 2);

/// 0x0E6, the rear wheels' tick counters, and 0x3F0, the engine's speed and torque: all zero
/// for a standing car with the engine off.
const WHEEL_TICKS: u16 = 0x0e6;
const ENGINE: u16 = 0x3f0;

/// 0x276, the body controller's date and time broadcast.
pub const CLOCK_FRAME: u16 = 0x276;
/// Head unit request to set the BSI clock (`HORLOGE_REP`).
pub const CLOCK_REQUEST: u16 = 0x39b;
/// How often the body controller broadcasts `0x276` on the comfort CAN bus (1 Hz).
pub const CLOCK_PERIOD: Duration = Duration::from_secs(1);
/// Time format: `0` = 12-hour, `1` = 24-hour.
const TIME_FORMAT: Signal = Signal::new(0, 1);
/// Year offset from [`DateTime::MIN_YEAR`] (`0..=125`).
const CLOCK_YEAR: Signal = Signal::new(1, 7);
/// Display mode: `0` = steady, `1` = flashing (unset clock).
const CLOCK_FLASHING: Signal = Signal::new(11, 1);
/// Month (`1..=12`).
const CLOCK_MONTH: Signal = Signal::new(12, 4);
/// Day of month (`1..=31`).
const CLOCK_DAY: Signal = Signal::new(18, 6);
/// Hour (`0..=23`).
const CLOCK_HOUR: Signal = Signal::new(27, 5);
/// Minute (`0..=59`).
const CLOCK_MINUTE: Signal = Signal::new(34, 6);

/// Local wall-clock date and time as the body controller broadcasts it on CAN `0x276`.
///
/// The car's comfort bus carries local time with no timezone field and minute resolution.
/// Valid years run from [`Self::MIN_YEAR`] (`2000`) to [`Self::MAX_YEAR`] (`2125`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    /// `true` for 24-hour display (`1` on the bus), `false` for 12-hour (`0`).
    pub hour_24: bool,
}

impl DateTime {
    /// Earliest calendar year representable on CAN `0x276`.
    pub const MIN_YEAR: u16 = 2000;
    /// Latest calendar year accepted by the head unit on CAN `0x276` (`year - 2000 == 125`).
    pub const MAX_YEAR: u16 = 2125;

    /// Whether every field is within the bus's valid range and the date exists on the Gregorian
    /// calendar.
    pub fn is_valid(&self) -> bool {
        (Self::MIN_YEAR..=Self::MAX_YEAR).contains(&self.year)
            && (1..=12).contains(&self.month)
            && (1..=days_in_month(self.year, self.month)).contains(&self.day)
            && self.hour <= 23
            && self.minute <= 59
    }

    /// Converts an eight-byte `HORLOGE_REP` request (`0x39b`) to local minutes since 1970.
    /// The five calendar fields match `0x276`. Only the calendar fields determine validity.
    pub fn requested_minutes(data: &[u8]) -> Option<i64> {
        let bytes: &[u8; 8] = data.try_into().ok()?;
        let time = Self {
            year: Self::MIN_YEAR + CLOCK_YEAR.get(bytes) as u16,
            month: CLOCK_MONTH.get(bytes) as u8,
            day: CLOCK_DAY.get(bytes) as u8,
            hour: CLOCK_HOUR.get(bytes) as u8,
            minute: CLOCK_MINUTE.get(bytes) as u8,
            hour_24: TIME_FORMAT.get(bytes) != 0,
        };
        if !time.is_valid() {
            return None;
        }
        let years: i64 = (1970..time.year).map(|y| 365 + i64::from(is_leap_year(y))).sum();
        let months: i64 = (1..time.month).map(|m| i64::from(days_in_month(time.year, m))).sum();
        let days = years + months + i64::from(time.day) - 1;
        Some((days * 24 + i64::from(time.hour)) * 60 + i64::from(time.minute))
    }

    /// Converts signed seconds since `1970-01-01 00:00:00` (already shifted to local wall-clock
    /// time) into a valid [`DateTime`], returning `None` if the year falls outside
    /// `2000..=2125`.
    pub fn from_unix_seconds(local_secs: i64, hour_24: bool) -> Option<Self> {
        let days = local_secs.div_euclid(86_400);
        let of_day = local_secs.rem_euclid(86_400) as u32;
        let (year, month, day) = civil_from_days(days);
        let year = u16::try_from(year).ok()?;
        let date_time = Self {
            year,
            month,
            day,
            hour: (of_day / 3600) as u8,
            minute: ((of_day / 60) % 60) as u8,
            hour_24,
        };
        date_time.is_valid().then_some(date_time)
    }

    /// Converts a UTC [`SystemTime`] shifted by `utc_offset_secs` into a valid local [`DateTime`].
    pub fn from_utc(utc: SystemTime, utc_offset_secs: i64, hour_24: bool) -> Option<Self> {
        let unix_secs = i64::try_from(utc.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
        Self::from_unix_seconds(unix_secs.checked_add(utc_offset_secs)?, hour_24)
    }

    /// Encodes this date/time into an 8-byte CAN `0x276` payload (steady display, bytes `5..8`
    /// zeroed), or `None` if invalid.
    pub fn encode(&self) -> Option<[u8; 8]> {
        if !self.is_valid() {
            return None;
        }
        Some(frame(&[
            (TIME_FORMAT, u64::from(self.hour_24)),
            (CLOCK_YEAR, u64::from(self.year - Self::MIN_YEAR)),
            (CLOCK_FLASHING, 0),
            (CLOCK_MONTH, u64::from(self.month)),
            (CLOCK_DAY, u64::from(self.day)),
            (CLOCK_HOUR, u64::from(self.hour)),
            (CLOCK_MINUTE, u64::from(self.minute)),
        ]))
    }
}

/// Whether `year` is a Gregorian leap year.
fn is_leap_year(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

/// Number of days in `month` (`1..=12`) of `year`, or `0` if `month` is out of range.
fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Proleptic Gregorian calendar date from days since `1970-01-01` (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A frame with `signals` set and every other bit clear.
fn frame(signals: &[(Signal, u64)]) -> [u8; 8] {
    let mut frame = [0; 8];
    for &(signal, value) in signals {
        signal.set(&mut frame, value);
    }
    frame
}

impl Vehicle {
    fn vehicle_settings(&self) -> [u8; 8] {
        let mut frame = self.settings.snapshot();
        UNITS_AVAILABLE.set(&mut frame, 1);
        LANGUAGE.set(&mut frame, self.language as u64);
        frame
    }

    fn active_theme(&self) -> [u8; 8] {
        [0, 0, 0, 0, 0, 0, 0, self.cluster_themes.current.index()]
    }

    fn display_frame(&self, ack: bool) -> [u8; 8] {
        let mut data = frame(&[
            (CLUSTER_DISPLAY_MODE, self.cluster_display as u64),
            (THEME_ACK, u64::from(ack)),
        ]);
        for signal in PERSONAL_WIDGET_BITS {
            signal.set(&mut data, 1);
        }
        data
    }

    /// The NAC also sends 0x2e9 at startup. Only a subsequent change command
    /// applies the requested index. Report it before pulsing the acknowledgement.
    pub(crate) fn cluster_reply(&mut self, id: u16, data: &[u8]) -> Option<[Vec<u8>; 3]> {
        match id {
            REQUESTED_THEME => {
                self.cluster_themes.requested = match data {
                    [theme, _, _, _, _, _, _, _] => ClusterTheme::new(*theme),
                    _ => None,
                };
                None
            }
            CLUSTER_COMMAND => {
                // Pair with the next command only. An idle command follows
                // the startup index and must discard it without changing theme.
                let theme = self.cluster_themes.requested.take()?;
                if THEME_CHANGE.get(data.try_into().ok()?) != 3 {
                    return None;
                }
                self.cluster_themes.current = theme;
                Some([
                    bus_frame(ACTIVE_THEME, &self.active_theme()),
                    bus_frame(CLUSTER_DISPLAY, &self.display_frame(true)),
                    bus_frame(CLUSTER_DISPLAY, &self.display_frame(false)),
                ])
            }
            _ => None,
        }
    }

    pub(crate) fn reset_cluster_request(&mut self) {
        self.cluster_themes.requested = None;
    }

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

    /// Packs canonical `Vehicle` fields and [`DrivingTelemetry`] into a wire snapshot.
    pub fn driving_state(&self) -> DrivingState {
        DrivingState {
            speed: self.speed,
            gear: self.gear,
            handbrake: self.handbrake,
            odometer: self.odometer,
            telemetry: self.driving,
        }
    }

    fn parked_baseline(&self) -> DrivingState {
        let base = Vehicle::default();
        DrivingState {
            speed: 0,
            gear: Gear::Park,
            handbrake: true,
            odometer: base.odometer,
            telemetry: base.driving.parked_from(self.is_ignition_on()),
        }
    }

    /// Updates ignition state and adjusts parked idle RPM / 12 V supply voltage (returning any
    /// moving vehicle to parked when ignition is switched off).
    pub fn set_ignition(&mut self, ignition: Ignition) {
        self.ignition = ignition;
        if !ignition.is_on() {
            self.speed = 0;
            self.gear = Gear::Park;
            self.handbrake = true;
            self.driving = self.driving.parked_from(false);
        } else if self.speed == 0 {
            self.driving = self.driving.parked_from(true);
        }
    }

    /// Applies live driving telemetry received from the host, keeping canonical `Vehicle` fields
    /// single-sourced. Untouched parked baseline states leave `has_been_driven` clear.
    pub fn apply_driving(&mut self, state: DrivingState) {
        if state != self.parked_baseline() {
            self.has_been_driven = true;
        }
        self.speed = state.speed;
        self.gear = state.gear;
        self.handbrake = state.handbrake;
        self.odometer = state.odometer;
        self.driving = state.telemetry;
    }

    /// Returns a moving/engaged vehicle cleanly to parked when the host link drops. Returns `true`
    /// if driving state changed and should be flushed to the CAN channel.
    pub fn reset_driving_to_parked(&mut self) -> bool {
        if !self.has_been_driven {
            return false;
        }
        let current = self.driving_state();
        let parked = DrivingState {
            speed: 0,
            gear: Gear::Park,
            handbrake: true,
            odometer: self.odometer,
            telemetry: current.telemetry.parked_from(self.is_ignition_on()),
        };
        if parked == current {
            return false;
        }
        self.apply_driving(parked);
        true
    }

    fn engine_status_frame(&self) -> [u8; 8] {
        let outside = ((i64::from(self.outside_temperature) + 40) * 2).clamp(0, 255) as u64;
        frame(&[
            (IGNITION, u64::from(self.ignition.code())),
            (COOLANT, (COOLANT_TEMPERATURE + 39) as u64),
            (ODOMETER, u64::from(self.odometer)),
            (OUTSIDE, outside),
            (REVERSE, u64::from(self.is_reverse())),
        ])
    }

    /// Only the CAN/VUC frames carrying driving, chassis, OBC, and 12 V voltage telemetry.
    ///
    /// Frames consumed by dead reckoning (`0x0E6` wheel ticks and `0x0F6` reverse gear) are sent
    /// with VUC millisecond timestamps (`02 03`) so the CAN plug-in forwards monotonic sample
    /// timestamps to the positioning stack instead of zero.
    pub fn driving_frames(&self, timestamp_ms: u32) -> Vec<Vec<u8>> {
        if !self.has_been_driven {
            return Vec::new();
        }
        let driving = self.driving;
        let mut frames = vec![
            timestamped_bus_frame(timestamp_ms, ID_ENGINE_STATUS, &self.engine_status_frame()),
            bus_frame(SPEED_FRAME, &driving.speed_frame(self.speed)),
            bus_frame(CLUSTER, &DrivingTelemetry::cluster_frame(self.gear, self.handbrake)),
            timestamped_bus_frame(timestamp_ms, WHEEL_TICKS, &driving.wheel_ticks_frame()),
            bus_frame(ENGINE, &driving.engine_frame()),
        ];
        frames.extend(driving.extra_frames(self.is_ignition_on() && self.aids.stop_start));
        frames
    }

    /// The vehicle's frames from the bus, as the VUC sends them: what the sensor framework
    /// decodes is set, every other bit clear.
    pub fn frames(&self) -> Vec<Vec<u8>> {
        self.frames_at(None)
    }

    /// Like [`frames`](Self::frames), but when `timestamp_ms` is `Some` (an active time-synced
    /// driving session), timestamps `0x0F6` (reverse gear) with `02 03` and omits `0x0E6` (rear
    /// wheel ticks) so only `driving_frames` ever emits `0x0E6` once time-synced.
    pub fn frames_at(&self, timestamp_ms: Option<u32>) -> Vec<Vec<u8>> {
        let (speed_frame, cluster_frame, wheel_ticks, engine) = if self.has_been_driven {
            (
                self.driving.speed_frame(self.speed),
                DrivingTelemetry::cluster_frame(self.gear, self.handbrake),
                self.driving.wheel_ticks_frame(),
                self.driving.engine_frame(),
            )
        } else {
            (
                frame(&[(SPEED, u64::from(self.speed))]),
                frame(&[(PARKING_BRAKE, u64::from(self.handbrake))]),
                [0; 8],
                [0; 8],
            )
        };
        let mut out: Vec<Vec<u8>> = [
            (
                ID_BSI,
                frame(&[
                    (NIGHT, 0),
                    (BLACK_PANEL, u64::from(self.black_panel)),
                    (BRIGHTNESS, 15),
                    (LIFE_PHASE, u64::from(self.life_phase.code())),
                    (SHUTDOWN_MEDIA, u64::from(self.shutdown_media)),
                    (RADIO_TOGGLE, u64::from(self.radio_toggle)),
                ]),
            ),
            (ID_ENGINE_STATUS, self.engine_status_frame()),
            (settings::EQUIPMENT, self.settings.equipment()),
            (VEHICLE_SETTINGS, self.vehicle_settings()),
            (
                ID_ELECTRICAL_NETWORK,
                frame(&[(ELECTRICAL_NETWORK, u64::from(self.electrical_network.code()))]),
            ),
            (SPEED_FRAME, speed_frame),
            (CLUSTER, cluster_frame),
            (AVAILABLE_THEMES, [1; 8]),
            (ACTIVE_THEME, self.active_theme()),
            (CLUSTER_DISPLAY, self.display_frame(false)),
            (climate::FRONT, self.climate.front()),
            (climate::REAR, self.climate.rear_frame()),
            (drive::AID_LAMPS, self.aids.lamps()),
            (drive::TRACTION_LAMP, self.aids.traction_lamp()),
            (WHEEL_TICKS, wheel_ticks),
            (ENGINE, engine),
        ]
        .into_iter()
        .filter_map(|(id, data)| match timestamp_ms {
            Some(_) if id == WHEEL_TICKS => None,
            Some(ts) if id == ID_ENGINE_STATUS => Some(timestamped_bus_frame(ts, id, &data)),
            _ => Some(bus_frame(id, &data)),
        })
        .collect();
        if self.has_been_driven {
            out.extend(self.driving.extra_frames(self.is_ignition_on() && self.aids.stop_start));
        }
        out
    }
}

/// A frame from the bus with the 11-bit `id`, on the CAN channel.
pub fn bus_frame(id: u16, data: &[u8]) -> Vec<u8> {
    let mut parameters = id.to_be_bytes().to_vec();
    parameters.push(data.len() as u8);
    parameters.extend(data);
    devices::to_head_unit(CHANNEL, TYPE_FRAME, &parameters)
}

/// A standard CAN frame prefixed with a 32-bit big-endian VUC millisecond timestamp (`02 03`).
pub fn timestamped_bus_frame(timestamp_ms: u32, id: u16, data: &[u8]) -> Vec<u8> {
    let mut parameters = Vec::with_capacity(7 + data.len());
    parameters.extend_from_slice(&timestamp_ms.to_be_bytes());
    parameters.extend_from_slice(&id.to_be_bytes());
    parameters.push(data.len() as u8);
    parameters.extend_from_slice(data);
    devices::to_head_unit(CHANNEL, TYPE_TIMESTAMPED_FRAME, &parameters)
}

/// Clock-synchronization frame (`02 0a`) aligning the CAN plug-in's timestamp translation with the
/// VUC's 32-bit millisecond counter (encoded little-endian).
pub fn time_sync_frame(timestamp_ms: u32) -> Vec<u8> {
    devices::to_head_unit(CHANNEL, TYPE_TIME_SYNC, &timestamp_ms.to_le_bytes())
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
            Some(FirmwareFrame::Transmit {
                kind: Transmission::Standard,
                id: 0x1e5,
                data: vec![0xaa, 0xbb]
            })
        );
        let mut usdt = vec![0x42, 0x02, 0x03, 0x28, 12];
        usdt.extend_from_slice(&[0x00, 0x01, 0x24, 0x0a, b'S', b'W', b'R', b'3', 0, 0, 0, 0]);
        assert_eq!(
            FirmwareFrame::parse(&usdt),
            Some(FirmwareFrame::Transmit {
                kind: Transmission::Diagnostic,
                id: 0x328,
                data: usdt[5..].to_vec()
            })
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
        assert_eq!(frames.len(), 16);
        assert_eq!(data(&frames, AVAILABLE_THEMES), [1; 8]);
        assert_eq!(data(&frames, ACTIVE_THEME), [0, 0, 0, 0, 0, 0, 0, 3]);
        assert!(frames.iter().all(|frame| frame[..2] == [0x02, 0x01] && frame[4] == 8));

        let engine = data(&frames, ID_ENGINE_STATUS);
        assert_eq!(IGNITION.get(&engine), 1, "ignition on");
        assert_eq!(ODOMETER.get(&engine), 100_000, "10 000.0 km");
        assert_eq!(OUTSIDE.get(&engine), 120, "20 °C outside");
        assert_eq!(CLUSTER_DISPLAY_MODE.get(&data(&frames, CLUSTER_DISPLAY)), 0, "no video");

        let nav = Vehicle { cluster_display: ClusterDisplayMode::FullScreen, ..Vehicle::default() };
        let nav_frame = data(&nav.frames(), CLUSTER_DISPLAY);
        assert_eq!(
            nav_frame,
            [0x05, 0xc8, 0x50, 0, 0, 0, 0, 0],
            "B0.4 FULL_SCREEN (1) plus the six advertised Personal widgets"
        );
        assert_eq!(CLUSTER_DISPLAY_MODE.get(&nav_frame), 1);
        for signal in PERSONAL_WIDGET_BITS {
            assert_eq!(signal.get(&nav_frame), 1);
        }
        assert_eq!(ClusterDisplayMode::NoVideo.video_uv_bounds(), None);
        assert_eq!(ClusterDisplayMode::PopUp.video_uv_bounds(), None);
        assert_eq!(
            ClusterDisplayMode::FullScreen.video_uv_bounds(),
            Some((768.0 / 800.0, 400.0 / 480.0))
        );
        assert_eq!(
            ClusterDisplayMode::Window.video_uv_bounds(),
            Some((384.0 / 800.0, 400.0 / 480.0))
        );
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
        assert_eq!(data(&Vehicle::default().frames(), 0x260), [0x88, 4, 5, 0x88, 0x30, 4, 0x12, 0]);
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
            black_panel: true,
            radio_toggle: true,
            electrical_network: ElectricalNetwork::Economy,
            ..Vehicle::default()
        };
        let frames = vehicle.frames();
        let bsi = data(&frames, ID_BSI);
        assert_eq!(bsi[3], 0x10 | 0x0f, "BLACK_PANEL (bit 27) | BRIGHTNESS (15)");
        assert_eq!(BLACK_PANEL.get(&bsi), 1);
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

    #[test]
    fn clock_frame_encodes_all_seven_fields_at_their_bus_bit_positions() {
        let dt = DateTime { year: 2026, month: 12, day: 19, hour: 6, minute: 35, hour_24: true };
        let payload = dt.encode().unwrap();
        // B0: bit 0 = 1 (24h), bits 1..7 = 26 (0x1a) -> 0x9a
        // B1: bit 3 = 0 (steady), bits 4..7 = 12 (0x0c) -> 0x0c
        // B2: bits 2..7 = 19 (0x13) -> 0x13
        // B3: bits 3..7 = 6 (0x06) -> 0x06
        // B4: bits 2..7 = 35 (0x23) -> 0x23
        assert_eq!(payload, [0x9a, 0x0c, 0x13, 0x06, 0x23, 0, 0, 0]);
        assert_eq!(TIME_FORMAT.get(&payload), 1);
        assert_eq!(CLOCK_YEAR.get(&payload), 26);
        assert_eq!(CLOCK_FLASHING.get(&payload), 0);
        assert_eq!(CLOCK_MONTH.get(&payload), 12);
        assert_eq!(CLOCK_DAY.get(&payload), 19);
        assert_eq!(CLOCK_HOUR.get(&payload), 6);
        assert_eq!(CLOCK_MINUTE.get(&payload), 35);

        let dt_12h = DateTime { hour_24: false, ..dt };
        let payload_12h = dt_12h.encode().unwrap();
        assert_eq!(payload_12h, [0x1a, 0x0c, 0x13, 0x06, 0x23, 0, 0, 0]);
        assert_eq!(TIME_FORMAT.get(&payload_12h), 0);

        let framed = bus_frame(CLOCK_FRAME, &payload);
        assert_eq!(&framed[..5], &[0x02, 0x01, 0x02, 0x76, 8]);
        assert_eq!(&framed[5..], &payload);
    }

    #[test]
    fn clock_requests_require_a_complete_set_calendar_date() {
        let leap = [0x98, 2, 29, 23, 59, 0, 0, 0];
        let minutes = DateTime::requested_minutes(&leap).unwrap();
        let mut flagged = leap;
        flagged[1] |= 0x10;
        assert_eq!(DateTime::requested_minutes(&flagged), Some(minutes));
        assert_eq!(DateTime::from_unix_seconds(minutes * 60, true).unwrap().encode(), Some(leap));
        for data in [
            &leap[..7],
            &[0x99, 2, 29, 23, 59, 0, 0, 0],
            &[0xff; 8],
            &[0x9a, 4, 1, 24, 0, 0, 0, 0],
            &[0; 9],
        ] {
            assert_eq!(DateTime::requested_minutes(data), None);
        }
    }

    #[test]
    fn clock_encodes_boundary_and_leap_dates() {
        for (dt, expected) in [
            (
                DateTime { year: 2000, month: 1, day: 1, hour: 0, minute: 0, hour_24: true },
                [0x80, 1, 1, 0, 0, 0, 0, 0],
            ),
            (
                DateTime { year: 2000, month: 2, day: 29, hour: 23, minute: 59, hour_24: true },
                [0x80, 2, 29, 23, 59, 0, 0, 0],
            ),
            (
                DateTime { year: 2024, month: 2, day: 29, hour: 12, minute: 30, hour_24: false },
                [24, 2, 29, 12, 30, 0, 0, 0],
            ),
            (
                DateTime { year: 2026, month: 12, day: 31, hour: 23, minute: 59, hour_24: true },
                [0x80 | 26, 12, 31, 23, 59, 0, 0, 0],
            ),
            (
                DateTime { year: 2027, month: 1, day: 1, hour: 0, minute: 0, hour_24: true },
                [0x80 | 27, 1, 1, 0, 0, 0, 0, 0],
            ),
            (
                DateTime { year: 2100, month: 2, day: 28, hour: 0, minute: 0, hour_24: true },
                [0x80 | 100, 2, 28, 0, 0, 0, 0, 0],
            ),
            (
                DateTime { year: 2125, month: 12, day: 31, hour: 23, minute: 59, hour_24: true },
                [0x80 | 125, 12, 31, 23, 59, 0, 0, 0],
            ),
        ] {
            assert_eq!(dt.encode(), Some(expected), "{dt:?}");
        }
    }

    #[test]
    fn clock_rejects_invalid_and_nonexistent_dates() {
        for invalid in [
            DateTime { year: 1999, month: 12, day: 31, hour: 23, minute: 59, hour_24: true },
            DateTime { year: 2126, month: 1, day: 1, hour: 0, minute: 0, hour_24: true },
            DateTime { year: 2026, month: 0, day: 1, hour: 0, minute: 0, hour_24: true },
            DateTime { year: 2026, month: 13, day: 1, hour: 0, minute: 0, hour_24: true },
            DateTime { year: 2026, month: 1, day: 0, hour: 0, minute: 0, hour_24: true },
            DateTime { year: 2026, month: 1, day: 32, hour: 0, minute: 0, hour_24: true },
            DateTime { year: 2026, month: 4, day: 31, hour: 0, minute: 0, hour_24: true },
            DateTime { year: 2026, month: 2, day: 29, hour: 0, minute: 0, hour_24: true },
            DateTime { year: 2100, month: 2, day: 29, hour: 0, minute: 0, hour_24: true },
            DateTime { year: 2026, month: 6, day: 15, hour: 24, minute: 0, hour_24: true },
            DateTime { year: 2026, month: 6, day: 15, hour: 0, minute: 60, hour_24: true },
        ] {
            assert!(!invalid.is_valid(), "{invalid:?}");
            assert_eq!(invalid.encode(), None, "{invalid:?}");
        }
    }

    #[test]
    fn clock_converts_utc_and_local_offsets_across_rollovers() {
        // 2026-12-31 23:30:00 UTC
        let nye_utc = UNIX_EPOCH + Duration::from_secs(1_798_759_800);
        assert_eq!(
            DateTime::from_utc(nye_utc, 0, true),
            Some(DateTime { year: 2026, month: 12, day: 31, hour: 23, minute: 30, hour_24: true })
        );
        // CET (+01:00) rolls into 2027-01-01 00:30
        assert_eq!(
            DateTime::from_utc(nye_utc, 3600, true),
            Some(DateTime { year: 2027, month: 1, day: 1, hour: 0, minute: 30, hour_24: true })
        );
        // EST (-05:00) is 2026-12-31 18:30
        assert_eq!(
            DateTime::from_utc(nye_utc, -5 * 3600, false),
            Some(DateTime { year: 2026, month: 12, day: 31, hour: 18, minute: 30, hour_24: false })
        );
        // 2000-02-29 00:00:00 (century leap day)
        assert_eq!(
            DateTime::from_unix_seconds(951_782_400, true),
            Some(DateTime { year: 2000, month: 2, day: 29, hour: 0, minute: 0, hour_24: true })
        );
        // Pre-2000 and post-2125 return None instead of encoding invalid years.
        assert_eq!(DateTime::from_unix_seconds(946_684_799, true), None); // 1999-12-31 23:59:59
        assert_eq!(DateTime::from_unix_seconds(946_684_800, true).unwrap().year, 2000);
        assert_eq!(DateTime::from_unix_seconds(4_922_899_200, true), None); // 2126-01-01 00:00:00
        // Extreme timestamps never overflow or panic.
        assert_eq!(DateTime::from_unix_seconds(i64::MIN, true), None);
        assert_eq!(DateTime::from_unix_seconds(i64::MAX, true), None);
        assert_eq!(DateTime::from_utc(UNIX_EPOCH - Duration::from_secs(1), 0, true), None);
    }

    #[test]
    fn parked_can_frames_are_byte_for_byte_identical_to_baseline() {
        let frames = Vehicle::default().frames();
        let expected: [(u16, [u8; 8]); 16] = [
            (0x036, [0x00, 0x00, 0x00, 0x0f, 0x01, 0x00, 0x00, 0x00]),
            (0x0f6, [0x08, 0x3b, 0x01, 0x86, 0xa0, 0x00, 0x78, 0x00]),
            (0x361, [0xb4, 0x6a, 0x04, 0x00, 0x0d, 0x80, 0x00, 0x00]),
            (0x260, [0x88, 0x04, 0x05, 0x88, 0x30, 0x04, 0x12, 0x00]),
            (0x236, [0x00; 8]),
            (0x0b6, [0x00; 8]),
            (0x128, [0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00]),
            (0x2e7, [0x01; 8]),
            (0x217, [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03]),
            (0x2d7, [0x01, 0xc8, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00]),
            (0x350, [0x01, 0x00, 0x00, 0x0c, 0x0c, 0x00, 0x00, 0x00]),
            (0x3d0, [0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]),
            (0x227, [0x00, 0x00, 0x01, 0x00, 0x10, 0x00, 0x00, 0x00]),
            (0x268, [0x00; 8]),
            (0x0e6, [0x00; 8]),
            (0x3f0, [0x00; 8]),
        ];
        let expected_wire: Vec<Vec<u8>> =
            expected.into_iter().map(|(id, payload)| bus_frame(id, &payload)).collect();
        assert_eq!(frames, expected_wire);
    }

    #[test]
    fn driving_frames_encode_signed_steering_tick_wrap_inverted_flags_and_obc_sentinels() {
        use driving::{
            FUEL_FRAME, OBC_INSTANT_FRAME, OBC_TRIP1_FRAME, OBC_TRIP2_FRAME, STEERING_FRAME,
            STT_TIMER_FRAME,
        };
        let mut car = Vehicle::default();
        let state = DrivingState {
            speed: 5_000, // 50.00 km/h
            gear: Gear::Drive(ForwardGear::Third),
            handbrake: false,
            odometer: 100_025,
            telemetry: DrivingTelemetry {
                rpm: 1_850,
                accel_pedal: 64,
                brake: true,
                steering_decideg: -1_234, // -123.4° (right / CW)
                wheel_ticks_rl: WHEEL_TICK_MODULUS - 1, // 32766
                wheel_ticks_rr: WHEEL_TICK_MODULUS, // wraps to 0
                fuel_level_pct: 70,
                instant_consumption_tenths: None, // < 30 km/h invalid sentinel
                range_km: 520,
                trip1: TripReading {
                    distance_km: 12,
                    avg_speed_kmh: Some(48),
                    avg_consumption_tenths: Some(61),
                },
                trip2: TripReading::default(),
                stt_secs: 3665, // 1h 01m 05s
                battery_voltage_dv: RUNNING_VOLTAGE_DV,
            },
        };
        car.apply_driving(state);
        let frames = car.frames();

        // 0x0B6: RPM (1850 * 8 = 14800 = 0x39D0), speed (5000 = 0x1388), accel 64, speed valid bit.
        let b6 = data(&frames, SPEED_FRAME);
        assert_eq!(&b6[0..2], &(1850u16 * 8).to_be_bytes());
        assert_eq!(&b6[2..4], &5000u16.to_be_bytes());
        assert_eq!(b6[6], 64);
        assert_eq!(b6[7] & 0x80, 0x80, "speed valid bit 56");

        // 0x0E6: inverted fault flags (0 = valid) and 15-bit wrap modulo 32767.
        let e6 = data(&frames, WHEEL_TICKS);
        assert_eq!(e6[1] & 0x80, 0, "RL fault flag 0 = valid");
        assert_eq!(u16::from_be_bytes([e6[1] & 0x7f, e6[2]]), 32_766);
        assert_eq!(e6[3] & 0x80, 0, "RR fault flag 0 = valid");
        assert_eq!(u16::from_be_bytes([e6[3] & 0x7f, e6[4]]), 0, "32767 wraps to 0");

        // 0x10B: signed i16 steering angle (-1234 = 0xFB2E) and valid bit 31.
        let steer = data(&frames, STEERING_FRAME);
        assert_eq!(i16::from_be_bytes([steer[0], steer[1]]), -1_234);
        assert_eq!(steer[3] & 0x01, 0x01, "steering valid bit");

        // Positive (left / CCW) steering encodes as positive i16.
        car.apply_driving(DrivingState {
            telemetry: DrivingTelemetry { steering_decideg: 450, ..state.telemetry },
            ..state
        });
        let steer_pos = data(&car.frames(), STEERING_FRAME);
        assert_eq!(i16::from_be_bytes([steer_pos[0], steer_pos[1]]), 450);

        // 0x128: gear nibble D3 -> 6 in high nibble of byte 1, handbrake cleared.
        let cl = data(&frames, CLUSTER);
        assert_eq!(cl[1] >> 4, 6);
        assert_eq!(PARKING_BRAKE.get(&cl), 0);

        // Manual gear M4 encodes nibble 13 (9 + 4) in 0x128.
        car.apply_driving(DrivingState { gear: Gear::Manual(ForwardGear::Fourth), ..state });
        assert_eq!(data(&car.frames(), CLUSTER)[1] >> 4, 13);

        // 0x3F0: RPM + brake switch (bit 38 = byte 4 bit 1 = 0x02).
        let eng = data(&frames, ENGINE);
        assert_eq!(&eng[0..2], &(1850u16 * 8).to_be_bytes());
        assert_eq!(eng[4] & 0x02, 0x02, "brake switch set");

        // 0x161: fuel level 70%.
        assert_eq!(data(&frames, FUEL_FRAME)[3], 70);

        // 0x221: inverted inhibit flags (0 = valid), 0xFFFF instant conso when None, range 520.
        let obc = data(&frames, OBC_INSTANT_FRAME);
        assert_eq!(obc[0] & 0xc0, 0, "conso & range inhibit flags 0 = valid");
        assert_eq!(u16::from_be_bytes([obc[1], obc[2]]), OBC_INVALID_U16);
        assert_eq!(u16::from_be_bytes([obc[3], obc[4]]), 520);
        assert_eq!(u16::from_be_bytes([obc[5], obc[6]]), OBC_INVALID_U16);

        // When >= 30 km/h instant consumption is present, 0x221 encodes tenths of L/100km.
        car.apply_driving(DrivingState {
            telemetry: DrivingTelemetry { instant_consumption_tenths: Some(58), ..state.telemetry },
            ..state
        });
        let obc_live = data(&car.frames(), OBC_INSTANT_FRAME);
        assert_eq!(u16::from_be_bytes([obc_live[1], obc_live[2]]), 58);

        // 0x2A1 Trip 1 valid values vs 0x261 Trip 2 invalid sentinels.
        let t1 = data(&frames, OBC_TRIP1_FRAME);
        assert_eq!(t1[0], 48);
        assert_eq!(u16::from_be_bytes([t1[1], t1[2]]), 12);
        assert_eq!(u16::from_be_bytes([t1[3], t1[4]]), 61);
        let t2 = data(&frames, OBC_TRIP2_FRAME);
        assert_eq!(t2[0], OBC_INVALID_U8);
        assert_eq!(u16::from_be_bytes([t2[1], t2[2]]), 0);
        assert_eq!(u16::from_be_bytes([t2[3], t2[4]]), OBC_INVALID_U16);

        // 0x3E1 STT timer 1:01:05 + DISPO_FCT_STT_HY = 1 (byte 3 bits 6..7).
        let stt = data(&frames, STT_TIMER_FRAME);
        assert_eq!(stt[0] >> 6, 1, "hours");
        assert_eq!(stt[0] & 0x3f, 1, "minutes");
        assert_eq!(stt[1] >> 2, 5, "seconds");
        assert_eq!(stt[3] >> 6, 1, "STT availability valid");

        // VUC 02 07 <u8> 12 V supply voltage frame.
        assert!(frames.contains(&vec![0x02, 0x07, RUNNING_VOLTAGE_DV]));

        // 0x1A9 Trip 1 (bit 6 = 0x02) & Trip 2 (bit 7 = 0x01) reset pulses.
        assert_eq!(trip_reset_levels(0x1a9, &[0x02, 0, 0, 0, 0, 0, 0, 0]), Some((true, false)));
        assert_eq!(trip_reset_levels(0x1a9, &[0x01, 0, 0, 0, 0, 0, 0, 0]), Some((false, true)));
        assert_eq!(trip_reset_levels(0x1a9, &[0x00; 7]), None);
        assert_eq!(trip_reset_levels(0x329, &[0x03, 0, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn driving_frames_timestamp_wheel_ticks_and_reverse_gear_for_dead_reckoning() {
        let ts: u32 = 0x4000_1234;
        assert_eq!(time_sync_frame(ts), vec![0x02, 0x0a, 0x34, 0x12, 0x00, 0x40]);
        assert!(Vehicle::default().driving_frames(ts).is_empty(), "untouched parked emits none");

        let mut car = Vehicle::default();
        car.apply_driving(DrivingState {
            speed: 1_500,
            gear: Gear::Reverse,
            handbrake: false,
            odometer: 100_005,
            telemetry: DrivingTelemetry {
                rpm: 1_450,
                accel_pedal: 30,
                brake: false,
                steering_decideg: 0,
                wheel_ticks_rl: 123,
                wheel_ticks_rr: 124,
                fuel_level_pct: 70,
                instant_consumption_tenths: None,
                range_km: 580,
                trip1: TripReading::default(),
                trip2: TripReading::default(),
                stt_secs: 0,
                battery_voltage_dv: RUNNING_VOLTAGE_DV,
            },
        });

        let ts_frames: Vec<Vec<u8>> =
            car.driving_frames(ts).into_iter().filter(|f| f.starts_with(&[0x02, 0x03])).collect();
        assert_eq!(ts_frames.len(), 2, "driving_frames uses 02 03 for 0x0F6 and 0x0E6");
        for f in &ts_frames {
            assert_eq!(&f[2..6], &ts.to_be_bytes(), "big-endian VUC ms timestamp");
            assert_eq!(f[8], 8, "8-byte CAN payload");
            assert_eq!(f.len(), 17);
        }
        let ids: Vec<u16> = ts_frames.iter().map(|f| u16::from_be_bytes([f[6], f[7]])).collect();
        assert_eq!(ids, vec![ID_ENGINE_STATUS, WHEEL_TICKS]);
        let f6 = &ts_frames[0][9..17];
        assert_eq!(f6[7] & 0x80, 0x80, "0x0F6 reverse-gear bit set inside 02 03 payload");
        let e6 = &ts_frames[1][9..17];
        assert_eq!(u16::from_be_bytes([e6[1] & 0x7f, e6[2]]), 123);
        assert_eq!(u16::from_be_bytes([e6[3] & 0x7f, e6[4]]), 124);

        // Once time-synced, frames_at(Some(ts)) keeps 0x0F6 timestamped and omits 0x0E6 so
        // non-driving vehicle updates never inject duplicate unchanged wheel ticks.
        let full = car.frames_at(Some(ts));
        let full_ts: Vec<&Vec<u8>> = full.iter().filter(|f| f.starts_with(&[0x02, 0x03])).collect();
        assert_eq!(full_ts.len(), 1, "only 0x0F6 is timestamped in frames_at");
        assert_eq!(u16::from_be_bytes([full_ts[0][6], full_ts[0][7]]), ID_ENGINE_STATUS);
        assert!(
            !full.iter().any(|f| {
                (f.starts_with(&[0x02, 0x01]) && f.get(2..4) == Some(&WHEEL_TICKS.to_be_bytes()))
                    || (f.starts_with(&[0x02, 0x03])
                        && f.get(6..8) == Some(&WHEEL_TICKS.to_be_bytes()))
            }),
            "frames_at(Some(_)) must never emit 0x0E6"
        );
    }
}
