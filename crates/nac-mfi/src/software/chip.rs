//! The coprocessor's registers, as the firmware uses them.
//!
//! The first byte of a write selects a register, and the bytes after it go into that register and
//! on into the next ones. A read starts at the register selected last, in the same transfer or an
//! earlier one: the firmware's library writes and reads in separate transfers.

use nac_i2c::{Device, Nack};

use super::identity::Identity;
use crate::host::Chip;

/// Versions and the device number (registers 0 to 4), then the error code.
const DEVICE: u8 = 0x00;
const ERROR: u8 = 0x05;
const CONTROL_STATUS: u8 = 0x10;
const SIGNATURE_LENGTH: u8 = 0x11;
const SIGNATURE: u8 = 0x12;
const CHALLENGE_LENGTH: u8 = 0x20;
const CHALLENGE: u8 = 0x21;
const CERTIFICATE_LENGTH: u8 = 0x30;
/// The certificate's first page; each page is a register of its own.
const CERTIFICATE: u8 = 0x31;
const LAST_CERTIFICATE_PAGE: u8 = 0x3f;
const PAGE: usize = 128;

/// The longest certificate the pages hold.
pub(super) const MAX_CERTIFICATE: usize = (LAST_CERTIFICATE_PAGE - CERTIFICATE + 1) as usize * PAGE;
const MAX_CHALLENGE: usize = 128;

/// Written to [`CONTROL_STATUS`]: sign the challenge.
const SIGN: u8 = 1;
/// Read from [`CONTROL_STATUS`]: the signature is ready, or the last command failed.
const SIGNED: u8 = 0x10;
const FAILED: u8 = 0x80;

/// The error codes the software chip reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorCode {
    None = 0,
    RegisterNotWritable = 2,
    ChallengeLength = 4,
    Signing = 6,
}

/// An authentication coprocessor in software, of the generation its identity's key belongs to.
pub struct SoftwareChip {
    identity: Identity,
    state: State,
    held: bool,
}

/// What a reset clears.
struct State {
    register: u8,
    status: u8,
    error: ErrorCode,
    challenge_length: [u8; 2],
    challenge: Vec<u8>,
    signature: Vec<u8>,
}

impl State {
    const RESET: Self = Self {
        register: DEVICE,
        status: 0,
        error: ErrorCode::None,
        challenge_length: [0; 2],
        challenge: Vec::new(),
        signature: Vec::new(),
    };
}

impl SoftwareChip {
    pub fn new(identity: Identity) -> Self {
        Self { identity, state: State::RESET, held: false }
    }

    /// The registers from `first` on, as far as they are one block.
    fn block(&self, first: u8) -> Vec<u8> {
        let State { status, error, challenge_length, challenge, signature, .. } = &self.state;
        let certificate = self.identity.certificate().pkcs7();
        let length = |bytes: &[u8]| (bytes.len() as u16).to_be_bytes();
        match first {
            DEVICE..=ERROR => {
                let major = self.identity.key().protocol_major();
                // The chip's versions as the two generations are known to report them; the
                // firmware only checks that the device number isn't all ones.
                let device = if major == 3 { 7 } else { 5 };
                let fields: [&[u8]; 6] =
                    [&[device], &[1], &[major], &[0], &[0, 0, major, 0], &[*error as u8]];
                fields[usize::from(first)..].concat()
            }
            CONTROL_STATUS => vec![*status],
            SIGNATURE_LENGTH => [&length(signature), signature.as_slice()].concat(),
            SIGNATURE => signature.clone(),
            CHALLENGE_LENGTH => [challenge_length, challenge.as_slice()].concat(),
            CHALLENGE => challenge.clone(),
            CERTIFICATE_LENGTH => [&length(certificate), certificate].concat(),
            CERTIFICATE..=LAST_CERTIFICATE_PAGE => {
                let start = usize::from(first - CERTIFICATE) * PAGE;
                certificate.get(start..).unwrap_or_default().to_vec()
            }
            _ => Vec::new(),
        }
    }

    /// Writes `data`, not empty, from `register` on.
    fn store(&mut self, register: u8, data: &[u8]) {
        match register {
            CONTROL_STATUS if data[0] == SIGN => self.sign(),
            CONTROL_STATUS => {}
            CHALLENGE_LENGTH => {
                let (length, challenge) = data.split_at(data.len().min(2));
                self.state.challenge_length[..length.len()].copy_from_slice(length);
                if !challenge.is_empty() {
                    self.store(CHALLENGE, challenge);
                }
            }
            CHALLENGE => self.state.challenge = data[..data.len().min(MAX_CHALLENGE)].to_vec(),
            _ => self.state.error = ErrorCode::RegisterNotWritable,
        }
    }

    fn sign(&mut self) {
        let state = &mut self.state;
        let length = usize::from(u16::from_be_bytes(state.challenge_length));
        let result = match state.challenge.get(..length) {
            Some(challenge) if length > 0 => {
                self.identity.key().sign(challenge).ok_or(ErrorCode::Signing)
            }
            _ => Err(ErrorCode::ChallengeLength),
        };
        (state.signature, state.status, state.error) = match result {
            Ok(signature) => (signature, SIGNED, ErrorCode::None),
            Err(error) => (Vec::new(), FAILED, error),
        };
    }
}

impl Device for SoftwareChip {
    fn write(&mut self, data: &[u8]) -> Result<(), Nack> {
        if self.held {
            return Err(Nack);
        }
        if let Some((&register, data)) = data.split_first() {
            self.state.register = register;
            if !data.is_empty() {
                self.store(register, data);
            }
        }
        Ok(())
    }

    /// Bytes past the end of the register's block read as zero.
    fn read(&mut self, buf: &mut [u8]) -> Result<(), Nack> {
        if self.held {
            return Err(Nack);
        }
        let block = self.block(self.state.register);
        let filled = block.len().min(buf.len());
        buf[..filled].copy_from_slice(&block[..filled]);
        buf[filled..].fill(0);
        Ok(())
    }
}

impl Chip for SoftwareChip {
    fn hold_reset(&mut self, held: bool) {
        if held {
            self.state = State::RESET;
        }
        self.held = held;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::software::testing::{self, Throwaway};

    /// Reads `len` bytes from `register` as the firmware does, in two transfers.
    fn read(chip: &mut SoftwareChip, register: u8, len: usize) -> Vec<u8> {
        chip.write(&[register]).unwrap();
        chip.stop();
        let mut buf = vec![0xff; len];
        chip.read(&mut buf).unwrap();
        chip.stop();
        buf
    }

    /// Has the chip sign as the firmware does and returns the signature.
    fn sign(chip: &mut SoftwareChip, challenge: &[u8]) -> Vec<u8> {
        let length = (challenge.len() as u16).to_be_bytes();
        chip.write(&[&[CHALLENGE_LENGTH], &length[..], challenge].concat()).unwrap();
        chip.write(&[CONTROL_STATUS, SIGN]).unwrap();
        assert_eq!(read(chip, CONTROL_STATUS, 1), [SIGNED]);
        let length = read(chip, SIGNATURE_LENGTH, 2);
        read(chip, SIGNATURE, usize::from(u16::from_be_bytes([length[0], length[1]])))
    }

    fn certificate(chip: &mut SoftwareChip) -> Vec<u8> {
        let length = read(chip, CERTIFICATE_LENGTH, 2);
        let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
        let pages = length.div_ceil(PAGE);
        (0..pages)
            .flat_map(|page| read(chip, CERTIFICATE + page as u8, PAGE.min(length - page * PAGE)))
            .collect()
    }

    fn check(throwaway: &Throwaway, major: u8, signature_length: usize) {
        let mut chip = SoftwareChip::new(throwaway.identity());
        let device = read(&mut chip, DEVICE, 10);
        assert_eq!(device[2], major);
        assert_ne!(device[4..8], [0xff; 4]);
        assert_eq!(certificate(&mut chip), throwaway.pkcs7);
        // The phone's challenge to the newer generation, and a SHA-1 digest.
        for challenge in [&[0x5a; 32][..], &[0xa5; 20]] {
            let signature = sign(&mut chip, challenge);
            assert_eq!(signature.len(), signature_length);
            assert!(throwaway.verifies(challenge, &signature));
            assert!(!throwaway.verifies(&[0; 32], &signature));
        }
    }

    #[test]
    fn an_ec_identity_makes_a_chip_of_the_newer_generation() {
        check(&testing::ec(), 3, 64);
    }

    #[test]
    fn an_rsa_identity_makes_a_chip_of_the_older_generation() {
        check(&testing::rsa(), 2, 128);
    }

    #[test]
    fn commands_that_cannot_be_carried_out_set_the_error_code() {
        let mut chip = SoftwareChip::new(testing::ec().identity());
        chip.write(&[CONTROL_STATUS, SIGN]).unwrap();
        assert_eq!(read(&mut chip, CONTROL_STATUS, 1), [FAILED], "no challenge");
        assert_eq!(read(&mut chip, ERROR, 1), [ErrorCode::ChallengeLength as u8]);
        chip.write(&[CHALLENGE_LENGTH, 0, 32, 1, 2]).unwrap();
        chip.write(&[CONTROL_STATUS, SIGN]).unwrap();
        assert_eq!(read(&mut chip, CONTROL_STATUS, 1), [FAILED], "a short challenge");
        chip.write(&[CHALLENGE_LENGTH, 0, 2, 1, 2]).unwrap();
        chip.write(&[CONTROL_STATUS, SIGN]).unwrap();
        assert_eq!(read(&mut chip, ERROR, 1), [ErrorCode::Signing as u8], "too weak a digest");
        assert_eq!(read(&mut chip, SIGNATURE_LENGTH, 2), [0, 0]);
        sign(&mut chip, &[1; 32]);
        assert_eq!(read(&mut chip, ERROR, 1), [ErrorCode::None as u8]);
        chip.write(&[CERTIFICATE, 0]).unwrap();
        assert_eq!(read(&mut chip, ERROR, 1), [ErrorCode::RegisterNotWritable as u8]);
    }

    #[test]
    fn the_chip_is_silent_in_reset_and_starts_afresh() {
        let mut chip = SoftwareChip::new(testing::ec().identity());
        sign(&mut chip, &[1; 32]);
        chip.hold_reset(true);
        assert_eq!(chip.write(&[DEVICE]), Err(Nack));
        assert_eq!(chip.read(&mut [0]), Err(Nack));
        chip.hold_reset(false);
        assert_eq!(read(&mut chip, CONTROL_STATUS, 1), [0]);
        assert_eq!(read(&mut chip, SIGNATURE_LENGTH, 2), [0, 0]);
    }
}
