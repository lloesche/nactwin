//! `/dev/vuc_sys`: the VUC's system channel, read and written by the firmware's lifecycle
//! manager (NodeStateManager, `libNodeStateMachine.so`).
//!
//! NodeStateManager reads frames of up to 251 bytes; every write is one frame:
//!
//! | Byte | Meaning |
//! |---|---|
//! | 0 | channel: `byte & 0x3f` is 1 for this one; the VUC sends `0x01`, the firmware writes `0xc1` |
//! | 1 | message type |
//! | 2… | parameters |
//!
//! The firmware ignores frames shorter than three bytes. What the VUC sends (type, parameter):
//!
//! | Type | Parameter | Meaning |
//! |---|---|---|
//! | 2 | [`AppMode`] | the application mode: what the vehicle wants the head unit to do |
//! | 4 | `param & 0x38` | diagnosis session |
//! | 7 | — | emergency shutdown |
//! | 11, 16 | bits | parameters for the error memory (SEM) |
//! | 17 | — | emergency shutdown without the error memory |
//!
//! What the firmware writes:
//!
//! | Frame | Meaning |
//! |---|---|
//! | `c1 00 00 00 00 00` | the lifecycle manager has started (right after opening the device) |
//! | `c1 03 <mode>` | it has reached an [`AppMode`]; `c1 03 01` acknowledges the shutdown: the power may go |
//! | `c1 0f 01` | the HMI is ready to show pop-ups |
//! | `c1 05 02`, `c1 05 01` | phone on, phone off |
//! | `c1 0c <°C>` | the SoC's temperature, read from its thermal zone once a second, reported every 30 s (from 50 °C every 5 s, from 70 °C every second) |
//! | `c1 08 00`, `c1 12 00` | in the same table of messages, meaning unknown |

use crate::devices;

/// The lifecycle channel.
pub const CHANNEL: u8 = 0x01;

/// Message type: the application mode.
const TYPE_APP_MODE: u8 = 2;
/// Message type of the firmware's acknowledgements of an application mode.
const TYPE_MODE_ACK: u8 = 3;
/// Message type of the firmware's temperature reports.
const TYPE_TEMPERATURE: u8 = 0x0c;

/// The application mode the VUC asks the head unit to be in, as the vehicle's state implies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppMode {
    /// Shut down: the vehicle is about to cut the power.
    Shutdown,
    /// Fully on: screens, audio and the applications run.
    UserOn,
    /// Running, screens and audio off (e.g. the ignition was just switched off).
    VisualOff,
    /// Software loading (updates).
    SoftwareLoading,
}

impl AppMode {
    pub const ALL: [AppMode; 4] =
        [AppMode::Shutdown, AppMode::UserOn, AppMode::VisualOff, AppMode::SoftwareLoading];

    /// The mode's parameter byte.
    pub const fn code(self) -> u8 {
        match self {
            AppMode::Shutdown => 1,
            AppMode::UserOn => 2,
            AppMode::VisualOff => 3,
            AppMode::SoftwareLoading => 0x30,
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.code() == code)
    }

    /// The mode's name in the link protocol (see [`crate::protocol`]).
    pub const fn name(self) -> &'static str {
        match self {
            AppMode::Shutdown => "shutdown",
            AppMode::UserOn => "user-on",
            AppMode::VisualOff => "visual-off",
            AppMode::SoftwareLoading => "software-loading",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }

    /// The frame announcing the mode to the firmware.
    pub fn frame(self) -> Vec<u8> {
        devices::to_head_unit(CHANNEL, TYPE_APP_MODE, &[self.code()])
    }
}

/// The SoC temperature in °C the firmware reports, if `frame` is such a report.
pub fn temperature(frame: &[u8]) -> Option<u8> {
    match devices::from_head_unit(frame, CHANNEL)? {
        (TYPE_TEMPERATURE, [celsius, ..]) => Some(*celsius),
        _ => None,
    }
}

/// The application mode the firmware reports it has reached, if `frame` is such a report.
pub fn reached(frame: &[u8]) -> Option<AppMode> {
    match devices::from_head_unit(frame, CHANNEL)? {
        (TYPE_MODE_ACK, [code, ..]) => AppMode::from_code(*code),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_have_codes_names_and_frames() {
        assert_eq!(AppMode::UserOn.frame(), [0x01, 0x02, 0x02]);
        assert_eq!(AppMode::SoftwareLoading.frame(), [0x01, 0x02, 0x30]);
        for mode in AppMode::ALL {
            assert_eq!(AppMode::from_code(mode.code()), Some(mode));
            assert_eq!(AppMode::from_name(mode.name()), Some(mode));
        }
        assert_eq!(AppMode::from_code(0), None);
        assert_eq!(AppMode::from_name("on"), None);
    }

    #[test]
    fn reached_modes_are_recognised() {
        assert_eq!(reached(&[0xc1, 0x03, 0x02]), Some(AppMode::UserOn));
        assert_eq!(reached(&[0xc1, 0x03, 0x01]), Some(AppMode::Shutdown));
        assert_eq!(reached(&[0xc1, 0x0f, 0x01]), None);
        assert_eq!(reached(&[0xc1, 0x03, 0x99]), None);
        assert_eq!(reached(&[0xc1]), None);
        assert_eq!(temperature(&[0xc1, 0x0c, 45]), Some(45));
        assert_eq!(temperature(&[0xc1, 0x03, 45]), None);
    }
}
