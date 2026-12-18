//! Date and time transmitted on CAN ID `0x39b` (`HORLOGE_REP`).
//!
//! From the firmware's code, `0x39b` carries calendar date and wall-clock time packed in
//! big-endian bit fields. The year epoch (`+2000`) and whether the panoramic cluster renders
//! `0x39b` directly (rather than receiving its clock from the BSI) are inferred (see
//! `docs/cluster.md`).

use crate::bits::read_bits;

/// Date and time decoded from CAN ID `0x39b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    /// Calendar year (inferred as `2000 + B0.1(7b)`).
    pub year: u16,
    /// Month (`1..=12`).
    pub month: u8,
    /// Day of month (`1..=31`).
    pub day: u8,
    /// Hour (`0..=23`).
    pub hour: u8,
    /// Minute (`0..=59`).
    pub minute: u8,
}

impl Clock {
    /// Decodes a `0x39b` frame (`B0.1` 7b year, `B1.4` 4b month, `B2.2` 6b day, `B3.3` 5b hour,
    /// `B4.2` 6b minute). Returns `None` when the frame is too short or any field holds an
    /// invalid or uninitialized sentinel.
    pub(crate) fn decode(data: &[u8]) -> Option<Self> {
        let year_offset = read_bits(data, 0, 1, 7)? as u16;
        let month = read_bits(data, 1, 4, 4)? as u8;
        let day = read_bits(data, 2, 2, 6)? as u8;
        let hour = read_bits(data, 3, 3, 5)? as u8;
        let minute = read_bits(data, 4, 2, 6)? as u8;

        if year_offset == 0x7f
            || !(1..=12).contains(&month)
            || !(1..=31).contains(&day)
            || hour > 23
            || minute > 59
        {
            return None;
        }
        Some(Clock { year: 2000 + year_offset, month, day, hour, minute })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_valid_clock_frame() {
        let frame = [17, 6, 15, 10, 5, 0, 0, 0];
        let clock = Clock::decode(&frame).unwrap();
        assert_eq!(clock, Clock { year: 2017, month: 6, day: 15, hour: 10, minute: 5 });
    }

    #[test]
    fn rejects_invalid_or_short_clock_frames() {
        assert_eq!(Clock::decode(&[17, 6, 15, 10]), None);
        assert_eq!(Clock::decode(&[0xff; 5]), None);
        assert_eq!(Clock::decode(&[17, 0, 15, 10, 5]), None);
        assert_eq!(Clock::decode(&[17, 13, 15, 10, 5]), None);
        assert_eq!(Clock::decode(&[17, 6, 0, 10, 5]), None);
        assert_eq!(Clock::decode(&[17, 6, 32, 10, 5]), None);
        assert_eq!(Clock::decode(&[17, 6, 15, 24, 5]), None);
        assert_eq!(Clock::decode(&[17, 6, 15, 10, 60]), None);
    }
}
