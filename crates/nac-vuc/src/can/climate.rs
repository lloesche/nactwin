//! Dual-zone climate on the comfort bus. The sensor framework defines the offsets.
//! ClimateApplication defines the levels, verified against the panel and Options.
use super::{Signal, frame};

/// Front-panel button levels. The fitted panel uses increments, not absolute sliders.
pub const COMMAND: u16 = 0x364;
pub(super) const FRONT: u16 = 0x350;
pub(super) const REAR: u16 = 0x3d0;

/// The first 19 bits of the command frame, excluding AQS and maximum A/C.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    LeftUp,
    LeftDown,
    RightUp,
    RightDown,
    FanUp,
    FanDown,
    Feet,
    Face,
    Screen,
    Recirculate,
    Mono,
    Ac,
    Auto,
    Soft,
    Normal,
    Fast,
    Rear,
}

/// Button levels on the panel, including ambiguous overlaps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Input {
    #[default]
    Released,
    Pressed(Button),
    Multiple,
}
impl Input {
    /// Ignore malformed requests. Unrelated signals can have nonzero idle codes.
    pub fn decode(data: &[u8]) -> Option<Self> {
        use Button::*;
        let bytes = data.try_into().ok()?;
        let buttons = [
            (0, LeftUp),
            (1, LeftDown),
            (2, RightUp),
            (3, RightDown),
            (4, FanUp),
            (5, FanDown),
            (6, Feet),
            (7, Face),
            (8, Screen),
            (9, Recirculate),
            (11, Mono),
            (12, Ac),
            (13, Auto),
            (14, Soft),
            (15, Normal),
            (16, Fast),
            (18, Rear),
        ];
        let mut input = Self::Released;
        for (bit, button) in buttons {
            if Signal::new(bit, 1).get(bytes) != 0 {
                if input != Self::Released {
                    return Some(Self::Multiple);
                }
                input = Self::Pressed(button);
            }
        }
        Some(input)
    }
}

/// A control position between zero and MAX inclusive.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(try_from = "u8"))]
pub struct Level<const MAX: u8>(u8);
impl<const MAX: u8> TryFrom<u8> for Level<MAX> {
    type Error = &'static str;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        if v <= MAX { Ok(Self(v)) } else { Err("climate level out of range") }
    }
}

impl<const MAX: u8> Level<MAX> {
    /// Neutral position when changing from automatic to manual control.
    pub const MIDDLE: Self = Self(MAX / 2);

    /// Move one detent, stopping at either end.
    pub fn step(&mut self, up: bool) {
        if up {
            self.0 = self.0.saturating_add(1).min(MAX);
        } else {
            self.0 = self.0.saturating_sub(1);
        }
    }
}

/// AUTO fan profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Profile {
    Soft,
    Normal,
    Fast,
}

/// Front vent combinations. All three off selects automatic distribution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
pub struct Vents {
    pub screen: bool,
    pub face: bool,
    pub feet: bool,
}

impl Vents {
    // One bit per physical outlet, ordered screen, face, feet. The sensor
    // framework numbers AUTO as 0 and reserves 1 for automatic visibility.
    const CODES: [u8; 8] = [0, 2, 3, 5, 4, 6, 7, 8];

    fn code(self) -> u64 {
        let mask = (usize::from(self.screen) << 2)
            | (usize::from(self.face) << 1)
            | usize::from(self.feet);
        Self::CODES[mask].into()
    }

    fn from_code(code: u8) -> Option<Self> {
        let mask = Self::CODES.iter().position(|&v| v == code)?;
        Some(Self { screen: mask & 4 != 0, face: mask & 2 != 0, feet: mask & 1 != 0 })
    }
}

/// Positions on the fitted panel. Temperature 0 is Lo, 1..20 are the numeric
/// choices, 21 is Hi (22 on the wire). The recorded car starts at 21.5 both sides.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct Climate {
    pub left: Level<21>,
    pub right: Level<21>,
    /// None selects automatic fan speed. Manual 0 is off.
    pub fan: Option<Level<8>>,
    pub vents: Vents,
    pub profile: Profile,
    pub mono: bool,
    pub ac: bool,
    pub recirculate: bool,
    pub rear: bool,
}

impl Default for Climate {
    fn default() -> Self {
        Self {
            left: Level(12),
            right: Level(12),
            fan: None,
            vents: Vents::default(),
            profile: Profile::Normal,
            mono: false,
            ac: true,
            recirculate: false,
            rear: true,
        }
    }
}

const AC: Signal = Signal::new(4, 2);
const PROFILE: Signal = Signal::new(6, 2);
const MONO: Signal = Signal::new(25, 1);
const LEFT: Signal = Signal::new(27, 5);
const RIGHT: Signal = Signal::new(35, 5);
const INTAKE: Signal = Signal::new(41, 3);
const FAN: Signal = Signal::new(44, 4);
const DRIVER: Signal = Signal::new(48, 4);
const PASSENGER: Signal = Signal::new(52, 4);
const REAR_ACTIVE: Signal = Signal::new(30, 2);

// ClimateApplication uses automatic comfort and forced closed for the intake.
// The rear tile changes to OFF only on code 2. Zero leaves its previous state.
const AC_COMFORT: u8 = 0;
const AC_OFF: u8 = 2;
const INTAKE_AUTO: u8 = 0;
const INTAKE_CLOSED: u8 = 3;
const REAR_ON: u64 = 1;
const REAR_OFF: u64 = 2;

impl Climate {
    /// MONO links both setpoints, including when restoring saved controls.
    pub fn valid_zones(self) -> bool {
        !self.mono || self.left == self.right
    }

    pub(crate) fn front(self) -> [u8; 8] {
        let temp = |Level(v)| if v == 21 { 22 } else { u64::from(v) };
        frame(&[
            (AC, u64::from(if self.ac { AC_COMFORT } else { AC_OFF })),
            (PROFILE, self.profile as u64),
            (MONO, self.mono.into()),
            (LEFT, temp(self.left)),
            (RIGHT, temp(self.right)),
            (INTAKE, u64::from(if self.recirculate { INTAKE_CLOSED } else { INTAKE_AUTO })),
            (FAN, self.fan.map_or(0, |v| u64::from(v.0) + 1)),
            (DRIVER, self.vents.code()),
            (PASSENGER, self.vents.code()),
        ])
    }

    pub(super) fn rear_frame(self) -> [u8; 8] {
        frame(&[(REAR_ACTIVE, if self.rear { REAR_ON } else { REAR_OFF })])
    }

    pub(crate) fn from_front(data: [u8; 8], rear: bool) -> Option<Self> {
        let get = |s: Signal| s.get(&data) as u8;
        let temp = |v| Level::try_from(if v == 22 { 21 } else { v }).ok();
        let climate = Self {
            left: temp(get(LEFT))?,
            right: temp(get(RIGHT))?,
            fan: get(FAN).checked_sub(1).map(Level::try_from).transpose().ok()?,
            vents: Vents::from_code(get(DRIVER))?,
            profile: *[Profile::Soft, Profile::Normal, Profile::Fast].get(get(PROFILE) as usize)?,
            mono: get(MONO) != 0,
            ac: get(AC) == AC_COMFORT,
            recirculate: get(INTAKE) == INTAKE_CLOSED,
            rear,
        };
        (climate.valid_zones() && climate.front() == data).then_some(climate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_zones_start_at_21_5_in_normal_auto() {
        let panel = Climate::default();
        assert_eq!(panel.front(), [1, 0, 0, 12, 12, 0, 0, 0]);
        assert_eq!(panel.rear_frame(), [0, 0, 0, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn all_outlets_match_the_sensor_codes() {
        for (byte, screen, face, feet) in [
            (0, false, false, false),
            (0x22, false, false, true),
            (0x33, false, true, false),
            (0x44, true, false, false),
            (0x55, false, true, true),
            (0x66, true, false, true),
            (0x77, true, true, false),
            (0x88, true, true, true),
        ] {
            let panel = Climate { vents: Vents { screen, face, feet }, ..Default::default() };
            let data = [1, 0, 0, 12, 12, 0, byte, 0];
            assert_eq!(panel.front(), data);
            assert_eq!(Climate::from_front(data, true), Some(panel));
        }
    }

    #[test]
    fn manual_airflow_matches_the_panel() {
        let data = [9, 0, 0, 13, 11, 0x36, 0x88, 0];
        let panel = Climate::from_front(data, false).unwrap();
        assert_eq!(panel.fan, Some(Level(5)));
        assert!(panel.recirculate && !panel.ac);
        assert!(panel.vents.screen && panel.vents.face && panel.vents.feet);
        assert_eq!(panel.rear_frame(), [0, 0, 0, 2, 0, 0, 0, 0]);
        assert_eq!(panel.front(), data);
    }

    #[test]
    fn hi_skips_the_reserved_temperature_code() {
        for value in [21, 23, 31] {
            assert!(Climate::from_front([1, 0, 0, value, 12, 0, 0, 0], true).is_none());
        }
        let mut panel = Climate { left: Level(20), ..Default::default() };
        panel.left.step(true);
        assert_eq!(panel.front()[3], 22);
        panel.left.step(true);
        assert_eq!(panel.front()[3], 22);
    }

    #[test]
    fn the_host_message_rejects_reserved_airflow_and_profile_values() {
        for (byte, value) in [(0, 3), (5, 10), (6, 0x11), (6, 0x42), (7, 1)] {
            let mut data = Climate::default().front();
            data[byte] = value;
            assert!(Climate::from_front(data, true).is_none());
        }
    }
}
