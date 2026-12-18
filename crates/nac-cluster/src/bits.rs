//! Big-endian bit-field extraction, bounded UTF-8 text decoding and state-update helpers for
//! CAN payloads from the Continental NAC head unit.
//!
//! All signal positions use MSB-first numbering (`B<byte>.<bit>`, where bit `0` is the most
//! significant bit of a byte and bit `7` is its least significant bit), matching `nac-vuc::can`
//! and `docs/cluster.md`.

/// Reads an unsigned big-endian bit field of `len` bits (`1..=32`) starting at `B<byte>.<bit>`
/// (MSB-first, bit `0` = MSB of `data[byte]`). Returns `None` if `bit >= 8`, `len` is out of
/// range, or the field runs past `data`.
pub(crate) fn read_bits(data: &[u8], byte: usize, bit: usize, len: usize) -> Option<u32> {
    if bit >= 8 || len == 0 || len > 32 {
        return None;
    }
    let start_bit = byte.checked_mul(8)?.checked_add(bit)?;
    let end_bit = start_bit.checked_add(len)?;
    if end_bit > data.len().checked_mul(8)? {
        return None;
    }
    let mut value = 0u32;
    for bit_index in start_bit..end_bit {
        let octet = data[bit_index / 8];
        let shift = 7 - (bit_index % 8);
        let b = u32::from((octet >> shift) & 1);
        value = (value << 1) | b;
    }
    Some(value)
}

/// Decodes a UTF-8 text field carried in a segmented CAN payload.
///
/// The slice is capped at `max_bytes`, truncated at the first NUL byte, decoded lossily so
/// malformed bytes cannot panic or be dropped entirely, stripped of control characters, and
/// trimmed of surrounding whitespace.
pub(crate) fn decode_text(bytes: &[u8], max_bytes: usize) -> String {
    let capped = &bytes[..bytes.len().min(max_bytes)];
    let until_nul = match capped.iter().position(|&b| b == 0) {
        Some(pos) => &capped[..pos],
        None => capped,
    };
    let text = String::from_utf8_lossy(until_nul);
    let cleaned: String = text.chars().filter(|ch| !ch.is_control()).collect();
    cleaned.trim().to_owned()
}

/// Replaces `*slot` with `value` when they differ, returning `true` on change.
pub(crate) fn set<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        return false;
    }
    *slot = value;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_big_endian_bit_fields_by_byte_and_msb_bit() {
        let frame = [0b1011_0100, 0b0110_1001];
        assert_eq!(read_bits(&frame, 0, 0, 1), Some(1));
        assert_eq!(read_bits(&frame, 0, 1, 1), Some(0));
        assert_eq!(read_bits(&frame, 0, 2, 6), Some(0b11_0100));
        assert_eq!(read_bits(&frame, 0, 6, 4), Some(0b00_01));
        assert_eq!(read_bits(&frame, 0, 0, 16), Some(0b1011_0100_0110_1001));
    }

    #[test]
    fn rejects_invalid_bit_ranges() {
        assert_eq!(read_bits(&[0xff], 0, 0, 0), None);
        assert_eq!(read_bits(&[0xff], 0, 8, 1), None);
        assert_eq!(read_bits(&[0xff; 8], 0, 0, 33), None);
        assert_eq!(read_bits(&[0xff], 0, 7, 2), None);
        assert_eq!(read_bits(&[], 0, 0, 1), None);
        assert_eq!(read_bits(&[0xff], usize::MAX, 0, 1), None);
    }

    #[test]
    fn decodes_bounded_sanitized_text() {
        assert_eq!(decode_text(b"  SWR3 \x00ignored", 90), "SWR3");
        assert_eq!(decode_text(b"A\x07B\nC\t", 90), "ABC");
        assert_eq!(decode_text(b"abcdef", 3), "abc");
        assert_eq!(decode_text(&[0xff, b'O', b'K'], 10), "\u{fffd}OK");
        assert_eq!(decode_text(b"\x00\x00", 10), "");
    }

    #[test]
    fn set_reports_only_actual_changes() {
        let mut x = 1;
        assert!(!set(&mut x, 1));
        assert!(set(&mut x, 2));
        assert_eq!(x, 2);
    }
}
