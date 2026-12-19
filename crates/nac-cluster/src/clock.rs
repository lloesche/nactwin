//! The BSI clock broadcast (`0x276`). See `docs/cluster.md`.

use crate::bits::read_bits;

/// Date and time shown on the instrument cluster.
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
    /// The BSI sends eight bytes. Bit 11 marks an unset clock and years stop at 2125.
    pub(crate) fn from_bsi(data: &[u8]) -> Option<Self> {
        if data.len() != 8 || data[1] & 0x10 != 0 {
            return None;
        }
        let year_offset = read_bits(data, 0, 1, 7)? as u16;
        let month = read_bits(data, 1, 4, 4)? as u8;
        let day = read_bits(data, 2, 2, 6)? as u8;
        let hour = read_bits(data, 3, 3, 5)? as u8;
        let minute = read_bits(data, 4, 2, 6)? as u8;

        if year_offset > 125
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
        let clock = Clock::from_bsi(&frame).unwrap();
        assert_eq!(clock, Clock { year: 2017, month: 6, day: 15, hour: 10, minute: 5 });
    }

    #[test]
    fn rejects_invalid_or_short_clock_frames() {
        assert_eq!(Clock::from_bsi(&[17, 6, 15, 10]), None);
        assert_eq!(Clock::from_bsi(&[0xff; 8]), None);
        assert_eq!(Clock::from_bsi(&[17, 0, 15, 10, 5, 0, 0, 0]), None);
        assert_eq!(Clock::from_bsi(&[17, 13, 15, 10, 5, 0, 0, 0]), None);
        assert_eq!(Clock::from_bsi(&[17, 6, 0, 10, 5, 0, 0, 0]), None);
        assert_eq!(Clock::from_bsi(&[17, 6, 32, 10, 5, 0, 0, 0]), None);
        assert_eq!(Clock::from_bsi(&[17, 6, 15, 24, 5, 0, 0, 0]), None);
        assert_eq!(Clock::from_bsi(&[17, 6, 15, 10, 60, 0, 0, 0]), None);
    }
}
