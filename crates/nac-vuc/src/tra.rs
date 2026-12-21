//! The trace channel (7): the VUC's side of the system error memory (SEM).
//!
//! The SEM daemon (`sem_dm_server`) configures the VUC's tracing, synchronises its clock with the
//! VUC's and subscribes to the VUC's monitored values; the VUC sends its log lines and parameter
//! values back. Silence is a valid answer to all of it, but the real VUC confirms:
//!
//! | Frame | Direction | Meaning |
//! |---|---|---|
//! | `47 03 01` | firmware | start a timestamp synchronisation |
//! | `07 03 02 <4 bytes> <time: 4 bytes>` | VUC | the VUC's clock; the daemon echoes the time |
//! | `47 03 03 <time>` | firmware | the synchronisation is complete |
//! | `47 05 00 <count> <ids: LE16 each>` | firmware | the monitored values to report |
//! | `47 01 00 <level> <routing>` | firmware | the VUC's trace level and where its traces go |
//! | `07 01 01 00 <status> 00 00` | VUC | the trace configuration's status, non-zero OK |
//! | `07 02 …`, `07 06 …` | VUC | a log text, a monitored value |
//! | `07 07 00` / `47 07 01 <version>` | VUC / firmware | the head unit's software version |
//!
//! The VUC asks for a manual spy (an error-memory dump, `07 04 01`) when the driver holds
//! [`Key::Drive`](crate::keys::Key::Drive) (`VLP`/`VVLP`) or [`Key::Menu`](crate::keys::Key::Menu)
//! (`VLP`).

use crate::devices;

/// The trace channel.
pub const CHANNEL: u8 = 0x07;

const TYPE_CONFIG: u8 = 0x01;
const TYPE_TIMESTAMP: u8 = 0x03;
const TYPE_SPY: u8 = 0x04;
/// The timestamp synchronisation's steps (byte 2).
const TIMESTAMP_REQUEST: u8 = 0x01;
const TIMESTAMP_ANSWER: u8 = 0x02;
/// The trace configuration's status: accepted.
const CONFIG_ACCEPTED: u8 = 0x01;
/// Sub-command of [`TYPE_SPY`] for a user-initiated manual spy (`CREATE_MANUAL_SPY` in
/// `sem_dm_server`).
const SPY_MANUAL: u8 = 0x01;

/// Builds the `07 04 01` frame requesting a manual SEM error-memory dump (`CREATE_MANUAL_SPY`).
pub fn create_manual_spy() -> Vec<u8> {
    devices::to_head_unit(CHANNEL, TYPE_SPY, &[SPY_MANUAL])
}

/// The VUC's answer to a frame the SEM daemon wrote, if it has one; `clock` is the VUC's time in
/// milliseconds.
pub fn answer(frame: &[u8], clock: u32) -> Option<Vec<u8>> {
    match devices::from_head_unit(frame, CHANNEL)? {
        (TYPE_TIMESTAMP, [TIMESTAMP_REQUEST, ..]) => {
            let mut parameters = vec![TIMESTAMP_ANSWER];
            parameters.extend(clock.to_le_bytes());
            parameters.extend(clock.to_le_bytes());
            Some(devices::to_head_unit(CHANNEL, TYPE_TIMESTAMP, &parameters))
        }
        (TYPE_CONFIG, _) => {
            Some(devices::to_head_unit(CHANNEL, TYPE_CONFIG, &[1, 0, CONFIG_ACCEPTED, 0, 0]))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_is_synchronised() {
        let reply = answer(&[0x47, 0x03, 0x01], 0x0102_0304).unwrap();
        assert_eq!(reply, [0x07, 0x03, 0x02, 4, 3, 2, 1, 4, 3, 2, 1], "eleven bytes");
        assert_eq!(answer(&[0x47, 0x03, 0x03, 4, 3, 2, 1], 0), None, "the echo needs nothing");
    }

    #[test]
    fn the_trace_configuration_is_accepted() {
        let reply = answer(&[0x47, 0x01, 0x00, 0x06, 0x01], 0).unwrap();
        assert_eq!(reply.len(), 7);
        assert_ne!(reply[4], 0, "status OK");
        assert_eq!(answer(&[0x47, 0x05, 0x00, 0x01, 0x01, 0x00], 0), None);
    }

    #[test]
    fn manual_spy_request_matches_wire_layout() {
        assert_eq!(create_manual_spy(), [0x07, 0x04, 0x01]);
    }
}
