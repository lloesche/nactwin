//! The firmware's CarPlay library: which file we know, where in it the digest is signed, and the
//! instructions that take that call to us.

use core::ops::Range;

use sha2::{Digest, Sha256};

/// The one file the offsets below belong to: `libNmeCarPlay.so` of firmware 21.08.90.52.
const FILE_SHA256: [u8; 32] = [
    0xaf, 0x41, 0x37, 0x2f, 0x88, 0xef, 0x1f, 0x94, 0x8a, 0xb4, 0x3f, 0x79, 0xfa, 0x54, 0x0d, 0x61,
    0xb5, 0x77, 0x21, 0x6f, 0x08, 0x45, 0xb7, 0x80, 0xb6, 0xa1, 0x7a, 0xb2, 0x39, 0xd5, 0x6f, 0x54,
];
/// Its size.
pub const FILE_SIZE: usize = 1_015_128;

/// `NmeCreateCinemoCarPlay`, which tells where the library is loaded. This and the other offsets
/// are the same in the file and from the load address on.
pub const CREATE: usize = 0xcc20;
/// Has a digest signed: `(digest, its length, &signature, &its length, authentication)`.
pub const SIGNER: usize = 0x5b1ac;
/// The last three instructions of the call of [`SIGNER`]: they set its fourth and fifth argument
/// and call it. [`call`] takes their place.
pub const SIGN_CALL: usize = 0x5a860;

pub const PAGE_SIZE: usize = 0x1000;
/// The memory page [`SIGN_CALL`] is in.
pub const SIGN_CALL_PAGE: Range<usize> = {
    let start = SIGN_CALL & !(PAGE_SIZE - 1);
    start..start + PAGE_SIZE
};

/// Whether `file` is the library we know.
pub fn is_known(file: &[u8]) -> bool {
    file.len() == FILE_SIZE && Sha256::digest(file)[..] == FILE_SHA256
}

/// ARM instructions that call the function at `address`, however far away it is, by way of `ip`:
/// `movw`, `movt`, `blx`.
pub fn call(address: u32) -> [u32; 3] {
    let immediate = |half: u32| (half & 0xf000) << 4 | half & 0x0fff;
    [0xe300_c000 | immediate(address & 0xffff), 0xe340_c000 | immediate(address >> 16), 0xe12f_ff3c]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_known_file_is_accepted() {
        assert!(!is_known(&[]));
        assert!(!is_known(&vec![0; FILE_SIZE]));
    }

    #[test]
    fn a_call_loads_both_halves_of_the_address() {
        assert_eq!(call(0x1234_5678), [0xe305_c678, 0xe341_c234, 0xe12f_ff3c]);
        assert_eq!(call(0xffff_0fff), [0xe300_cfff, 0xe34f_cfff, 0xe12f_ff3c]);
    }

    #[test]
    fn the_replaced_instructions_are_in_one_page() {
        assert!(SIGN_CALL_PAGE.contains(&SIGN_CALL));
        assert!(SIGN_CALL_PAGE.contains(&(SIGN_CALL + size_of_val(&call(0)) - 1)));
        assert!(SIGN_CALL.is_multiple_of(4));
    }
}
