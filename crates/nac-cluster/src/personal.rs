//! Instrument-cluster `Personal` view widget configuration (`0x2e9`). See `docs/cluster.md`.

use crate::bits::read_bits;

/// One widget offered in the head unit's cluster personalization screen (`0x2e9` `P1`/`P2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PersonalWidget {
    /// Driving-aids road display.
    DrivingAids,
    /// Blank themed background.
    Blank,
    /// Engine temperature slot.
    EngineTemp,
    /// Embedded LVDS2 navigation map window.
    Navigation,
    /// Trip-computer instant readings.
    TripComputer,
    /// Circular tachometer.
    Rpm,
}

impl PersonalWidget {
    /// Decodes a 5-bit widget wire identifier from CAN `0x2e9` (single source of wire codes).
    pub const fn from_wire(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::DrivingAids),
            2 => Some(Self::Blank),
            5 => Some(Self::EngineTemp),
            8 => Some(Self::Navigation),
            10 => Some(Self::TripComputer),
            11 => Some(Self::Rpm),
            _ => None,
        }
    }
}

/// Decoded `Personal` cluster widget pair and preview flag from CAN `0x2e9`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersonalConfig {
    /// Left `Personal` slot (`P1`, `B1.2`, 5 bits).
    pub left: PersonalWidget,
    /// Right `Personal` slot (`P2`, `B2.0`, 5 bits).
    pub right: PersonalWidget,
    /// Reserved (`B1.7`, 1 bit): `true` while the head unit's cluster-personalization screen is
    /// open; decoded for completeness while view switching stays on the steering-wheel `MODE`
    /// roller.
    pub preview: bool,
}

impl PersonalConfig {
    /// Default widget pair used before the first valid `0x2e9` frame arrives.
    pub const DEFAULT_SLOTS: [PersonalWidget; 2] =
        [PersonalWidget::Navigation, PersonalWidget::Rpm];

    /// Decodes an 8-byte CAN `0x2e9` frame, returning `None` if short or if either widget code is
    /// unset/unrecognised.
    pub(crate) fn from_can(data: &[u8]) -> Option<Self> {
        if data.len() != 8 {
            return None;
        }
        let left = PersonalWidget::from_wire(read_bits(data, 1, 2, 5)?)?;
        let preview = read_bits(data, 1, 7, 1)? != 0;
        let right = PersonalWidget::from_wire(read_bits(data, 2, 0, 5)?)?;
        Some(Self { left, right, preview })
    }

    /// Returns `[self.left, self.right]`.
    pub const fn slots(self) -> [PersonalWidget; 2] {
        [self.left, self.right]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(left: u8, right: u8, preview: bool) -> [u8; 8] {
        let b1 = ((left & 0x1f) << 1) | u8::from(preview);
        let b2 = (right & 0x1f) << 3;
        [0x01, b1, b2, 0, 0, 0, 0, 0]
    }

    #[test]
    fn decodes_widget_pairs_and_preview_flag() {
        // Factory default frame: theme = 1, P1 = Blank (2), P2 = TripComputer (10), preview = 0.
        let defaults = [0x01, 0x04, 0x50, 0, 0, 0, 0, 0];
        assert_eq!(
            PersonalConfig::from_can(&defaults),
            Some(PersonalConfig {
                left: PersonalWidget::Blank,
                right: PersonalWidget::TripComputer,
                preview: false,
            })
        );

        let nav_rpm = encode(8, 11, true);
        assert_eq!(
            PersonalConfig::from_can(&nav_rpm),
            Some(PersonalConfig {
                left: PersonalWidget::Navigation,
                right: PersonalWidget::Rpm,
                preview: true,
            })
        );

        let aids_temp = encode(1, 5, false);
        assert_eq!(
            PersonalConfig::from_can(&aids_temp),
            Some(PersonalConfig {
                left: PersonalWidget::DrivingAids,
                right: PersonalWidget::EngineTemp,
                preview: false,
            })
        );
    }

    #[test]
    fn rejects_short_unset_and_unknown_widget_codes() {
        assert_eq!(PersonalConfig::from_can(&[0x01, 0x04, 0x50]), None);
        assert_eq!(PersonalConfig::from_can(&encode(0, 11, false)), None);
        assert_eq!(PersonalConfig::from_can(&encode(8, 0, false)), None);
        assert_eq!(PersonalConfig::from_can(&encode(3, 11, false)), None);
        assert_eq!(PersonalConfig::from_can(&encode(8, 15, true)), None);
    }
}
