//! What the chip is asked to sign.

use sha2::{Digest, Sha256};

/// A Curve25519 public key.
pub type PublicKey = [u8; 32];

/// How much of the chip's version registers, from register 0 on, [`signs_sha256`] needs: device,
/// firmware, protocol major.
pub const VERSIONS: usize = 3;

/// Whether a chip with these versions signs SHA-256 digests: protocol major 3, an EC identity.
pub fn signs_sha256(versions: [u8; VERSIONS]) -> bool {
    versions[2] == 3
}

/// The digest of the unit's public key followed by the phone's.
pub fn digest(unit: &PublicKey, phone: &PublicKey) -> [u8; 32] {
    Sha256::new().chain_update(unit).chain_update(phone).finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_newer_generation_signs_sha256() {
        assert!(signs_sha256([7, 1, 3]));
        for versions in [[5, 1, 2], [3, 3, 2], [0; 3], [0xff; 3]] {
            assert!(!signs_sha256(versions), "{versions:?}");
        }
    }

    #[test]
    fn the_digest_covers_the_units_key_then_the_phones() {
        let unit = core::array::from_fn(|i| i as u8);
        let phone = core::array::from_fn(|i| 32 + i as u8);
        let both: Vec<u8> = (0..64).collect();
        assert_eq!(digest(&unit, &phone)[..], Sha256::digest(both)[..]);
        assert_ne!(digest(&unit, &phone), digest(&phone, &unit));
    }
}
