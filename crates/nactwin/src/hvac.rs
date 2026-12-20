//! Dual-zone climate controller. Accept momentary commands on the VUC link and
//! confirm them together on the next dashboard tick. The saved panel state is
//! also the controller's last confirmed state.
use nac_vuc::can::climate::{Button, Climate, Input, Level, Profile};

/// Fold each edge into a pending panel immediately, even during long dashboard stalls.
#[derive(Default)]
pub(crate) struct Hvac {
    held: Input,
    confirmed: Climate,
    pending: Climate,
}

impl Hvac {
    pub(crate) fn new(confirmed: Climate) -> Self {
        Self { held: Input::Released, confirmed, pending: confirmed }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.confirmed);
    }

    pub(crate) fn update(&mut self, data: &[u8]) -> bool {
        let Some(input) = Input::decode(data) else {
            return false;
        };
        // A remaining button after an overlap is still held. Wait for a full release.
        if self.held == Input::Multiple && input != Input::Released {
            return false;
        }
        if input == self.held {
            return false;
        }
        self.held = input;
        if let Input::Pressed(button) = input {
            press(&mut self.pending, button);
            return true;
        }
        false
    }

    pub(crate) fn confirm(&mut self, awake: bool) -> Option<Climate> {
        if !awake {
            self.reset();
            return None;
        }
        if self.pending == self.confirmed {
            return None;
        }
        self.confirmed = self.pending;
        Some(self.confirmed)
    }
}

/// A manual fan adjustment starts from midrange when no measured AUTO speed is available.
fn press(panel: &mut Climate, button: Button) {
    use Button::*;
    match button {
        LeftUp | LeftDown => panel.left.step(button == LeftUp),
        RightUp | RightDown => {
            panel.mono = false;
            panel.right.step(button == RightUp);
        }
        Mono => panel.mono = !panel.mono,
        FanUp | FanDown => {
            panel.fan.get_or_insert(Level::MIDDLE).step(button == FanUp);
        }
        Screen => panel.vents.screen ^= true,
        Face => panel.vents.face ^= true,
        Feet => panel.vents.feet ^= true,
        Ac => panel.ac ^= true,
        Recirculate => panel.recirculate ^= true,
        Rear => panel.rear ^= true,
        Auto => {
            panel.fan = None;
            panel.vents = Default::default();
        }
        Soft => panel.profile = Profile::Soft,
        Normal => panel.profile = Profile::Normal,
        Fast => panel.profile = Profile::Fast,
    }
    if panel.mono && matches!(button, Mono | LeftUp | LeftDown) {
        panel.right = panel.left;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const IDLE: [u8; 8] = [0, 0, 0x1e, 0x78, 0, 0, 0, 0];
    const MONO: [u8; 8] = [0, 0x10, 0x1e, 0x78, 0, 0, 0, 0];

    #[test]
    fn held_mono_counts_once_even_after_a_truncated_frame() {
        let mut hvac = Hvac::default();
        assert!(hvac.update(&MONO));
        assert!(!hvac.update(&IDLE[..7]));
        assert!(!hvac.update(&MONO));
        let changed = hvac.confirm(true).unwrap();
        assert!(changed.mono);
        assert_eq!(hvac.confirm(true), None);
    }

    #[test]
    fn two_toggles_before_the_dashboard_tick_need_no_save() {
        let mut hvac = Hvac::default();
        for msg in [MONO, IDLE, MONO, IDLE] {
            hvac.update(&msg);
        }
        assert_eq!(hvac.confirm(true), None);
    }

    #[test]
    fn sleeping_car_discards_buttons() {
        let mut hvac = Hvac::default();
        hvac.update(&MONO);
        assert_eq!(hvac.confirm(false), None);
        assert_eq!(hvac.confirm(true), None);
        assert!(hvac.update(&MONO));
        assert!(hvac.confirm(true).unwrap().mono);
    }

    #[test]
    fn an_overlap_does_not_repeat_a_held_button() {
        let mut hvac = Hvac::default();
        assert!(hvac.update(&MONO));
        assert!(!hvac.update(&[0xc0, 0, 0x1e, 0x78, 0, 0, 0, 0]));
        assert!(!hvac.update(&MONO));
        assert!(hvac.confirm(true).unwrap().mono);
    }

    #[test]
    fn releasing_one_of_two_buttons_is_not_a_new_press() {
        let mut hvac = Hvac::default();
        assert!(!hvac.update(&[0, 0x18, 0x1e, 0x78, 0, 0, 0, 0]));
        assert!(!hvac.update(&MONO));
        assert_eq!(hvac.confirm(true), None);
        hvac.update(&IDLE);
        assert!(hvac.update(&MONO));
    }

    #[test]
    fn long_burst_preserves_the_restored_panel() {
        let previous = Climate { rear: false, ..Default::default() };
        let mut hvac = Hvac::new(previous);
        for _ in 0..33 {
            hvac.update(&MONO);
            hvac.update(&IDLE);
        }
        assert_eq!(hvac.confirm(true), Some(Climate { mono: true, ..previous }));
    }

    #[test]
    fn passenger_adjustment_unlinks_the_zones() {
        let mut panel = Climate::default();
        press(&mut panel, Button::Mono);
        press(&mut panel, Button::LeftUp);
        assert_eq!(panel.left, panel.right);
        press(&mut panel, Button::RightDown);
        assert!(!panel.mono);
        assert_ne!(panel.left, panel.right);
    }

    #[test]
    fn auto_restores_both_fan_and_vents() {
        let mut panel = Climate::default();
        press(&mut panel, Button::FanDown);
        press(&mut panel, Button::Feet);
        assert!(panel.fan.is_some() && panel.vents.feet);
        press(&mut panel, Button::Auto);
        assert_eq!(panel, Climate::default());
    }

    #[test]
    fn options_cycle_fast_soft_normal() {
        let mut hvac = Hvac::default();
        for (second, third, profile) in
            [(0, 0x9e, Profile::Fast), (2, 0x1e, Profile::Soft), (1, 0x1e, Profile::Normal)]
        {
            assert!(hvac.update(&[0, second, third, 0x78, 0, 0, 0, 0]));
            hvac.update(&IDLE);
            let panel = hvac.confirm(true).unwrap();
            assert_eq!(panel.profile, profile);
        }
    }
}
