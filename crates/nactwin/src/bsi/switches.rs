//! Momentary inputs and remembered settings for the driving aids.

use std::collections::HashSet;

use nac_vuc::can::{DriveButton, DrivingAids, VehicleSettings, trip_reset_levels};
use nac_vuc::protocol::HostMessage;

use super::{Bsi, Trip};

/// A pulse can end before the next UI tick. Retain the parity of rising edges
/// per toggle button, bounded by the number of switches even when the UI stalls.
/// Momentary trip-reset commands latch once per press without cancelling on repeats.
#[derive(Default)]
pub(crate) struct ButtonInput {
    held: HashSet<DriveButton>,
    pending: HashSet<DriveButton>,
    trip_reset_held: [bool; 2],
    trip_reset_pending: [bool; 2],
}

impl ButtonInput {
    /// Returns true on a new press, including a toggle press that cancels a pending one.
    pub(crate) fn update(&mut self, id: u16, data: &[u8]) -> bool {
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

    pub(crate) fn take(&mut self) -> (HashSet<DriveButton>, Vec<Trip>) {
        let toggles = std::mem::take(&mut self.pending);
        let resets = std::mem::take(&mut self.trip_reset_pending);
        let mut trips = Vec::new();
        if resets[0] {
            trips.push(Trip::One);
        }
        if resets[1] {
            trips.push(Trip::Two);
        }
        (toggles, trips)
    }
}

impl Bsi {
    pub(crate) fn restore_switches(&mut self, aids: DrivingAids, settings: VehicleSettings) {
        self.can.settings = settings;
        self.can.aids = aids;
    }

    pub(crate) fn settings_message(&self) -> HostMessage {
        HostMessage::Settings(self.can.settings)
    }

    pub(crate) fn aid_message(&self) -> HostMessage {
        HostMessage::Aids(self.can.aids)
    }

    /// Confirm the new states on the awake bus, leaving Stop & Start out of persisted settings.
    pub(crate) fn apply_switches(
        &mut self,
        presses: HashSet<DriveButton>,
        settings: Option<VehicleSettings>,
    ) -> bool {
        if (presses.is_empty() && settings.is_none()) || !self.can.life_phase.is_awake() {
            return false;
        }
        let previous = self.can;
        if let Some(settings) = settings {
            self.can.settings = settings;
        }
        for button in presses {
            self.can.aids.toggle(button);
        }
        previous != self.can
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_repeated_settings_request_does_not_trigger_a_second_save() {
        let mut bsi = Bsi::default();
        bsi.set_ignition(true);
        let settings = VehicleSettings { rear_wiper: false, ..Default::default() };
        assert!(bsi.apply_switches(HashSet::new(), Some(settings)));
        assert!(!bsi.apply_switches(HashSet::new(), Some(settings)));
        assert_eq!(bsi.settings_message(), HostMessage::Settings(settings));
    }

    #[test]
    fn held_buttons_survive_unrelated_frames_until_their_own_release() {
        let mut input = ButtonInput::default();
        let press = [0, 0, 0, 0x08, 0, 0, 0x60, 0];
        assert!(input.update(0x1a9, &press));
        assert!(!input.update(0x329, &[0; 8]));
        assert!(!input.update(0x1a9, &[0; 7]));
        assert!(!input.update(0x1a9, &press));
        assert!(!input.update(0x1a9, &[0; 8]));
        assert_eq!(input.take(), (HashSet::from([DriveButton::HighBeam]), Vec::new()));
        assert!(input.update(0x1a9, &press));
    }

    #[test]
    fn two_presses_between_ticks_cancel_each_other() {
        let mut input = ButtonInput::default();
        for _ in 0..2 {
            input.update(0x329, &[0x10, 0, 0, 0, 0, 0, 0, 0]);
            input.update(0x329, &[0; 8]);
        }
        assert!(input.take().0.is_empty());
    }

    #[test]
    fn can_1a9_bits_6_and_7_latch_trip_resets_without_cancelling() {
        let mut input = ButtonInput::default();
        for _ in 0..2 {
            assert!(input.update(0x1a9, &[0x02, 0, 0, 0, 0, 0, 0, 0]));
            assert!(!input.update(0x1a9, &[0x02, 0, 0, 0, 0, 0, 0, 0]));
            assert!(!input.update(0x1a9, &[0; 8]));
        }
        assert!(input.update(0x1a9, &[0x01, 0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(input.take(), (HashSet::new(), vec![Trip::One, Trip::Two]));
    }

    #[test]
    fn only_stop_start_resets_when_the_ignition_returns() {
        let mut bsi = Bsi::default();
        let now = Instant::now();
        bsi.switch_ignition(true, now);
        let switches = HashSet::from([DriveButton::StopStart, DriveButton::LaneKeeping]);
        assert!(bsi.apply_switches(switches, None));
        let aids = bsi.can.aids;
        assert!(aids.lane_keeping);
        assert!(!aids.stop_start);
        bsi.switch_ignition(false, now);
        let next = bsi.switch_ignition(true, now);
        let reset = HostMessage::Aids(DrivingAids { stop_start: true, ..aids });
        assert_eq!(bsi.aid_message(), reset);
        assert!(next.messages.contains(&reset));
    }
}
