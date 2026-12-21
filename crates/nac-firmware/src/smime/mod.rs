//! The S/MIME containers of the update media.
//!
//! - `MediaVersion.ini` is a detached-signature `multipart/signed` message; [`signed_content`]
//!   returns the signed text (the signature is not checked).
//! - Payloads are base64 `application/x-pkcs7-mime` messages holding CMS EnvelopedData;
//!   [`Envelope`] decrypts them as a stream.

mod base64;
mod envelope;

use std::io::BufRead;

pub use envelope::Envelope;

use crate::error::{Error, Result};

/// Whether the stream starts with a MIME message, which is how encrypted payloads are stored;
/// plaintext payloads (gzip, tar, text) never do. Only peeks, consuming nothing.
pub fn is_mime_message(input: &mut impl BufRead) -> std::io::Result<bool> {
    Ok(input.fill_buf()?.starts_with(b"MIME-Version:"))
}

/// The content of a `multipart/signed` message: the first part's body, byte for byte as signed.
pub fn signed_content(message: &[u8]) -> Result<&[u8]> {
    const WHAT: &str = "S/MIME signed message";
    let mut body = message;
    let headers = Headers::read(&mut body, WHAT)?;
    let content_type = headers.get("Content-Type").unwrap_or_default();
    if !media_type(content_type).eq_ignore_ascii_case("multipart/signed") {
        return Err(Error::malformed(WHAT, format!("Content-Type is {content_type:?}")));
    }
    let boundary = parameter(content_type, "boundary")
        .filter(|b| !b.is_empty())
        .ok_or_else(|| Error::malformed(WHAT, "no boundary"))?;
    let delimiter = format!("--{boundary}");

    let first =
        find(body, delimiter.as_bytes()).ok_or_else(|| Error::malformed(WHAT, "no body part"))?;
    let part = &body[first + delimiter.len()..];
    let part = match part {
        [b'\r', b'\n', rest @ ..] | [b'\n', rest @ ..] => rest,
        _ => return Err(Error::malformed(WHAT, "boundary is not followed by a line break")),
    };
    // the line break before the next delimiter belongs to the delimiter (RFC 2046)
    let end = find(part, format!("\n{delimiter}").as_bytes())
        .ok_or_else(|| Error::malformed(WHAT, "unterminated part"))?;
    let content = &part[..end];
    Ok(content.strip_suffix(b"\r").unwrap_or(content))
}

/// Whether the message is a `multipart/signed` S/MIME container whose signed part announces a
/// base64 CMS `EnvelopedData` (`application/[x-]pkcs7-mime; smime-type=enveloped-data`), as a
/// unit license (`license_<UIN>_<media ID>.key`) does.
pub fn is_signed_envelope(message: &[u8]) -> bool {
    let Ok(mut inner) = signed_content(message) else { return false };
    let Ok(headers) = Headers::read(&mut inner, "S/MIME envelope") else { return false };
    envelope::check_headers(&headers).is_ok()
}

/// The header fields of a MIME message, in order.
#[derive(Debug)]
struct Headers(Vec<(String, String)>);

impl Headers {
    /// Reads header lines up to and including the empty line that ends them.
    fn read(input: &mut impl BufRead, what: &'static str) -> Result<Self> {
        let mut fields = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            if input.read_line(&mut line)? == 0 {
                return Err(Error::malformed(what, "the header is not terminated"));
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                return Ok(Headers(fields));
            }
            if line.starts_with([' ', '\t']) {
                let Some((_, value)) = fields.last_mut() else {
                    return Err(Error::malformed(what, format!("invalid header line {line:?}")));
                };
                value.push(' ');
                value.push_str(line.trim());
                continue;
            }
            let (name, value) = line
                .split_once(':')
                .ok_or_else(|| Error::malformed(what, format!("invalid header line {line:?}")))?;
            fields.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }

    /// The value of the first field called `name` (case-insensitive).
    fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// The `type/subtype` of a Content-Type value.
fn media_type(content_type: &str) -> &str {
    content_type.split(';').next().unwrap_or_default().trim()
}

/// A `name=value` parameter of a header value, without quotes.
fn parameter<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    value.split(';').skip(1).find_map(|param| {
        let (key, value) = param.split_once('=')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim().trim_matches('"'))
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn signed_content_is_the_first_part_verbatim() {
        let content = "[S]\r\nkey=value\r\n\r\ntrailing blank line\r\n";
        let message = testutil::signed_message(content);
        assert_eq!(signed_content(&message).unwrap(), content.as_bytes());
    }

    #[test]
    fn signed_content_with_lf_line_ends() {
        let message = b"MIME-Version: 1.0\nContent-Type: multipart/signed; boundary=XY\n\npreamble\n--XY\nbody\n--XY\nsig\n--XY--\n";
        assert_eq!(signed_content(message).unwrap(), b"body");
    }

    #[test]
    fn signed_content_needs_a_multipart_message() {
        let message = b"Content-Type: text/plain\r\n\r\nhello\r\n";
        assert!(matches!(signed_content(message), Err(Error::Malformed { .. })));
        let empty_boundary =
            b"Content-Type: multipart/signed; boundary=\"\"\r\n\r\n--\r\nbody\r\n--\r\n";
        assert!(matches!(signed_content(empty_boundary), Err(Error::Malformed { .. })));
        let truncated = b"Content-Type: multipart/signed; boundary=\"B\"\r\n\r\n--B\r\nbody";
        assert!(matches!(signed_content(truncated), Err(Error::Malformed { .. })));
    }

    #[test]
    fn header_parameters() {
        let value = "multipart/signed; protocol=\"application/x-pkcs7-signature\"; micalg=sha1; Boundary=\"--AB\"";
        assert_eq!(media_type(value), "multipart/signed");
        assert_eq!(parameter(value, "boundary"), Some("--AB"));
        assert_eq!(parameter(value, "micalg"), Some("sha1"));
        assert_eq!(parameter(value, "missing"), None);
    }

    #[test]
    fn detects_mime_messages_without_consuming() {
        let mut input: &[u8] = b"MIME-Version: 1.0\r\n";
        assert!(is_mime_message(&mut input).unwrap());
        assert_eq!(input.len(), 19);
        assert!(!is_mime_message(&mut &b"\x1f\x8b\x08"[..]).unwrap());
    }

    #[test]
    fn folded_headers_are_unfolded() {
        let message = b"MIME-Version: 1.0\r\nContent-Type: multipart/signed;\r\n \tboundary=\"XY\"\r\n\r\n--XY\r\nbody\r\n--XY--\r\n";
        assert_eq!(signed_content(message).unwrap(), b"body");
        let bad = b" leading-continuation\r\n\r\n";
        assert!(matches!(signed_content(bad), Err(Error::Malformed { .. })));
    }

    #[test]
    fn detects_signed_envelopes_only() {
        let license = testutil::license(&testutil::key_pem(), testutil::LengthForm::Minimal);
        assert!(is_signed_envelope(&license));
        assert!(!is_signed_envelope(&testutil::signed_message("[MediaHeader]\r\n")));
        assert!(!is_signed_envelope(b"MIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nhi"));
        assert!(!is_signed_envelope(b"not mime"));
    }
}
