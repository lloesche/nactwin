//! `/dev/vuc_sys`: the VUC's system channel, read and written by the firmware's lifecycle
//! manager (NodeStateManager, `libNodeStateMachine.so`).
//!
//! Every read returns one frame of up to [`MAX_FRAME`] bytes, every write is one frame:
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
//! | `c1 08 00`, `c1 12 00`, `c1 0c 00` | in the same table of messages, meaning unknown |

use std::fmt;

use crate::protocol::hex;

/// The largest frame the firmware reads or writes.
pub const MAX_FRAME: usize = 251;

/// The character device's name below `/dev`.
pub const DEVICE: &str = "vuc_sys";

/// The device's name in the link protocol (`wrote sys …`, see [`crate::protocol`]).
pub const LINK_NAME: &str = "sys";

/// Byte 0 of frames from the VUC.
const FROM_VUC: u8 = 0x01;
/// Byte 0 of frames from the firmware.
const FROM_FIRMWARE: u8 = 0xc1;

/// Message type: the application mode.
const TYPE_APP_MODE: u8 = 2;
/// Message type of the firmware's acknowledgements of an application mode.
const TYPE_MODE_ACK: u8 = 3;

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
    pub const fn frame(self) -> [u8; 3] {
        [FROM_VUC, TYPE_APP_MODE, self.code()]
    }
}

/// A frame the firmware wrote, as far as it is understood.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirmwareFrame {
    /// The firmware has reached an application mode the VUC asked for.
    ModeReached(AppMode),
    /// Anything else: kept for logs and the host.
    Other(Vec<u8>),
}

impl FirmwareFrame {
    pub fn parse(frame: &[u8]) -> Self {
        match *frame {
            [FROM_FIRMWARE, TYPE_MODE_ACK, code, ..] => match AppMode::from_code(code) {
                Some(mode) => FirmwareFrame::ModeReached(mode),
                None => FirmwareFrame::Other(frame.to_vec()),
            },

            _ => FirmwareFrame::Other(frame.to_vec()),
        }
    }
}

impl fmt::Display for FirmwareFrame {
    /// For logs: `reached user-on`, `wrote c10f01`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FirmwareFrame::ModeReached(mode) => write!(f, "reached {}", mode.name()),
            FirmwareFrame::Other(frame) => write!(f, "wrote {}", hex(frame)),
        }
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
    fn firmware_frames_are_recognised() {
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x03, 0x02]),
            FirmwareFrame::ModeReached(AppMode::UserOn)
        );
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x0f, 0x01]),
            FirmwareFrame::Other(vec![0xc1, 0x0f, 0x01])
        );
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x03, 0x99]),
            FirmwareFrame::Other(vec![0xc1, 3, 0x99])
        );
        assert_eq!(FirmwareFrame::parse(&[0xc1]), FirmwareFrame::Other(vec![0xc1]));
        assert_eq!(FirmwareFrame::parse(&[0xc1, 0x03, 0x01]).to_string(), "reached shutdown");
        assert_eq!(FirmwareFrame::parse(&[0xc1, 0x0f, 0x01]).to_string(), "wrote c10f01");
    }
}
