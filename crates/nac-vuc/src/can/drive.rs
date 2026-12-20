//! Driving aid button levels from the head unit and the corresponding indicator lamps.
//! The sensor framework supplies the MSB-first fields. The Drive application pairs
//! commands with indicators. Touchscreen tests establish each lamp's polarity.

use super::{CLUSTER_COMMAND, Signal, frame};

pub(super) const AID_LAMPS: u16 = 0x227;
pub(super) const TRACTION_LAMP: u16 = 0x268;
pub(super) const ASSISTANCE_COMMAND: u16 = 0x329;

// Indicator fields, in MSB-first order. Some lamps announce deactivation.
const PARKING_OFF: Signal = Signal::new(0, 2);
const BLIND_SPOT: Signal = Signal::new(22, 2);
const HIGH_BEAM: Signal = Signal::new(27, 1);
const STOP_START_OFF: Signal = Signal::new(28, 2);
const LANE_KEEPING_OFF: Signal = Signal::new(34, 2);
const TRACTION_OFF: Signal = Signal::new(45, 2);

/// Momentary buttons share two frames with unrelated commands such as cluster theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DriveButton {
    HighBeam,
    LaneKeeping,
    StopStart,
    Parking,
    BlindSpot,
    Traction,
}

impl DriveButton {
    /// Each frame updates only its own buttons. A short frame is not a release.
    pub fn levels(id: u16, data: &[u8]) -> impl Iterator<Item = (Self, bool)> {
        use DriveButton::*;
        let signals: &[(Self, u32)] = match id {
            CLUSTER_COMMAND => &[(HighBeam, 28), (StopStart, 48), (Parking, 29), (BlindSpot, 26)],
            ASSISTANCE_COMMAND => &[(LaneKeeping, 3), (Traction, 31)],
            _ => &[],
        };
        let bytes: Option<&[u8; 8]> = data.try_into().ok();
        bytes.into_iter().flat_map(move |bytes| {
            signals.iter().map(move |&(button, bit)| (button, Signal::new(bit, 1).get(bytes) != 0))
        })
    }
}

/// The driving aids at ignition. Defaults match the recorded
/// car at ignition, before the driver touches the switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct DrivingAids {
    pub high_beam: bool,
    pub lane_keeping: bool,
    pub parking: bool,
    pub blind_spot: bool,
    pub traction: bool,
    /// Ignition-local. The car always starts with this enabled.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub stop_start: bool,
}

impl Default for DrivingAids {
    fn default() -> Self {
        Self {
            high_beam: false,
            lane_keeping: false,
            parking: true,
            blind_spot: true,
            traction: true,
            stop_start: true,
        }
    }
}

impl DrivingAids {
    /// Apply one rising edge from the head unit.
    pub fn toggle(&mut self, button: DriveButton) {
        let switch = match button {
            DriveButton::HighBeam => &mut self.high_beam,
            DriveButton::LaneKeeping => &mut self.lane_keeping,
            DriveButton::StopStart => &mut self.stop_start,
            DriveButton::Parking => &mut self.parking,
            DriveButton::BlindSpot => &mut self.blind_spot,
            DriveButton::Traction => &mut self.traction,
        };
        *switch = !*switch;
    }

    pub(super) fn lamps(self) -> [u8; 8] {
        frame(&[
            (PARKING_OFF, u64::from(!self.parking)),
            (BLIND_SPOT, u64::from(self.blind_spot)),
            (HIGH_BEAM, u64::from(self.high_beam)),
            (STOP_START_OFF, u64::from(!self.stop_start)),
            (LANE_KEEPING_OFF, u64::from(!self.lane_keeping)),
        ])
    }

    pub(super) fn traction_lamp(self) -> [u8; 8] {
        frame(&[(TRACTION_OFF, u64::from(!self.traction))])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_blind_spot_and_lane_off_lamps_are_lit_at_ignition() {
        let aids = DrivingAids::default();
        assert_eq!(aids.lamps(), [0, 0, 1, 0, 0x10, 0, 0, 0]);
        assert_eq!(aids.traction_lamp(), [0; 8]);
    }

    #[test]
    fn reversing_every_switch_sets_only_the_other_lamps() {
        let aids = DrivingAids {
            high_beam: true,
            lane_keeping: true,
            parking: false,
            blind_spot: false,
            traction: false,
            stop_start: false,
        };
        assert_eq!(aids.lamps(), [0x40, 0, 0, 0x14, 0, 0, 0, 0]);
        assert_eq!(aids.traction_lamp(), [0, 0, 0, 0, 0, 2, 0, 0]);
    }

    #[test]
    fn command_bits_select_only_the_matching_button() {
        use DriveButton::*;
        for (id, index, mask, expected) in [
            (0x1a9, 3, 0x08, HighBeam),
            (0x1a9, 3, 0x04, Parking),
            (0x1a9, 3, 0x20, BlindSpot),
            (0x1a9, 6, 0x80, StopStart),
            (0x329, 0, 0x10, LaneKeeping),
            (0x329, 3, 0x01, Traction),
        ] {
            let mut data = [0; 8];
            data[index] = mask;
            let down: Vec<_> = DriveButton::levels(id, &data).filter(|(_, down)| *down).collect();
            assert_eq!(down, [(expected, true)]);
        }
    }

    #[test]
    fn cluster_theme_change_presses_no_driving_aid() {
        let data = [0, 0, 0, 0, 0, 0, 0x60, 0];
        let levels: Vec<_> = DriveButton::levels(0x1a9, &data).map(|(_, down)| down).collect();
        assert_eq!(levels, [false; 4]);
    }
}
