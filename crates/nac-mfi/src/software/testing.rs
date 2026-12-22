//! Throwaway identities for tests, made at run time.

use p256::PublicKey;
use p256::ecdsa::signature::hazmat::PrehashVerifier;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey};
use rsa::{Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};

use super::identity::{Certificate, Identity, PrivateKey};

/// An identity's two files, as a user would have them, and the public key to check with.
pub struct Throwaway {
    pub pkcs8: Vec<u8>,
    pub pkcs7: Vec<u8>,
    public: Public,
}

enum Public {
    P256(VerifyingKey),
    Rsa(RsaPublicKey),
}

/// A new identity with an EC P-256 key, in PKCS#8's shortest form: without the public key.
pub fn ec() -> Throwaway {
    const EC_PUBLIC_KEY: [u8; 7] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    const P256: [u8; 8] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    let key = SigningKey::random(&mut rand::thread_rng());
    let secret = [element(INTEGER, &[1]), element(OCTET_STRING, &key.to_bytes())].concat();
    let algorithm = [EC_PUBLIC_KEY.as_slice(), &P256].map(|id| element(OBJECT_IDENTIFIER, id));
    let pkcs8 = [
        element(INTEGER, &[0]),
        element(SEQUENCE, &algorithm.concat()),
        element(OCTET_STRING, &element(SEQUENCE, &secret)),
    ];
    let public = *key.verifying_key();
    let public_key = PublicKey::from(public).to_public_key_der().unwrap();
    Throwaway {
        pkcs8: element(SEQUENCE, &pkcs8.concat()),
        pkcs7: pkcs7(&[&certificate(public_key.as_bytes())]),
        public: Public::P256(public),
    }
}

/// A new identity with an RSA key of 1024 bits.
pub fn rsa() -> Throwaway {
    let key = RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap();
    let public = key.to_public_key();
    Throwaway {
        pkcs8: key.to_pkcs8_der().unwrap().as_bytes().to_vec(),
        pkcs7: pkcs7(&[&certificate(public.to_public_key_der().unwrap().as_bytes())]),
        public: Public::Rsa(public),
    }
}

impl Throwaway {
    pub fn identity(&self) -> Identity {
        Identity::new(
            PrivateKey::from_pkcs8(&self.pkcs8).unwrap(),
            Certificate::from_pkcs7(&self.pkcs7).unwrap(),
        )
        .unwrap()
    }

    /// Whether `signature` is this identity's for `digest`.
    pub fn verifies(&self, digest: &[u8], signature: &[u8]) -> bool {
        match &self.public {
            Public::P256(key) => Signature::from_slice(signature)
                .is_ok_and(|signature| key.verify_prehash(digest, &signature).is_ok()),
            Public::Rsa(key) => {
                key.verify(Pkcs1v15Sign::new_unprefixed(), digest, signature).is_ok()
            }
        }
    }
}

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const INTEGER: u8 = 0x02;
const OCTET_STRING: u8 = 0x04;
const OBJECT_IDENTIFIER: u8 = 0x06;
const CONTEXT_0: u8 = 0xa0;

/// A PKCS#7 file with `certificates` and no signature.
pub(super) fn pkcs7(certificates: &[&[u8]]) -> Vec<u8> {
    const DATA: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
    const SIGNED_DATA: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
    let mut fields = vec![
        element(INTEGER, &[1]),
        element(SET, &[]),
        element(SEQUENCE, &element(OBJECT_IDENTIFIER, &DATA)),
    ];
    if !certificates.is_empty() {
        fields.push(element(CONTEXT_0, &certificates.concat()));
    }
    fields.push(element(SET, &[]));
    let signed_data = element(SEQUENCE, &fields.concat());
    let content_type = element(OBJECT_IDENTIFIER, &SIGNED_DATA);
    element(SEQUENCE, &[content_type, element(CONTEXT_0, &signed_data)].concat())
}

/// An X.509 certificate for `public_key` (a `SubjectPublicKeyInfo`), as far as the chip looks into
/// one: its names and dates are empty and nobody signed it.
fn certificate(public_key: &[u8]) -> Vec<u8> {
    let empty = element(SEQUENCE, &[]);
    let version = element(CONTEXT_0, &element(INTEGER, &[2]));
    let serial = element(INTEGER, &[1]);
    let fields = [&version, &serial, &empty, &empty, &empty, &empty, public_key].concat();
    element(SEQUENCE, &[element(SEQUENCE, &fields), empty].concat())
}

/// A DER element.
fn element(tag: u8, value: &[u8]) -> Vec<u8> {
    let length = value.len() as u16;
    let header = match length {
        0..0x80 => vec![tag, length as u8],
        0x80..0x100 => vec![tag, 0x81, length as u8],
        _ => vec![tag, 0x82, (length >> 8) as u8, length as u8],
    };
    [&header, value].concat()
}
