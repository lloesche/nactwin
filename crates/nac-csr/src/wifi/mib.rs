//! UniFi's MIB as HIP carries it in the bulk data of MLME-GET and MLME-SET: a list of entries,
//! each a variable's PSID and the length of what follows (little-endian 16 bits each), then that
//! many bytes (the variable's indexes and value, encoded), padded to an even length.
//!
//! A value is encoded as CSR's MIB code does it (`CsrWifiMibEncode…` in the driver): an
//! unsigned integer below 64 as itself, a larger one as `0x80` and its byte count, then its bytes
//! most significant first; a negative one from -64 as its low seven bits, a smaller one as `0xC0`
//! and its byte count, then its bytes; an octet string as `0xA0` and the count of its length's
//! bytes, the length (most significant first), then the octets.

/// One entry of a list: the variable's PSID, and the whole entry as it was encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub psid: u16,
    pub bytes: &'a [u8],
}

/// The entries of a list; a truncated last entry is left out.
pub fn entries(list: &[u8]) -> Vec<Entry<'_>> {
    let mut entries = Vec::new();
    let mut rest = list;
    while let [psid_low, psid_high, length_low, length_high, ..] = *rest {
        let length = usize::from(u16::from_le_bytes([length_low, length_high]));
        if rest.len() < 4 + length {
            break;
        }
        let size = (4 + length).next_multiple_of(2).min(rest.len());
        let (bytes, tail) = rest.split_at(size);
        entries.push(Entry { psid: u16::from_le_bytes([psid_low, psid_high]), bytes });
        rest = tail;
    }
    entries
}

/// The entries' PSIDs, for the log.
pub fn describe(entries: &[Entry]) -> String {
    let psids: Vec<String> = entries.iter().map(|entry| format!("{:#06x}", entry.psid)).collect();
    format!("[{}]", psids.join(", "))
}

/// A variable's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    Unsigned(u32),
    Signed(i32),
    Octets(&'a [u8]),
}

/// The entry of variable `psid` (without indexes) with `value`.
pub fn entry(psid: u16, value: Value) -> Vec<u8> {
    let encoded = encode(value);
    let length = u16::try_from(encoded.len()).expect("a MIB value of at most 64 KiB");
    let mut entry = [&psid.to_le_bytes()[..], &length.to_le_bytes(), &encoded].concat();
    if entry.len() % 2 == 1 {
        entry.push(0);
    }
    entry
}

fn encode(value: Value) -> Vec<u8> {
    match value {
        Value::Unsigned(value) if value < 64 => vec![value as u8],
        Value::Unsigned(value) => counted(0x80, &minimal(value.to_be_bytes())),
        Value::Signed(value) if value >= 0 => encode(Value::Unsigned(value as u32)),
        Value::Signed(value) if value >= -64 => vec![value as u8 & 0x7F],
        Value::Signed(value) => counted(0xC0, &negative(value.to_be_bytes())),
        Value::Octets(octets) => {
            let length = u32::try_from(octets.len()).expect("an octet string of at most 4 GiB");
            [counted(0xA0, &minimal(length.to_be_bytes())), octets.to_vec()].concat()
        }
    }
}

/// The bytes of a number after its leading zeros (at least one).
fn minimal(bytes: [u8; 4]) -> Vec<u8> {
    let start = bytes.iter().position(|&byte| byte != 0).unwrap_or(3);
    bytes[start..].to_vec()
}

/// The bytes of a negative number after its leading 0xFF ones, keeping one if the rest doesn't
/// show the sign.
fn negative(bytes: [u8; 4]) -> Vec<u8> {
    let start = bytes.iter().position(|&byte| byte != 0xFF).unwrap_or(3);
    let start = if bytes[start] & 0x80 == 0 { start - 1 } else { start };
    bytes[start..].to_vec()
}

/// The bytes behind a header of `tag` and their count.
fn counted(tag: u8, bytes: &[u8]) -> Vec<u8> {
    [&[tag | bytes.len() as u8][..], bytes].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_padded_to_even_lengths() {
        let list = [0x01, 0x10, 0x01, 0x00, 0x05, 0x00, 0x02, 0x10, 0x02, 0x00, 0x81, 0x40, 0x03];
        let entries = entries(&list);
        assert_eq!(
            entries,
            [
                Entry { psid: 0x1001, bytes: &list[..6] },
                Entry { psid: 0x1002, bytes: &list[6..12] },
            ]
        );
        assert_eq!(describe(&entries), "[0x1001, 0x1002]");
    }

    /// Encoded as the SME's settings in its WifiOnReq are (`0xE004`: 64).
    #[test]
    fn values_are_encoded_as_csr_does() {
        assert_eq!(entry(0xE000, Value::Unsigned(0)), [0x00, 0xE0, 0x01, 0x00, 0x00, 0x00]);
        assert_eq!(entry(0xE004, Value::Unsigned(64)), [0x04, 0xE0, 0x02, 0x00, 0x81, 0x40]);
        assert_eq!(
            entry(0x07E7, Value::Unsigned(0x2C39)),
            [0xE7, 0x07, 0x03, 0x00, 0x82, 0x2C, 0x39, 0x00]
        );
        assert_eq!(entry(1, Value::Signed(-1)), [1, 0, 1, 0, 0x7F, 0]);
        assert_eq!(entry(1, Value::Signed(-200)), [1, 0, 3, 0, 0xC2, 0xFF, 0x38, 0]);
        assert_eq!(entry(1, Value::Octets(&[9, 8, 7])), [1, 0, 5, 0, 0xA1, 3, 9, 8, 7, 0]);
    }
}
