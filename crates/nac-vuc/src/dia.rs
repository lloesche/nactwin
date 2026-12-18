//! The diagnosis channel (0x10): the car's diagnostic tester reaches the head unit through the
//! VUC, and the head unit reports its fault codes (DTCs) to it.
//!
//! The diagnosis manager (`diagMgrProcess`) announces itself once and then answers what the VUC
//! forwards; without a tester the channel stays quiet:
//!
//! | Frame | Direction | Meaning |
//! |---|---|---|
//! | `50 00 00 00 00 00` | firmware | the diagnosis manager is ready |
//! | `10 01 <request>` | VUC | a diagnostic request (from its service id on) |
//! | `10 04 <length LE16> <segment> <data>` | VUC | a segment of a longer request |
//! | `50 02 <response>` | firmware | the response (`7f <service> <code>` when negative) |
//! | `50 05 <length LE16> <segment> <data>` | firmware | a segment of a longer response |
//! | `50 03 <dtc> <state>` | firmware | a fault code's state changed |
//! | `10 07` | VUC | asks for the head unit's vehicle coding |
//! | `50 08 <47 bytes>` | firmware | the coding |
//! | `50 06 <8 bytes>` | firmware | the display's fault state (from the display driver) |
//!
//! Fault codes are reported on whichever VUC device a process has open: the software loader
//! reports its update state as DTC 9 through `/dev/vuc_swl`. The VUC routes by byte 0.

use std::fmt;

use crate::devices;
use crate::protocol::hex;

/// The diagnosis channel.
pub const CHANNEL: u8 = 0x10;

/// A frame the firmware wrote on the diagnosis channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirmwareFrame {
    Ready,
    Response(Vec<u8>),
    ResponseSegment(Vec<u8>),
    /// A fault code's state (the software loader: 1 while an update is unfinished or failed).
    DtcState {
        dtc: u8,
        state: u8,
    },
    DisplayFaults(Vec<u8>),
    Coding(Vec<u8>),
}

impl FirmwareFrame {
    pub fn parse(frame: &[u8]) -> Option<Self> {
        let (kind, parameters) = devices::from_head_unit(frame, CHANNEL)?;
        Some(match (kind, parameters) {
            (0x00, _) => FirmwareFrame::Ready,
            (0x02, response) => FirmwareFrame::Response(response.to_vec()),
            (0x03, [dtc, state, ..]) => FirmwareFrame::DtcState { dtc: *dtc, state: *state },
            (0x05, segment) => FirmwareFrame::ResponseSegment(segment.to_vec()),
            (0x06, faults) => FirmwareFrame::DisplayFaults(faults.to_vec()),
            (0x08, coding) => FirmwareFrame::Coding(coding.to_vec()),
            _ => return None,
        })
    }
}

impl fmt::Display for FirmwareFrame {
    /// For logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FirmwareFrame::Ready => write!(f, "diagnosis ready"),
            FirmwareFrame::Response(response) => write!(f, "diagnostic response {}", hex(response)),
            FirmwareFrame::ResponseSegment(segment) => {
                write!(f, "diagnostic response segment {}", hex(segment))
            }
            FirmwareFrame::DtcState { dtc, state } => write!(f, "DTC {dtc} state {state}"),
            FirmwareFrame::DisplayFaults(faults) => write!(f, "display faults {}", hex(faults)),
            FirmwareFrame::Coding(coding) => write!(f, "vehicle coding {}", hex(coding)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_diagnosis_managers_frames_are_recognised() {
        assert_eq!(FirmwareFrame::parse(&[0x50, 0, 0, 0, 0, 0]), Some(FirmwareFrame::Ready));
        assert_eq!(
            FirmwareFrame::parse(&[0x50, 0x03, 0x09, 0x01]),
            Some(FirmwareFrame::DtcState { dtc: 9, state: 1 })
        );
        assert_eq!(
            FirmwareFrame::parse(&[0x50, 0x02, 0x7f, 0x22, 0x31]).unwrap().to_string(),
            "diagnostic response 7f2231"
        );
        assert_eq!(FirmwareFrame::parse(&[0x10, 0x01, 0x22]), None, "the VUC's own");
        assert_eq!(FirmwareFrame::parse(&[0x50, 0x09]), None);
    }
}
