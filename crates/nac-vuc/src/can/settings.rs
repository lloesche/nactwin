//! Vehicle setting rows. The unit chooses the order and labels from its calibration.
//! Offsets come from the sensor framework, paired by the Drive application's
//! item mappings and verified by toggling each row. Defaults follow the recorded car.
//! The BSI advertises which rows are fitted and confirms their current values.

use super::Signal;

pub(super) const EQUIPMENT: u16 = 0x361;
pub const SETTINGS_REQUEST: u16 = 0x15b;
const MENU_AVAILABLE: Signal = Signal::new(0, 1);
const SETTINGS_AVAILABLE: Signal = Signal::new(13, 1);

/// One car's remembered settings, independent of the unit's display language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct VehicleSettings {
    pub cornering_lights: bool,
    pub driver_only_unlock: bool,
    pub hands_free_tailgate: bool,
    pub powered_tailgate: bool,
    pub hands_free_lock: bool,
    pub rear_wiper: bool,
    pub mirror_dip: bool,
    pub follow_me_home: bool,
    pub welcome_lights: bool,
    pub ambient_lights: bool,
    pub attention_alert: bool,
    pub speed_advisor: bool,
}

impl Default for VehicleSettings {
    fn default() -> Self {
        Self {
            cornering_lights: true,
            driver_only_unlock: false,
            hands_free_tailgate: false,
            powered_tailgate: true,
            hands_free_lock: false,
            rear_wiper: true,
            mirror_dip: true,
            follow_me_home: true,
            welcome_lights: true,
            ambient_lights: true,
            attention_alert: true,
            speed_advisor: true,
        }
    }
}

struct Row<'a> {
    fitted: Signal,
    current: Signal,
    requested: Signal,
    enabled: &'a mut bool,
}

impl<'a> Row<'a> {
    fn new(fitted: u32, current: u32, requested: u32, enabled: &'a mut bool) -> Self {
        Self {
            fitted: Signal::new(fitted, 1),
            current: Signal::new(current, 1),
            requested: Signal::new(requested, 1),
            enabled,
        }
    }
}

impl VehicleSettings {
    /// MSB-first offsets in 0x361, 0x260 and 0x15b respectively.
    /// The two directions have different layouts in the last two bytes.
    fn rows(&mut self) -> [Row<'_>; 12] {
        [
            Row::new(3, 21, 21, &mut self.cornering_lights),
            Row::new(14, 17, 17, &mut self.driver_only_unlock),
            Row::new(37, 55, 53, &mut self.hands_free_tailgate),
            Row::new(12, 35, 35, &mut self.powered_tailgate),
            Row::new(39, 50, 54, &mut self.hands_free_lock),
            Row::new(9, 34, 34, &mut self.rear_wiper),
            Row::new(21, 45, 45, &mut self.mirror_dip),
            Row::new(10, 24, 24, &mut self.follow_me_home),
            Row::new(2, 28, 28, &mut self.welcome_lights),
            Row::new(5, 23, 23, &mut self.ambient_lights),
            Row::new(40, 51, 55, &mut self.attention_alert),
            Row::new(36, 54, 52, &mut self.speed_advisor),
        ]
    }

    pub(super) fn equipment(mut self) -> [u8; 8] {
        let mut frame = [0; 8];
        MENU_AVAILABLE.set(&mut frame, 1);
        for row in self.rows() {
            row.fitted.set(&mut frame, 1);
        }
        frame
    }

    pub(crate) fn snapshot(mut self) -> [u8; 8] {
        let mut frame = [0; 8];
        SETTINGS_AVAILABLE.set(&mut frame, 1);
        for row in self.rows() {
            row.current.set(&mut frame, u64::from(*row.enabled));
        }
        frame
    }

    pub(crate) fn from_snapshot(frame: [u8; 8]) -> Option<Self> {
        let mut settings = Self::default();
        for row in settings.rows() {
            *row.enabled = row.current.get(&frame) != 0;
        }
        (settings.snapshot() == frame).then_some(settings)
    }

    /// The unit sends 0x15b during startup even when no vehicle settings are valid.
    pub fn requested(data: &[u8]) -> Option<Self> {
        let frame = data.try_into().ok()?;
        if SETTINGS_AVAILABLE.get(frame) == 0 {
            return None;
        }
        let mut settings = Self::default();
        for row in settings.rows() {
            *row.enabled = row.requested.get(frame) != 0;
        }
        Some(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_advertises_the_twelve_fitted_rows() {
        assert_eq!(VehicleSettings::default().equipment(), [0xb4, 0x6a, 0x04, 0, 0x0d, 0x80, 0, 0]);
    }

    #[test]
    fn startup_language_and_short_requests_are_not_vehicle_changes() {
        assert_eq!(VehicleSettings::requested(&[0x80, 0x18, 0, 0, 0, 0x40, 0, 0]), None);
        assert_eq!(VehicleSettings::requested(&[0, 4]), None);
    }

    #[test]
    fn switching_cornering_lights_off_keeps_the_other_eleven_choices() {
        let request = [0x08, 0x04, 0x01, 0x88, 0x30, 0x04, 0x09, 0];
        let expected = VehicleSettings { cornering_lights: false, ..Default::default() };
        assert_eq!(VehicleSettings::requested(&request), Some(expected));
    }

    #[test]
    fn the_last_four_settings_move_between_request_and_reply() {
        for (request, reply) in [(0x08, 0x02), (0x04, 0x01), (0x02, 0x20), (0x01, 0x10)] {
            let settings = VehicleSettings::requested(&[0x88, 4, 0, 0, 0, 0, request, 0]).unwrap();
            assert_eq!(settings.snapshot(), [0, 4, 0, 0, 0, 0, reply, 0]);
        }
    }
}
