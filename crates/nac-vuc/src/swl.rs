//! The software loading channel (9): MotherboardLoader updates the VUC's own software through it.
//!
//! At its start the loader asks for the VUC's versions, and again whenever a client asks it over
//! D-Bus; a loader without an answer gives up only after minutes of retries, during which its
//! D-Bus calls stall its watchdog.
//!
//! | Frame | Direction | Meaning |
//! |---|---|---|
//! | `49 1a 00` | firmware | which software do you run? |
//! | `09 1a 00 <loader: 4 bytes> <application: 4 bytes>` | VUC | the versions; each is valid if a byte is non-zero |
//! | `49 29 05` | firmware | an update is to start: in which state are you? |
//! | `09 2a <state>` | VUC | 3: the application may be updated, 4: the loader first; anything else refuses |
//! | `49 21`, `49 23 …`, `49 25` | firmware | erase, write a block, check (the update itself) |
//!
//! The emulated VUC has no flash to write: it reports its versions and refuses updates, so a
//! VUC update started on the emulated unit fails at once, cleanly ("can not be updated from
//! this context").

use crate::devices;

/// The software loading channel.
pub const CHANNEL: u8 = 0x09;

const TYPE_VERSION: u8 = 0x1a;
const TYPE_UPDATE_STATE: u8 = 0x29;
const TYPE_UPDATE_STATE_ANSWER: u8 = 0x2a;
/// The state that refuses an update: neither 3 nor 4.
const UPDATE_REFUSED: u8 = 0x00;

/// The emulated VUC's software versions: its loader's and its application's (the emulator's
/// own numbering; the loader shows them as `VUC_Ldr 1.0.0.0 VUC_App 1.0.0.0`).
pub const LOADER_VERSION: [u8; 4] = [1, 0, 0, 0];
pub const APPLICATION_VERSION: [u8; 4] = [1, 0, 0, 0];

/// The VUC's answer to a frame the loader wrote, if it has one.
pub fn answer(frame: &[u8]) -> Option<Vec<u8>> {
    match devices::from_head_unit(frame, CHANNEL)? {
        (TYPE_VERSION, _) => {
            let mut versions = vec![0];
            versions.extend(LOADER_VERSION);
            versions.extend(APPLICATION_VERSION);
            Some(devices::to_head_unit(CHANNEL, TYPE_VERSION, &versions))
        }
        (TYPE_UPDATE_STATE, _) => {
            Some(devices::to_head_unit(CHANNEL, TYPE_UPDATE_STATE_ANSWER, &[UPDATE_REFUSED]))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vuc_reports_its_versions() {
        let reply = answer(&[0x49, 0x1a, 0x00]).unwrap();
        assert_eq!(reply.len(), 11, "the loader takes exactly eleven bytes");
        assert_eq!(&reply[..3], [0x09, 0x1a, 0x00]);
        assert!(reply[3..7].iter().any(|&byte| byte != 0) && reply[7..].iter().any(|&b| b != 0));
    }

    #[test]
    fn updates_are_refused() {
        assert_eq!(answer(&[0x49, 0x29, 0x05]), Some(vec![0x09, 0x2a, 0x00]));
        assert_eq!(answer(&[0x49, 0x21, 0x00]), None);
        assert_eq!(answer(&[0x50, 0x03, 0x09, 0x01]), None, "a fault code, not ours");
    }
}
