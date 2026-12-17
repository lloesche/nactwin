//! Streaming decoder for MIME base64 bodies (line-wrapped, LF or CRLF).

use std::io::{self, BufRead, Read};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Decodes a base64 stream, skipping the line breaks and other whitespace between characters.
/// Invalid characters or a truncated final group are reported as [`io::ErrorKind::InvalidData`].
pub(crate) struct Base64Reader<R> {
    inner: R,
    /// Encoded characters not decoded yet: fewer than a 4-character group between refills.
    text: Vec<u8>,
    decoded: Vec<u8>,
    position: usize,
}

impl<R: BufRead> Base64Reader<R> {
    pub fn new(inner: R) -> Self {
        Base64Reader { inner, text: Vec::new(), decoded: Vec::new(), position: 0 }
    }

    /// Decodes the next chunk of input; `false` at the end of the stream.
    fn refill(&mut self) -> io::Result<bool> {
        let chunk = self.inner.fill_buf()?;
        if chunk.is_empty() {
            if self.text.is_empty() {
                return Ok(false);
            }
            return Err(io::Error::new(io::ErrorKind::InvalidData, "truncated base64"));
        }
        self.text.extend(chunk.iter().filter(|b| !b.is_ascii_whitespace()));
        let consumed = chunk.len();
        self.inner.consume(consumed);

        let whole_groups = self.text.len() / 4 * 4;
        self.decoded.resize(whole_groups / 4 * 3, 0);
        let len = STANDARD
            .decode_slice(&self.text[..whole_groups], &mut self.decoded)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.decoded.truncate(len);
        self.position = 0;
        self.text.drain(..whole_groups);
        Ok(true)
    }
}

impl<R: BufRead> Read for Base64Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.position == self.decoded.len() {
            if !self.refill()? {
                return Ok(0);
            }
        }
        let available = &self.decoded[self.position..];
        let len = available.len().min(buf.len());
        buf[..len].copy_from_slice(&available[..len]);
        self.position += len;
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    fn decode(text: &[u8], buffer_size: usize) -> io::Result<Vec<u8>> {
        let mut decoded = Vec::new();
        Base64Reader::new(BufReader::with_capacity(buffer_size, text)).read_to_end(&mut decoded)?;
        Ok(decoded)
    }

    #[test]
    fn decodes_wrapped_text_across_buffer_boundaries() {
        let data: Vec<u8> = (0..=255).cycle().take(1000).collect();
        let encoded = STANDARD.encode(&data);
        let wrapped: Vec<u8> =
            encoded.as_bytes().chunks(64).flat_map(|line| [line, b"\r\n"].concat()).collect();
        for buffer_size in [1, 3, 7, 66, 4096] {
            assert_eq!(decode(&wrapped, buffer_size).unwrap(), data, "buffer size {buffer_size}");
        }
    }

    #[test]
    fn handles_padding_and_trailing_blank_lines() {
        assert_eq!(decode(b"YQ==\n\n", 8).unwrap(), b"a");
        assert_eq!(decode(b"", 8).unwrap(), b"");
    }

    #[test]
    fn rejects_invalid_and_truncated_input() {
        assert_eq!(decode(b"YW*j", 8).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(decode(b"YWJ", 8).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
