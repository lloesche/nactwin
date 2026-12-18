//! Synergy's serialization, as CSR's Wi-Fi driver and SME write their primitives: fields in
//! order, little-endian, without padding; a byte array behind its length (a 16- or 32-bit field
//! of the primitive), a string NUL-terminated.

use std::fmt;

/// The primitive ended before a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Truncated;

impl fmt::Display for Truncated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the primitive ends early")
    }
}

impl std::error::Error for Truncated {}

/// A field longer than its 16-bit length can say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong(pub usize);

impl fmt::Display for TooLong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a field of {} bytes", self.0)
    }
}

impl std::error::Error for TooLong {}

/// Reads fields from the front of a serialized primitive.
#[derive(Clone, Debug)]
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub fn bytes(&mut self, length: usize) -> Result<&'a [u8], Truncated> {
        if self.bytes.len() < length {
            return Err(Truncated);
        }
        let (taken, rest) = self.bytes.split_at(length);
        self.bytes = rest;
        Ok(taken)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], Truncated> {
        Ok(self.bytes(N)?.try_into().expect("N bytes"))
    }

    pub fn u8(&mut self) -> Result<u8, Truncated> {
        Ok(self.array::<1>()?[0])
    }

    pub fn u16(&mut self) -> Result<u16, Truncated> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32, Truncated> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Bytes behind a 16-bit length.
    pub fn bytes16(&mut self) -> Result<&'a [u8], Truncated> {
        let length = self.u16()?;
        self.bytes(length.into())
    }

    /// What is left.
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.bytes)
    }
}

/// Writes fields of a serialized primitive.
#[derive(Clone, Debug, Default)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bytes(mut self, bytes: &[u8]) -> Self {
        self.bytes.extend_from_slice(bytes);
        self
    }

    pub fn u8(self, value: u8) -> Self {
        self.bytes(&[value])
    }

    pub fn u16(self, value: u16) -> Self {
        self.bytes(&value.to_le_bytes())
    }

    pub fn u32(self, value: u32) -> Self {
        self.bytes(&value.to_le_bytes())
    }

    /// Bytes behind a 16-bit length.
    pub fn bytes16(self, bytes: &[u8]) -> Result<Self, TooLong> {
        let length = u16::try_from(bytes.len()).map_err(|_| TooLong(bytes.len()))?;
        Ok(self.u16(length).bytes(bytes))
    }

    /// A NUL-terminated string.
    pub fn string(self, text: &str) -> Self {
        self.bytes(text.as_bytes()).u8(0)
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_round_trip() {
        let writer = Writer::new().u8(1).u16(0x0401).u32(7).bytes16(&[9, 9]).unwrap();
        let bytes = writer.string("7.1").finish();
        assert_eq!(bytes, [1, 0x01, 0x04, 7, 0, 0, 0, 2, 0, 9, 9, b'7', b'.', b'1', 0]);
        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.u8(), Ok(1));
        assert_eq!(reader.u16(), Ok(0x0401));
        assert_eq!(reader.u32(), Ok(7));
        assert_eq!(reader.bytes16(), Ok(&[9, 9][..]));
        assert_eq!(reader.rest(), b"7.1\0");
        assert_eq!(reader.u8(), Err(Truncated));
    }
}
