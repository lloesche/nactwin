//! Driving aid button levels from the head unit and the corresponding indicator lamps.
//! The sensor framework supplies the MSB-first fields. The Drive application pairs
//! commands with indicators. Touchscreen tests establish each lamp's polarity.

use std::collections::HashSet;

use super::{CLUSTER_COMMAND, Signal, frame, trip_reset_levels};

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

/// Per-aid fault indicator flags for the 2-bit CAN lamp fields (`0x227` / `0x268`).
///
/// High-beam assist uses a 1-bit lamp on CAN and has no separate fault encoding; the remaining
/// five aids use 2-bit lamp fields where value `2` (`0b10`) reports a fault/blinking state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AidFaults {
    pub lane_keeping: bool,
    pub parking: bool,
    pub blind_spot: bool,
    pub traction: bool,
    pub stop_start: bool,
}

impl AidFaults {
    /// Sets or clears the fault flag for `button` (no-op for [`DriveButton::HighBeam`], which has
    /// a 1-bit lamp on CAN).
    pub fn set(&mut self, button: DriveButton, fault: bool) {
        match button {
            DriveButton::HighBeam => {}
            DriveButton::LaneKeeping => self.lane_keeping = fault,
            DriveButton::Parking => self.parking = fault,
            DriveButton::BlindSpot => self.blind_spot = fault,
            DriveButton::Traction => self.traction = fault,
            DriveButton::StopStart => self.stop_start = fault,
        }
    }
}

/// Decodes rising edges of momentary driving-aid buttons and trip-computer resets from head-unit
/// CAN transmissions (`0x1a9`, `0x329`).
///
/// A button pulse can end before the next tick; this retains the parity of rising edges per toggle
/// button, bounded by the number of switches even when the caller stalls. Momentary trip-reset
/// commands latch once per press without cancelling on repeats.
#[derive(Debug, Default)]
pub struct ButtonInput {
    held: HashSet<DriveButton>,
    pending: HashSet<DriveButton>,
    trip_reset_held: [bool; 2],
    trip_reset_pending: [bool; 2],
}

impl ButtonInput {
    /// Updates edge state from a transmitted CAN frame. Returns `true` on a new press, including a
    /// toggle press that cancels a pending one.
    pub fn update(&mut self, id: u16, data: &[u8]) -> bool {
        let mut changed = false;
        for (button, down) in DriveButton::levels(id, data) {
            if !down {
                self.held.remove(&button);
            } else if self.held.insert(button) {
                if !self.pending.insert(button) {
                    self.pending.remove(&button);
                }
                changed = true;
            }
        }
        if let Some((t1, t2)) = trip_reset_levels(id, data) {
            for (idx, down) in [t1, t2].into_iter().enumerate() {
                if down && !self.trip_reset_held[idx] {
                    self.trip_reset_pending[idx] = true;
                    changed = true;
                }
                self.trip_reset_held[idx] = down;
            }
        }
        changed
    }

    /// Takes pending driving-aid toggle presses and `[trip1, trip2]` reset latches.
    pub fn take(&mut self) -> (HashSet<DriveButton>, [bool; 2]) {
        let toggles = std::mem::take(&mut self.pending);
        let resets = std::mem::take(&mut self.trip_reset_pending);
        (toggles, resets)
    }
}

/// Encodes a 2-bit indicator field: `2` on fault, otherwise `u64::from(lit)`.
const fn two_bit_lamp(lit: bool, fault: bool) -> u64 {
    if fault { 2 } else { lit as u64 }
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

    pub(super) fn lamps(self, faults: AidFaults) -> [u8; 8] {
        frame(&[
            (PARKING_OFF, two_bit_lamp(!self.parking, faults.parking)),
            (BLIND_SPOT, two_bit_lamp(self.blind_spot, faults.blind_spot)),
            (HIGH_BEAM, u64::from(self.high_beam)),
            (STOP_START_OFF, two_bit_lamp(!self.stop_start, faults.stop_start)),
            (LANE_KEEPING_OFF, two_bit_lamp(!self.lane_keeping, faults.lane_keeping)),
        ])
    }

    pub(super) fn traction_lamp(self, faults: AidFaults) -> [u8; 8] {
        frame(&[(TRACTION_OFF, two_bit_lamp(!self.traction, faults.traction))])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_blind_spot_and_lane_off_lamps_are_lit_at_ignition() {
        let aids = DrivingAids::default();
        assert_eq!(aids.lamps(AidFaults::default()), [0, 0, 1, 0, 0x10, 0, 0, 0]);
        assert_eq!(aids.traction_lamp(AidFaults::default()), [0; 8]);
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
        assert_eq!(aids.lamps(AidFaults::default()), [0x40, 0, 0, 0x14, 0, 0, 0, 0]);
        assert_eq!(aids.traction_lamp(AidFaults::default()), [0, 0, 0, 0, 0, 2, 0, 0]);
    }

    #[test]
    fn aid_faults_encode_value_two_in_each_two_bit_lamp() {
        let aids = DrivingAids::default();
        let faults = AidFaults {
            lane_keeping: true,
            parking: true,
            blind_spot: true,
            traction: true,
            stop_start: true,
        };
        let lamps = aids.lamps(faults);
        assert_eq!(PARKING_OFF.get(&lamps), 2);
        assert_eq!(BLIND_SPOT.get(&lamps), 2);
        assert_eq!(STOP_START_OFF.get(&lamps), 2);
        assert_eq!(LANE_KEEPING_OFF.get(&lamps), 2);
        let traction = aids.traction_lamp(faults);
        assert_eq!(TRACTION_OFF.get(&traction), 2);
    }

    #[test]
    fn button_input_tracks_rising_edges_parity_and_trip_resets() {
        let mut input = ButtonInput::default();
        let press = [0, 0, 0, 0x08, 0, 0, 0x60, 0];
        assert!(input.update(0x1a9, &press));
        assert!(!input.update(0x1a9, &press));
        assert!(!input.update(0x1a9, &[0; 8]));
        assert_eq!(input.take(), (HashSet::from([DriveButton::HighBeam]), [false, false]));

        for _ in 0..2 {
            input.update(0x329, &[0x10, 0, 0, 0, 0, 0, 0, 0]);
            input.update(0x329, &[0; 8]);
        }
        assert!(input.take().0.is_empty());

        assert!(input.update(0x1a9, &[0x02, 0, 0, 0, 0, 0, 0, 0]));
        assert!(input.update(0x1a9, &[0x01, 0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(input.take(), (HashSet::new(), [true, true]));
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
