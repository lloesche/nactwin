//! The web portal's icon, which its service shows or hides only when it starts.

use nac_coding_link::ZoneChange;

/// The service that has to be restarted after a change (see [`is_changed`]).
pub const SERVICE: &str = "ovip-sys-brw-webbrowser.service";

/// The zone of the settings that the service reads, and their bits in its first byte: BZ3, the web
/// browser, and EHT, the web portal.
const ZONE: u16 = 0x2114;
const BITS: u8 = 0x80 | 0x10;

/// Whether `changes` change a setting that the service reads.
pub fn is_changed(changes: &[ZoneChange]) -> bool {
    let bits = |bytes: &[u8]| bytes.first().map(|byte| byte & BITS);
    changes.iter().any(|change| change.zone == ZONE && bits(&change.old) != bits(&change.new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_portals_settings_count() {
        let changed = |zone, old: [u8; 2], new: [u8; 2]| {
            is_changed(&[ZoneChange { zone, old: old.to_vec(), new: new.to_vec() }])
        };
        assert!(changed(ZONE, [0x10, 0], [0x90, 0]));
        assert!(changed(ZONE, [0x90, 0], [0x80, 0]));
        assert!(!changed(ZONE, [0x90, 0], [0xF0, 1]), "other settings of the zone");
        assert!(!changed(0x2118, [0x10, 0], [0x90, 0]));
        assert!(!is_changed(&[]));
    }
}
