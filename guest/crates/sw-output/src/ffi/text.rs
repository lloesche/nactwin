//! Text crossing into C without the heap: C strings formatted on the stack, and C strings shown
//! through `core::fmt`.

use core::ffi::CStr;
use core::fmt::{self, Write};

/// A C string of at most `N - 1` bytes, formatted on the stack.
pub struct CStrBuf<const N: usize> {
    /// Always NUL-terminated within the first `len + 1` bytes.
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> CStrBuf<N> {
    /// Formats `args`. Text that doesn't fit is cut short at a character boundary.
    pub fn format(args: fmt::Arguments) -> Self {
        let mut buf = Self::new();
        let _ = buf.write_fmt(args);
        buf
    }

    pub const fn new() -> Self {
        const { assert!(N > 0, "room for the terminating NUL") };
        CStrBuf { bytes: [0; N], len: 0 }
    }

    pub fn as_str(&self) -> &str {
        // Only whole `str`s and whole characters of them are ever copied in.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }

    /// The text as a C string; it ends early if the text has a NUL in it.
    pub fn as_c_str(&self) -> &CStr {
        CStr::from_bytes_until_nul(&self.bytes[..=self.len]).expect("always NUL-terminated")
    }
}

impl<const N: usize> Write for CStrBuf<N> {
    /// Appends as much of `s` as fits; fails if not all of it did.
    fn write_str(&mut self, s: &str) -> fmt::Result {
        // Keep the last byte for the terminating NUL.
        let room = N - 1 - self.len;
        let mut take = s.len().min(room);
        while !s.is_char_boundary(take) {
            take -= 1;
        }
        self.bytes[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        if take == s.len() { Ok(()) } else { Err(fmt::Error) }
    }
}

/// Shows a C string, with invalid UTF-8 replaced by `�`.
pub struct Lossy<'a>(pub &'a CStr);

impl fmt::Display for Lossy<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for chunk in self.0.to_bytes().utf8_chunks() {
            f.write_str(chunk.valid())?;
            if !chunk.invalid().is_empty() {
                f.write_char(char::REPLACEMENT_CHARACTER)?;
            }
        }
        Ok(())
    }
}
