//! The channels of the audio side, each a request the firmware makes and the VUC confirms.
//!
//! - **`vuc_aud` (0x21)**, the audio system adapter: the parking-assist beep's volume
//!   (`61 01 <level> 00 00 00`), which the VUC confirms with `21 02 <level>`, and the mute state
//!   (`61 04 <unmuted>`), which it takes without an answer. The VUC also reports the beep
//!   generator's state (`21 03 <state>`) while the parking assistance beeps.
//! - **`vuc_engsnd` (0x0b)**, the sound generator: engine sound on or off (`4b 01 <on> 00`). The
//!   generator blocks reading until the VUC confirms with `0b 02 <on>`.
//! - **`vuc_rad` (0x22)**, the radio: the switched-mode power supplies' frequency, moved out of
//!   the way of the AM station tuned (`62 01 <setting> 00`), which the VUC confirms with
//!   `22 02 <setting>` once it has switched.

use crate::devices::{self, VucDevice};

/// The audio channel.
pub const AUD: u8 = 0x21;
/// The engine sound channel.
pub const ENGSND: u8 = 0x0b;
/// The radio channel.
pub const RAD: u8 = 0x22;

/// `vuc_aud`: the beep's volume level; the VUC's answer has the same type + 1.
const AUD_BEEP_LEVEL: u8 = 0x01;
/// `vuc_aud`: the mute state.
const AUD_MUTE: u8 = 0x04;
/// `vuc_engsnd`: engine sound on or off.
const ENGSND_SWITCH: u8 = 0x01;
/// `vuc_rad`: the power supplies' frequency.
const RAD_SMPS: u8 = 0x01;
/// The type of every answer here: the request's + 1.
const fn answer(request: u8) -> u8 {
    request + 1
}

/// What the firmware asked on one of these channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    BeepLevel(u8),
    Mute(bool),
    EngineSound(bool),
    PowerSupplyFrequency(u8),
}

impl Request {
    /// The request in `frame`, if it is one.
    pub fn parse(frame: &[u8]) -> Option<Self> {
        if let Some((kind, parameters)) = devices::from_head_unit(frame, AUD) {
            return match (kind, parameters) {
                (AUD_BEEP_LEVEL, [level, ..]) => Some(Request::BeepLevel(*level)),
                (AUD_MUTE, [unmuted, ..]) => Some(Request::Mute(*unmuted == 0)),
                _ => None,
            };
        }
        if let Some((ENGSND_SWITCH, [on, ..])) = devices::from_head_unit(frame, ENGSND) {
            return Some(Request::EngineSound(*on != 0));
        }
        if let Some((RAD_SMPS, [setting, ..])) = devices::from_head_unit(frame, RAD) {
            return Some(Request::PowerSupplyFrequency(*setting));
        }
        None
    }

    /// The device the request came through, which carries its answer.
    pub fn device(self) -> VucDevice {
        match self {
            Request::BeepLevel(_) | Request::Mute(_) => VucDevice::Aud,
            Request::EngineSound(_) => VucDevice::EngSnd,
            Request::PowerSupplyFrequency(_) => VucDevice::Rad,
        }
    }

    /// The VUC's answer, if the request has one.
    pub fn answer(self) -> Option<Vec<u8>> {
        Some(match self {
            Request::BeepLevel(level) => {
                devices::to_head_unit(AUD, answer(AUD_BEEP_LEVEL), &[level])
            }
            Request::Mute(_) => return None,
            Request::EngineSound(on) => {
                devices::to_head_unit(ENGSND, answer(ENGSND_SWITCH), &[u8::from(on)])
            }
            Request::PowerSupplyFrequency(setting) => {
                devices::to_head_unit(RAD, answer(RAD_SMPS), &[setting])
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_confirmed() {
        let beep = Request::parse(&[0x61, 0x01, 0x03, 0, 0, 0]).unwrap();
        assert_eq!(beep, Request::BeepLevel(3));
        assert_eq!(beep.answer(), Some(vec![0x21, 0x02, 0x03]));

        let mute = Request::parse(&[0x61, 0x04, 0x00]).unwrap();
        assert_eq!((mute, mute.answer()), (Request::Mute(true), None));

        let on = Request::parse(&[0x4b, 0x01, 0x01, 0x00]).unwrap();
        assert_eq!(on.answer(), Some(vec![0x0b, 0x02, 0x01]));
        let off = Request::parse(&[0x4b, 0x01, 0x00, 0x00]).unwrap();
        assert_eq!(off.answer(), Some(vec![0x0b, 0x02, 0x00]));

        let smps = Request::parse(&[0x62, 0x01, 0x04, 0x00]).unwrap();
        assert_eq!(smps.answer(), Some(vec![0x22, 0x02, 0x04]));
    }

    #[test]
    fn other_frames_are_no_requests() {
        assert_eq!(Request::parse(&[0x61, 0x09, 0x00]), None);
        assert_eq!(Request::parse(&[0x21, 0x02, 0x03]), None, "the VUC's own");
        assert_eq!(Request::parse(&[0x4b, 0x01]), None);
        assert_eq!(Request::parse(&[0x42, 0x00, 0, 0, 0, 1]), None);
    }
}
