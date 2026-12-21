//! Streaming decryption of the CMS EnvelopedData in an `application/x-pkcs7-mime` message.
//!
//! ```text
//! ContentInfo ::= SEQUENCE { contentType OID (envelopedData), [0] EXPLICIT EnvelopedData }
//! EnvelopedData ::= SEQUENCE {
//!     version INTEGER, recipientInfos SET OF RecipientInfo,
//!     encryptedContentInfo SEQUENCE {
//!         contentType OID, contentEncryptionAlgorithm AlgorithmIdentifier (aes256-CBC, IV),
//!         encryptedContent [0] IMPLICIT OCTET STRING } }
//! ```
//!
//! The update media encode the large outer elements with fixed 4-byte lengths, which is valid BER
//! but not DER, so the outer structure is walked here with a minimal header reader; only the small
//! inner elements are decoded as DER. The ciphertext — up to ~142 MB per payload part — is then
//! decrypted chunk by chunk without being held in memory.

use std::io::{BufRead, Read, Write};

use aes::Aes256;
use cbc::cipher::inout::InOutBuf;
use cbc::cipher::{BlockDecryptMut, KeyIvInit};
use cms::enveloped_data::RecipientInfo;
use der::asn1::{ObjectIdentifier, OctetStringRef};
use der::{Decode, Reader, SliceReader};
use zeroize::Zeroizing;

use super::Headers;
use super::base64::Base64Reader;
use crate::error::{Error, Result};
use crate::key::DecryptionKey;

const WHAT: &str = "S/MIME envelope";

const ENVELOPED_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.3");
const RSA_ENCRYPTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const AES256_CBC: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.42");

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const INTEGER: u8 = 0x02;
const OID: u8 = 0x06;
const CONTEXT_0_CONSTRUCTED: u8 = 0xa0;
const CONTEXT_0_PRIMITIVE: u8 = 0x80;

/// Upper bound for the elements read into memory (everything but the ciphertext).
const MAX_ELEMENT_LEN: u64 = 64 * 1024;
/// Ciphertext is decrypted in chunks of this size (a multiple of the AES block size).
const CHUNK_LEN: usize = 1 << 20;
const BLOCK_LEN: usize = 16;

/// An opened envelope: the content key is unwrapped and the ciphertext is next in the stream.
pub struct Envelope<R> {
    ciphertext: Base64Reader<R>,
    ciphertext_len: u64,
    cipher: cbc::Decryptor<Aes256>,
}

impl<R: BufRead> Envelope<R> {
    /// Reads the MIME header and the CMS structure up to the ciphertext, and unwraps the content
    /// key with `key`.
    pub fn open(mut input: R, key: &DecryptionKey) -> Result<Self> {
        check_headers(&Headers::read(&mut input, WHAT)?)?;
        let mut der = Base64Reader::new(input);
        expect(&mut der, SEQUENCE)?;
        if object_identifier(&mut der)? != ENVELOPED_DATA {
            return Err(Error::malformed(WHAT, "not EnvelopedData"));
        }
        expect(&mut der, CONTEXT_0_CONSTRUCTED)?;
        expect(&mut der, SEQUENCE)?;
        element(&mut der, INTEGER)?; // version: implied by the structure that follows
        let content_key = unwrap_content_key(&element(&mut der, SET)?, key)?;

        expect(&mut der, SEQUENCE)?;
        object_identifier(&mut der)?; // the plaintext's content type: always id-data
        let iv = aes256_cbc_iv(&element(&mut der, SEQUENCE)?)?;
        let ciphertext_len = expect(&mut der, CONTEXT_0_PRIMITIVE)?;
        if ciphertext_len == 0 || ciphertext_len % BLOCK_LEN as u64 != 0 {
            return Err(Error::malformed(WHAT, format!("ciphertext length {ciphertext_len}")));
        }

        let cipher = cbc::Decryptor::<Aes256>::new_from_slices(&content_key, &iv)
            .map_err(|_| Error::malformed(WHAT, "content key is not 256 bits"))?;
        Ok(Envelope { ciphertext: der, ciphertext_len, cipher })
    }

    /// Decrypts the content into `out`; returns the plaintext length.
    pub fn decrypt_to(mut self, out: &mut impl Write) -> Result<u64> {
        let buf_len = self.ciphertext_len.min(CHUNK_LEN as u64) as usize;
        let mut chunk = Zeroizing::new(vec![0; buf_len]);
        let mut remaining = self.ciphertext_len;
        let mut written = 0;
        while remaining > 0 {
            let len = remaining.min(CHUNK_LEN as u64) as usize;
            let chunk = &mut chunk[..len];
            self.ciphertext.read_exact(chunk)?;
            let (blocks, _) = InOutBuf::from(&mut *chunk).into_chunks();
            self.cipher.decrypt_blocks_inout_mut(blocks);
            remaining -= len as u64;
            let plaintext = if remaining == 0 { strip_padding(chunk)? } else { chunk };
            out.write_all(plaintext)?;
            written += plaintext.len() as u64;
        }
        Ok(written)
    }
}

/// Checks that the MIME header announces base64-encoded EnvelopedData.
pub(super) fn check_headers(headers: &Headers) -> Result<()> {
    let content_type = headers.get("Content-Type").unwrap_or_default();
    let media_type = super::media_type(content_type);
    let is_pkcs7 = ["application/pkcs7-mime", "application/x-pkcs7-mime"]
        .iter()
        .any(|pkcs7| media_type.eq_ignore_ascii_case(pkcs7));
    let is_enveloped = super::parameter(content_type, "smime-type")
        .is_some_and(|kind| kind.eq_ignore_ascii_case("enveloped-data"));
    if !is_pkcs7 || !is_enveloped {
        return Err(Error::malformed(WHAT, format!("Content-Type is {content_type:?}")));
    }
    let encoding = headers.get("Content-Transfer-Encoding").unwrap_or_default();
    if !encoding.eq_ignore_ascii_case("base64") {
        return Err(Error::malformed(WHAT, format!("Content-Transfer-Encoding is {encoding:?}")));
    }
    Ok(())
}

/// Opens the first RSA key-transport recipient that `key` can decrypt.
fn unwrap_content_key(recipient_infos: &[u8], key: &DecryptionKey) -> Result<Zeroizing<Vec<u8>>> {
    let mut reader = SliceReader::new(recipient_infos)?;
    while !reader.is_finished() {
        if let RecipientInfo::Ktri(recipient) = RecipientInfo::decode(&mut reader)?
            && recipient.key_enc_alg.oid == RSA_ENCRYPTION
            && let Some(content_key) = key.unwrap_content_key(recipient.enc_key.as_bytes())
        {
            return Ok(content_key);
        }
    }
    Err(Error::WrongKey)
}

/// The IV from the content-encryption AlgorithmIdentifier (given without its outer header).
fn aes256_cbc_iv(algorithm: &[u8]) -> Result<Vec<u8>> {
    let mut reader = SliceReader::new(algorithm)?;
    let oid = ObjectIdentifier::decode(&mut reader)?;
    if oid != AES256_CBC {
        return Err(Error::UnsupportedAlgorithm(oid));
    }
    let iv = OctetStringRef::decode(&mut reader)?.as_bytes().to_vec();
    reader.finish(())?;
    if iv.len() != BLOCK_LEN {
        return Err(Error::malformed(WHAT, format!("IV of {} bytes", iv.len())));
    }
    Ok(iv)
}

/// Removes the PKCS #7 padding from the last decrypted chunk.
fn strip_padding(plaintext: &[u8]) -> Result<&[u8]> {
    let pad = usize::from(*plaintext.last().ok_or(Error::Padding)?);
    let valid = (1..=BLOCK_LEN).contains(&pad)
        && plaintext[plaintext.len() - pad..].iter().all(|&b| usize::from(b) == pad);
    valid.then(|| &plaintext[..plaintext.len() - pad]).ok_or(Error::Padding)
}

/// Reads a BER identifier and definite length, checks the tag and returns the length.
fn expect(input: &mut impl Read, tag: u8) -> Result<u64> {
    let mut byte = [0];
    input.read_exact(&mut byte)?;
    if byte[0] != tag {
        return Err(Error::malformed(
            WHAT,
            format!("expected tag {tag:#04x}, found {:#04x}", byte[0]),
        ));
    }
    input.read_exact(&mut byte)?;
    let len = match byte[0] {
        short @ 0..0x80 => u64::from(short),
        0x80 => return Err(Error::malformed(WHAT, "indefinite length")),
        long => {
            let count = usize::from(long & 0x7f);
            if count > 8 {
                return Err(Error::malformed(WHAT, format!("{count}-byte length")));
            }
            let mut bytes = [0; 8];
            input.read_exact(&mut bytes[8 - count..])?;
            u64::from_be_bytes(bytes)
        }
    };
    Ok(len)
}

/// Reads an element with the given tag and returns its contents.
fn element(input: &mut impl Read, tag: u8) -> Result<Vec<u8>> {
    let len = expect(input, tag)?;
    if len > MAX_ELEMENT_LEN {
        return Err(Error::malformed(WHAT, format!("{len}-byte element with tag {tag:#04x}")));
    }
    let mut contents = vec![0; len as usize];
    input.read_exact(&mut contents)?;
    Ok(contents)
}

fn object_identifier(input: &mut impl Read) -> Result<ObjectIdentifier> {
    let contents = element(input, OID)?;
    ObjectIdentifier::from_bytes(&contents)
        .map_err(|_| Error::malformed(WHAT, "invalid object identifier"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{self, LengthForm};

    fn decrypt(message: &[u8], key: &DecryptionKey) -> Result<Vec<u8>> {
        let mut plaintext = Vec::new();
        Envelope::open(message, key)?.decrypt_to(&mut plaintext)?;
        Ok(plaintext)
    }

    #[test]
    fn round_trips_with_minimal_and_fixed_width_lengths() {
        let key = testutil::key();
        for len in [0, 1, 15, 16, 17, CHUNK_LEN - 1, CHUNK_LEN, CHUNK_LEN + 100] {
            let plaintext: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            for form in [LengthForm::Minimal, LengthForm::FourBytes] {
                let message = testutil::envelope(&plaintext, form);
                assert_eq!(decrypt(&message, key).unwrap(), plaintext, "{len} bytes, {form:?}");
            }
        }
    }

    #[test]
    fn wrong_key_is_detected() {
        let message = testutil::envelope(b"secret", LengthForm::Minimal);
        assert!(matches!(decrypt(&message, testutil::other_key()), Err(Error::WrongKey)));
    }

    #[test]
    fn corrupt_padding_is_detected() {
        assert!(matches!(strip_padding(&[1, 2, 3, 0]), Err(Error::Padding)));
        assert!(matches!(strip_padding(&[1, 2, 3, 2]), Err(Error::Padding)));
        assert!(matches!(strip_padding(&[1, 2, 2, 2]), Ok([1, 2])));
        assert!(matches!(strip_padding(&[17; 16]), Err(Error::Padding)));
    }

    #[test]
    fn truncated_ciphertext_is_an_error() {
        let message = testutil::envelope(&[7; 100], LengthForm::Minimal);
        let text = String::from_utf8(message).unwrap();
        let truncated = &text[..text.len() - 40];
        assert!(matches!(decrypt(truncated.as_bytes(), testutil::key()), Err(Error::Io(_))));
    }

    #[test]
    fn rejects_other_messages() {
        let signed = testutil::signed_message("[S]\n");
        assert!(matches!(decrypt(&signed, testutil::key()), Err(Error::Malformed { .. })));
    }

    #[test]
    fn length_forms() {
        assert_eq!(expect(&mut &[0x30, 0x05][..], SEQUENCE).unwrap(), 5);
        assert_eq!(
            expect(&mut &[0x30, 0x84, 0x03, 0x8f, 0xc1, 0xe5][..], SEQUENCE).unwrap(),
            0x038f_c1e5
        );
        assert!(expect(&mut &[0x30, 0x80][..], SEQUENCE).is_err());
        assert!(expect(&mut &[0x31, 0x01][..], SEQUENCE).is_err());
    }
}
