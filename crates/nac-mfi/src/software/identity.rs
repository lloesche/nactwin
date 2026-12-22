//! The user's own identity: a private key and the certificate for it.

use std::fmt;

use der::asn1::ObjectIdentifier;
use der::{Decode, Reader, SliceReader, Tag, TagNumber, Tagged, asn1::AnyRef};
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use rsa::pkcs1::DecodeRsaPublicKey;
use rsa::pkcs8::{DecodePrivateKey, PrivateKeyInfo};
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use spki::SubjectPublicKeyInfoRef;

use super::chip::MAX_CERTIFICATE;

/// PKCS#7's `signedData`, what a certificate file holds.
const SIGNED_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2");
/// The key size of the older generation, whose signature register holds 128 bytes.
const RSA_BITS: usize = 1024;

/// Why a file, or a pair of them, is no identity. The messages never contain key material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("the private key is neither an EC P-256 key nor an RSA key of 1024 bits")]
    UnsupportedKey,
    #[error("the PKCS#7 file holds no readable certificate")]
    NoCertificate,
    #[error("the certificate is {0} bytes long, more than the chip's {MAX_CERTIFICATE}")]
    CertificateTooLong(usize),
    #[error("the private key and the certificate don't belong together")]
    Mismatch,
}

/// One of an identity's two files.
#[derive(Debug, Clone)]
pub enum IdentityFile {
    Key(PrivateKey),
    Certificate(Certificate),
}

impl IdentityFile {
    /// Recognises a file by its content; `None` if it is neither a PKCS#8 private key nor a
    /// PKCS#7 file (both DER).
    pub fn recognise(bytes: &[u8]) -> Option<Result<Self, IdentityError>> {
        if PrivateKeyInfo::try_from(bytes).is_ok() {
            Some(PrivateKey::from_pkcs8(bytes).map(Self::Key))
        } else if is_signed_data(bytes) {
            Some(Certificate::from_pkcs7(bytes).map(Self::Certificate))
        } else {
            None
        }
    }
}

/// The private key. It is wiped from memory when dropped, and prints as its kind only.
#[derive(Clone)]
pub struct PrivateKey(Key);

#[derive(Clone)]
enum Key {
    P256(SigningKey),
    Rsa(Box<RsaPrivateKey>),
}

impl PrivateKey {
    /// Reads a PKCS#8 key (DER).
    pub fn from_pkcs8(der: &[u8]) -> Result<Self, IdentityError> {
        if let Ok(key) = SigningKey::from_pkcs8_der(der) {
            return Ok(Self(Key::P256(key)));
        }
        RsaPrivateKey::from_pkcs8_der(der)
            .ok()
            .filter(|key| key.n().bits() == RSA_BITS)
            .map(|key| Self(Key::Rsa(Box::new(key))))
            .ok_or(IdentityError::UnsupportedKey)
    }

    /// The major version of the authentication protocol that chips with such a key speak.
    pub fn protocol_major(&self) -> u8 {
        match self.0 {
            Key::P256(_) => 3,
            Key::Rsa(_) => 2,
        }
    }

    /// Signs `digest` as it is: ECDSA's `r` and `s`, 32 bytes each, or RSA with PKCS#1 v1.5
    /// padding and no digest algorithm named. `None` for a digest the key can't sign.
    pub fn sign(&self, digest: &[u8]) -> Option<Vec<u8>> {
        match &self.0 {
            Key::P256(key) => {
                let signature: Signature = key.sign_prehash(digest).ok()?;
                Some(signature.to_vec())
            }
            Key::Rsa(key) => key.sign(Pkcs1v15Sign::new_unprefixed(), digest).ok(),
        }
    }

    /// Whether `public_key`, as a certificate holds it, belongs to this key.
    fn matches(&self, public_key: &[u8]) -> bool {
        match &self.0 {
            Key::P256(key) => {
                VerifyingKey::from_sec1_bytes(public_key).is_ok_and(|it| it == *key.verifying_key())
            }
            Key::Rsa(key) => RsaPublicKey::from_pkcs1_der(public_key)
                .is_ok_and(|public| public == key.to_public_key()),
        }
    }
}

/// The key's kind.
impl fmt::Display for PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            Key::P256(_) => "EC P-256",
            Key::Rsa(_) => "RSA 1024",
        })
    }
}

impl fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PrivateKey({self})")
    }
}

/// The certificate, in the PKCS#7 file the chip hands out as it is.
#[derive(Debug, Clone)]
pub struct Certificate {
    pkcs7: Vec<u8>,
    /// The public keys of the certificates in it.
    public_keys: Vec<Vec<u8>>,
}

impl Certificate {
    /// Reads a PKCS#7 file (DER) with one or more certificates.
    pub fn from_pkcs7(der: &[u8]) -> Result<Self, IdentityError> {
        if der.len() > MAX_CERTIFICATE {
            return Err(IdentityError::CertificateTooLong(der.len()));
        }
        let public_keys = public_keys(der).map_err(|_| IdentityError::NoCertificate)?;
        if public_keys.is_empty() {
            return Err(IdentityError::NoCertificate);
        }
        Ok(Self { pkcs7: der.to_vec(), public_keys })
    }

    pub fn pkcs7(&self) -> &[u8] {
        &self.pkcs7
    }
}

/// A private key with its certificate.
#[derive(Debug, Clone)]
pub struct Identity {
    key: PrivateKey,
    certificate: Certificate,
}

impl Identity {
    /// Puts the two together, if they belong together.
    pub fn new(key: PrivateKey, certificate: Certificate) -> Result<Self, IdentityError> {
        if certificate.public_keys.iter().any(|public_key| key.matches(public_key)) {
            Ok(Self { key, certificate })
        } else {
            Err(IdentityError::Mismatch)
        }
    }

    pub fn key(&self) -> &PrivateKey {
        &self.key
    }

    pub fn certificate(&self) -> &Certificate {
        &self.certificate
    }
}

fn is_signed_data(der: &[u8]) -> bool {
    signed_data(der).is_ok()
}

/// The fields of the `SignedData` in a PKCS#7 file.
fn signed_data(der: &[u8]) -> der::Result<Vec<AnyRef<'_>>> {
    let content_info = elements(AnyRef::from_der(der)?.value())?;
    let [content_type, content] = content_info[..] else {
        return Err(Tag::Sequence.length_error());
    };
    if content_type.decode_as::<ObjectIdentifier>()? != SIGNED_DATA {
        return Err(Tag::ObjectIdentifier.value_error());
    }
    elements(AnyRef::from_der(content.value())?.value())
}

/// The public keys of the certificates in a PKCS#7 file. Only the structure down to them is read,
/// not the names, dates and extensions, which accessory certificates needn't have in the form
/// a strict X.509 parser asks for.
fn public_keys(der: &[u8]) -> der::Result<Vec<Vec<u8>>> {
    let Some(certificates) = signed_data(der)?.into_iter().find(is_context_0) else {
        return Ok(Vec::new());
    };
    elements(certificates.value())?.into_iter().map(public_key).collect()
}

/// The public key of an X.509 certificate.
fn public_key(certificate: AnyRef<'_>) -> der::Result<Vec<u8>> {
    // serial number, signature algorithm, issuer, validity, subject; then the public key
    const FIELDS_BEFORE: usize = 5;
    let missing = || Tag::Sequence.length_error();
    let signed = *elements(certificate.value())?.first().ok_or_else(missing)?;
    let fields = elements(signed.value())?;
    let version = usize::from(fields.first().is_some_and(is_context_0));
    let info: SubjectPublicKeyInfoRef<'_> =
        fields.get(version + FIELDS_BEFORE).ok_or_else(missing)?.decode_as()?;
    Ok(info.subject_public_key.raw_bytes().to_vec())
}

fn is_context_0(element: &AnyRef<'_>) -> bool {
    element.tag() == Tag::ContextSpecific { constructed: true, number: TagNumber::N0 }
}

/// The elements a constructed value consists of.
fn elements(value: &[u8]) -> der::Result<Vec<AnyRef<'_>>> {
    let mut reader = SliceReader::new(value)?;
    let mut elements = Vec::new();
    while !reader.is_finished() {
        elements.push(reader.decode()?);
    }
    Ok(elements)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::software::testing;

    #[test]
    fn files_are_recognised_by_their_content() {
        for throwaway in [testing::ec(), testing::rsa()] {
            let recognise = |bytes| IdentityFile::recognise(bytes);
            assert!(matches!(recognise(&throwaway.pkcs8), Some(Ok(IdentityFile::Key(_)))));
            assert!(matches!(recognise(&throwaway.pkcs7), Some(Ok(IdentityFile::Certificate(_)))));
            assert!(recognise(&throwaway.pkcs8[1..]).is_none());
        }
        assert!(IdentityFile::recognise(b"").is_none());
        assert!(IdentityFile::recognise(b"some text").is_none());
        // a SEQUENCE of something else
        assert!(IdentityFile::recognise(&[0x30, 3, 2, 1, 0]).is_none());
    }

    #[test]
    fn only_a_key_and_its_own_certificate_make_an_identity() {
        let (ours, other, rsa) = (testing::ec(), testing::ec(), testing::rsa());
        let identity = |key: &[u8], certificate: &[u8]| {
            Identity::new(
                PrivateKey::from_pkcs8(key).unwrap(),
                Certificate::from_pkcs7(certificate).unwrap(),
            )
        };
        assert!(identity(&ours.pkcs8, &ours.pkcs7).is_ok());
        assert!(identity(&rsa.pkcs8, &rsa.pkcs7).is_ok());
        for certificate in [&other.pkcs7, &rsa.pkcs7] {
            let err = identity(&ours.pkcs8, certificate).unwrap_err();
            assert_eq!(err, IdentityError::Mismatch);
        }
    }

    #[test]
    fn certificates_the_chip_cannot_hold_are_refused() {
        let empty = testing::pkcs7(&[]);
        assert_eq!(Certificate::from_pkcs7(&empty).unwrap_err(), IdentityError::NoCertificate);
        let long = vec![0; MAX_CERTIFICATE + 1];
        assert_eq!(
            Certificate::from_pkcs7(&long).unwrap_err(),
            IdentityError::CertificateTooLong(long.len())
        );
    }

    #[test]
    fn a_key_prints_as_its_kind_only() {
        let key = PrivateKey::from_pkcs8(&testing::ec().pkcs8).unwrap();
        assert_eq!(format!("{key:?}"), "PrivateKey(EC P-256)");
        let identity = format!("{:?}", testing::rsa().identity());
        assert!(identity.contains("key: PrivateKey(RSA 1024)"), "{identity}");
    }
}
