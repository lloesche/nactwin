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
//! | `0x02` | [`AppMode`] | the application mode: what the vehicle wants the head unit to do |
//! | `0x04` | `flags & 0x38` | diagnosis session type |
//! | `0x07` | `0x00` | emergency shutdown with SPY (22 s VUC limit, Linux 21.7 s, ack `c1 08`) |
//! | `0x0b` | `open << 7 \| id` | system [`Popup`] open (`bit 7 = 1`) or close (`bit 7 = 0`), id `1..=7` |
//! | `0x10` | bits | degraded communication status (FMUX / HDC com-lost bits) |
//! | `0x11` | `0x00` | fast shutdown without SPY (12 s VUC limit, Linux 11.7 s, ack `c1 12`) |
//!
//! What the firmware writes:
//!
//! | Frame | Meaning |
//! |---|---|
//! | `c1 00 00 00 00 00` | the lifecycle manager has started (right after opening the device) |
//! | `c1 03 <mode>` | it has reached an [`AppMode`]; `c1 03 01` acknowledges normal shutdown |
//! | `c1 05 02`, `c1 05 01` | phone call active, phone call inactive |
//! | `c1 08` (or `c1 08 00`) | emergency shutdown (with SPY) completed |
//! | `c1 0c <°C>` | SoC temperature from its thermal zone (every 30 s, 5 s at 50 °C, 1 s at 70 °C) |
//! | `c1 0e 01`, `c1 0e 00` | software-loading uninterruptible critical section start / end |
//! | `c1 0f 01` | HMI is ready to show system pop-ups |
//! | `c1 12` (or `c1 12 00`) | fast shutdown (without SPY) completed |

use std::fmt;

use crate::devices;

/// The lifecycle channel.
pub const CHANNEL: u8 = 0x01;

/// Message type: lifecycle manager ready (`c1 00 ...`).
const TYPE_READY: u8 = 0x00;
/// Message type: the application mode (`01 02 <mode>`).
const TYPE_APP_MODE: u8 = 0x02;
/// Message type: firmware acknowledgement of an application mode (`c1 03 <mode>`).
const TYPE_MODE_ACK: u8 = 0x03;
/// Message type: firmware phone call status (`c1 05 01` off, `c1 05 02` on).
const TYPE_PHONE: u8 = 0x05;
/// Message type: firmware acknowledgement of emergency shutdown (`c1 08 00`).
const TYPE_EMERGENCY_ACK: u8 = 0x08;
/// Message type: VUC system pop-up open/close (`01 0b <byte>`).
const TYPE_POPUP: u8 = 0x0b;
/// Message type: firmware SoC temperature report (`c1 0c <°C>`).
const TYPE_TEMPERATURE: u8 = 0x0c;
/// Message type: firmware SWL critical section (`c1 0e 01` start, `c1 0e 00` end).
const TYPE_SWL_CRITICAL: u8 = 0x0e;
/// Message type: firmware HMI ready (`c1 0f 01`).
const TYPE_HMI_READY: u8 = 0x0f;
/// Message type: VUC fast shutdown without SPY (`01 11 00`).
const TYPE_FAST_SHUTDOWN: u8 = 0x11;
/// Message type: firmware acknowledgement of fast shutdown (`c1 12 00`).
const TYPE_FAST_ACK: u8 = 0x12;

/// Bit 7 of the `01 0b` pop-up parameter: `1` opens the pop-up, `0` closes it.
const POPUP_OPEN_BIT: u8 = 0x80;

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

/// A system pop-up the VUC asks the HMI to show (`01 0b <0x80 | id>`) or hide (`01 0b <id>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Popup {
    /// Energy Economy Mode active (`1`, `MODE_ECO`).
    ModeEco,
    /// Phone call cut by Energy Economy Mode (`2`, `PHONE_ECO`).
    PhoneEco,
    /// Energy Economy Mode entered during an active phone call (`3`, `PHONE_STOP`).
    PhoneStop,
    /// Ignition off while a phone call is ongoing (`4`, `PHONECOM_ONGOING`).
    PhoneOngoing,
    /// CAN communication lost or internal error (`5`, `PERTE_COM_OR_INTERNAL_ERROR`).
    ComLost,
    /// Mainboard over-temperature (`6`, `OVER_TEMP`).
    OverTemp,
    /// Diagnostic status notice (`7`, `INFO_DIAG_STATUS`).
    DiagStatus,
}

impl Popup {
    /// Every system pop-up code understood by `libNodeStateMachine.so`.
    pub const ALL: [Popup; 7] = [
        Popup::ModeEco,
        Popup::PhoneEco,
        Popup::PhoneStop,
        Popup::PhoneOngoing,
        Popup::ComLost,
        Popup::OverTemp,
        Popup::DiagStatus,
    ];

    /// Wire pop-up ID (`bits 6..0` of byte 2 in `01 0b`).
    pub const fn code(self) -> u8 {
        match self {
            Popup::ModeEco => 1,
            Popup::PhoneEco => 2,
            Popup::PhoneStop => 3,
            Popup::PhoneOngoing => 4,
            Popup::ComLost => 5,
            Popup::OverTemp => 6,
            Popup::DiagStatus => 7,
        }
    }

    /// Parses a wire pop-up ID (`1..=7`).
    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|popup| popup.code() == code)
    }

    /// Canonical name on the VUC link.
    pub const fn name(self) -> &'static str {
        match self {
            Popup::ModeEco => "mode-eco",
            Popup::PhoneEco => "phone-eco",
            Popup::PhoneStop => "phone-stop",
            Popup::PhoneOngoing => "phone-ongoing",
            Popup::ComLost => "com-lost",
            Popup::OverTemp => "over-temp",
            Popup::DiagStatus => "diag-status",
        }
    }

    /// Parses a canonical VUC-link name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|popup| popup.name() == name)
    }

    /// The `01 0b` frame opening (`open == true`) or closing (`open == false`) this pop-up.
    pub fn frame(self, open: bool) -> Vec<u8> {
        let param = if open { POPUP_OPEN_BIT | self.code() } else { self.code() };
        devices::to_head_unit(CHANNEL, TYPE_POPUP, &[param])
    }
}

impl fmt::Display for Popup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The `01 11 00` frame asking the firmware for a fast shutdown without SPY (11.7 s Linux limit).
pub fn fast_shutdown_frame() -> Vec<u8> {
    devices::to_head_unit(CHANNEL, TYPE_FAST_SHUTDOWN, &[0x00])
}

/// A decoded lifecycle message written by the firmware on `/dev/vuc_sys`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirmwareFrame {
    /// Lifecycle manager has opened `/dev/vuc_sys` and is ready (`c1 00 ...`).
    Ready,
    /// Firmware has reached an [`AppMode`] (`c1 03 <mode>`).
    Reached(AppMode),
    /// Phone call active (`c1 05 02`) or inactive (`c1 05 01`).
    PhoneActive(bool),
    /// Emergency shutdown (with SPY) completed (`c1 08` or `c1 08 00`).
    EmergencyShutdownAck,
    /// SoC temperature report in °C (`c1 0c <celsius>`).
    Temperature(u8),
    /// SWL uninterruptible critical section entered (`c1 0e 01`) or left (`c1 0e 00`).
    SwlCriticalSection(bool),
    /// HMI is ready to display system pop-ups (`c1 0f 01`).
    HmiReady,
    /// Fast shutdown (without SPY) completed (`c1 12` or `c1 12 00`).
    FastShutdownAck,
}

impl FirmwareFrame {
    /// Parses a frame written by the firmware to `/dev/vuc_sys`; returns `None` for unknown or
    /// malformed frames.
    pub fn parse(frame: &[u8]) -> Option<Self> {
        match devices::from_head_unit(frame, CHANNEL)? {
            (TYPE_READY, params) if !params.is_empty() => Some(FirmwareFrame::Ready),
            (TYPE_MODE_ACK, [code, ..]) => AppMode::from_code(*code).map(FirmwareFrame::Reached),
            (TYPE_PHONE, [0x01, ..]) => Some(FirmwareFrame::PhoneActive(false)),
            (TYPE_PHONE, [0x02, ..]) => Some(FirmwareFrame::PhoneActive(true)),
            // `libNodeStateMachine.so` writes 2-byte `c1 08` / `c1 12` frames for emergency and
            // fast shutdown completion (accept optional trailing bytes too).
            (TYPE_EMERGENCY_ACK, _) => Some(FirmwareFrame::EmergencyShutdownAck),
            (TYPE_TEMPERATURE, [celsius, ..]) => Some(FirmwareFrame::Temperature(*celsius)),
            (TYPE_SWL_CRITICAL, [0x00, ..]) => Some(FirmwareFrame::SwlCriticalSection(false)),
            (TYPE_SWL_CRITICAL, [0x01, ..]) => Some(FirmwareFrame::SwlCriticalSection(true)),
            (TYPE_HMI_READY, [0x01, ..]) => Some(FirmwareFrame::HmiReady),
            (TYPE_FAST_ACK, _) => Some(FirmwareFrame::FastShutdownAck),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_popups_and_shutdown_frames_match_wire_layout() {
        assert_eq!(AppMode::Shutdown.frame(), [0x01, 0x02, 0x01]);
        assert_eq!(AppMode::UserOn.frame(), [0x01, 0x02, 0x02]);
        assert_eq!(AppMode::VisualOff.frame(), [0x01, 0x02, 0x03]);
        assert_eq!(AppMode::SoftwareLoading.frame(), [0x01, 0x02, 0x30]);
        for mode in AppMode::ALL {
            assert_eq!(AppMode::from_code(mode.code()), Some(mode));
            assert_eq!(AppMode::from_name(mode.name()), Some(mode));
        }
        assert_eq!(AppMode::from_code(0), None);
        assert_eq!(AppMode::from_name("on"), None);

        assert_eq!(Popup::ModeEco.frame(true), [0x01, 0x0b, 0x81]);
        assert_eq!(Popup::ModeEco.frame(false), [0x01, 0x0b, 0x01]);
        assert_eq!(Popup::PhoneEco.frame(true), [0x01, 0x0b, 0x82]);
        assert_eq!(Popup::PhoneStop.frame(true), [0x01, 0x0b, 0x83]);
        assert_eq!(Popup::PhoneOngoing.frame(true), [0x01, 0x0b, 0x84]);
        assert_eq!(Popup::ComLost.frame(true), [0x01, 0x0b, 0x85]);
        assert_eq!(Popup::OverTemp.frame(true), [0x01, 0x0b, 0x86]);
        assert_eq!(Popup::DiagStatus.frame(false), [0x01, 0x0b, 0x07]);
        for popup in Popup::ALL {
            assert_eq!(Popup::from_code(popup.code()), Some(popup));
            assert_eq!(Popup::from_name(popup.name()), Some(popup));
        }
        assert_eq!(Popup::from_code(0), None);
        assert_eq!(Popup::from_code(8), None);
        assert_eq!(Popup::from_name("unknown"), None);

        assert_eq!(fast_shutdown_frame(), [0x01, 0x11, 0x00]);
    }

    #[test]
    fn firmware_frames_are_decoded_and_malformed_ones_rejected() {
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x00, 0x00, 0x00, 0x00, 0x00]),
            Some(FirmwareFrame::Ready)
        );
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x03, 0x02]),
            Some(FirmwareFrame::Reached(AppMode::UserOn))
        );
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x03, 0x01]),
            Some(FirmwareFrame::Reached(AppMode::Shutdown))
        );
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x05, 0x01]),
            Some(FirmwareFrame::PhoneActive(false))
        );
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x05, 0x02]),
            Some(FirmwareFrame::PhoneActive(true))
        );
        assert_eq!(FirmwareFrame::parse(&[0xc1, 0x08]), Some(FirmwareFrame::EmergencyShutdownAck));
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x08, 0x00]),
            Some(FirmwareFrame::EmergencyShutdownAck)
        );
        assert_eq!(FirmwareFrame::parse(&[0xc1, 0x0c, 45]), Some(FirmwareFrame::Temperature(45)));
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x0e, 0x01]),
            Some(FirmwareFrame::SwlCriticalSection(true))
        );
        assert_eq!(
            FirmwareFrame::parse(&[0xc1, 0x0e, 0x00]),
            Some(FirmwareFrame::SwlCriticalSection(false))
        );
        assert_eq!(FirmwareFrame::parse(&[0xc1, 0x0f, 0x01]), Some(FirmwareFrame::HmiReady));
        assert_eq!(FirmwareFrame::parse(&[0xc1, 0x12]), Some(FirmwareFrame::FastShutdownAck));
        assert_eq!(FirmwareFrame::parse(&[0xc1, 0x12, 0x00]), Some(FirmwareFrame::FastShutdownAck));

        // Malformed, truncated, wrong-direction, or unknown frames never panic.
        for bad in [
            &[][..],
            &[0xc1],
            &[0xc1, 0x00],
            &[0xc1, 0x03],
            &[0xc1, 0x03, 0x99],
            &[0xc1, 0x05],
            &[0xc1, 0x05, 0x00],
            &[0xc1, 0x05, 0x03],
            &[0xc1, 0x0c],
            &[0xc1, 0x0e],
            &[0xc1, 0x0e, 0x02],
            &[0xc1, 0x0f],
            &[0xc1, 0x0f, 0x00],
            &[0xc1, 0x99, 0x00],
            &[0x01, 0x03, 0x02],
            &[0xc2, 0x03, 0x02],
        ] {
            assert_eq!(FirmwareFrame::parse(bad), None, "{bad:02x?}");
        }
    }
}
