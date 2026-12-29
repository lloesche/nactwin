//! BCCMD, the BlueCore command protocol on BCSP channel 2: the host reads and sets the
//! Bluetooth core's variables (build, chip version, persistent store keys) and resets it.
//!
//! A message is a sequence of little-endian 16-bit words: type (GETREQ, GETRESP, SETREQ),
//! length in words, sequence number, variable id, status, then the variable's value. The chip
//! answers every request with a GETRESP that repeats it with the status and, for a GETREQ, the
//! value; a reset is carried out instead of answered.

use std::collections::BTreeMap;
use std::fmt;

const GETREQ: u16 = 0x0000;
const GETRESP: u16 = 0x0001;
const SETREQ: u16 = 0x0002;
/// Words before the value.
const HEADER_WORDS: usize = 5;

/// Status words.
mod status {
    pub const OK: u16 = 0;
    pub const NO_SUCH_VARID: u16 = 1;
    pub const NO_VALUE: u16 = 3;
    pub const BAD_REQUEST: u16 = 4;
}

/// Variable ids.
pub mod varid {
    pub const COLD_RESET: u16 = 0x4001;
    pub const WARM_RESET: u16 = 0x4002;
    pub const BUILD_ID: u16 = 0x2819;
    pub const CHIP_VERSION: u16 = 0x281A;
    pub const CHIP_REVISION: u16 = 0x281B;
    pub const INTERFACE_VERSION: u16 = 0x2825;
    /// The chip's analogue version, which the host's transport manager reads first.
    pub const ANALOGUE_VERSION: u16 = 0x2836;
    pub const PS_SIZE: u16 = 0x3006;
    pub const PS_CLEAR: u16 = 0x4818;
    /// Enables or disables the ACCMD audio-subsystem relay; the chip confirms readiness via HQ.
    pub const ACCMD_RELAY_ENABLE: u16 = 0x487E;
    /// HQ indication sent on BCSP channel 3 once `ACCMD_RELAY_ENABLE` has taken effect.
    pub const HQ_RELAY_ENABLE_READY: u16 = 0x0804;
    /// A persistent store key: key, length in words, stores, value.
    pub const PS: u16 = 0x7003;
}

/// The Bluetooth core's identity, as BCCMD reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub build_id: u16,
    pub chip_version: u16,
    pub chip_revision: u16,
    pub interface_version: u16,
    pub analogue_version: u16,
}

/// What the core does with a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Send this answer (a GETRESP).
    Answer(Vec<u8>),
    /// Send this answer (a GETRESP) and notify the host of the ACCMD relay state via HQ.
    RelayEnable { answer: Vec<u8>, enabled: bool },
    /// The core resets (no answer).
    Reset,
    /// Not a BCCMD request: dropped.
    Ignored,
}

/// The core's BCCMD side: its identity and persistent store.
#[derive(Debug)]
pub struct Bccmd {
    identity: Identity,
    /// Persistent store keys set since power-up.
    store: BTreeMap<u16, Vec<u16>>,
}

impl Bccmd {
    pub fn new(identity: Identity) -> Self {
        Self { identity, store: BTreeMap::new() }
    }

    /// Answers a message from the host.
    pub fn request(&mut self, message: &[u8]) -> Outcome {
        let Some(mut words) = words(message) else { return Outcome::Ignored };
        if words.len() < HEADER_WORDS || !matches!(words[0], GETREQ | SETREQ) {
            return Outcome::Ignored;
        }
        let (kind, varid) = (words[0], words[3]);
        if matches!(varid, varid::COLD_RESET | varid::WARM_RESET) && kind == SETREQ {
            return Outcome::Reset;
        }
        let value = &mut words[HEADER_WORDS..];
        let mut relay_enable = None;
        let status = match (kind, varid) {
            (GETREQ, varid::BUILD_ID) => fill(value, &[self.identity.build_id]),
            (GETREQ, varid::CHIP_VERSION) => fill(value, &[self.identity.chip_version]),
            (GETREQ, varid::CHIP_REVISION) => fill(value, &[self.identity.chip_revision]),
            (GETREQ, varid::INTERFACE_VERSION) => fill(value, &[self.identity.interface_version]),
            (GETREQ, varid::ANALOGUE_VERSION) => fill(value, &[self.identity.analogue_version]),
            (_, varid::PS) => self.persistent_store(kind, value),
            (GETREQ, varid::PS_SIZE) => match value.first().and_then(|key| self.store.get(key)) {
                Some(stored) => fill(&mut value[1..], &[stored.len() as u16]),
                None => status::NO_VALUE,
            },
            (SETREQ, varid::PS_CLEAR) => match value.first() {
                Some(key) => {
                    self.store.remove(key);
                    status::OK
                }
                None => status::BAD_REQUEST,
            },
            (SETREQ, varid::ACCMD_RELAY_ENABLE) => match value.first() {
                Some(&flag) => {
                    relay_enable = Some(flag != 0);
                    status::OK
                }
                None => status::BAD_REQUEST,
            },
            _ => status::NO_SUCH_VARID,
        };
        words[0] = GETRESP;
        words[4] = status;
        let answer = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        match relay_enable {
            Some(enabled) => Outcome::RelayEnable { answer, enabled },
            None => Outcome::Answer(answer),
        }
    }

    /// A PS request's value is key, length, stores, data: a set keeps the data, a get returns
    /// what was set.
    fn persistent_store(&mut self, kind: u16, value: &mut [u16]) -> u16 {
        let [key, length, _stores, data @ ..] = value else { return status::BAD_REQUEST };
        let length = usize::from(*length).min(data.len());
        if kind == SETREQ {
            self.store.insert(*key, data[..length].to_vec());
            return status::OK;
        }
        match self.store.get(key) {
            Some(stored) => fill(&mut data[..length], stored),
            None => status::NO_VALUE,
        }
    }
}

/// Writes `value` into the request's value words, as far as they reach.
fn fill(words: &mut [u16], value: &[u16]) -> u16 {
    if words.len() < value.len() {
        return status::BAD_REQUEST;
    }
    words[..value.len()].copy_from_slice(value);
    status::OK
}

/// Encodes a chip-initiated HQ indication (BCSP channel 3), which uses the same 16-bit
/// little-endian word header as BCCMD: type (`GETREQ`), word length, sequence number, varid,
/// status (`0`), followed by `payload`.
pub fn hq_indication(seq: u16, varid: u16, payload: &[u16]) -> Vec<u8> {
    let length = (HEADER_WORDS + payload.len()) as u16;
    [GETREQ, length, seq, varid, status::OK]
        .into_iter()
        .chain(payload.iter().copied())
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn words(message: &[u8]) -> Option<Vec<u16>> {
    let (pairs, []) = message.as_chunks::<2>() else { return None };
    Some(pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect())
}

/// A BCCMD message as the log shows it: type, variable and status.
pub struct Describe<'a>(pub &'a [u8]);

impl fmt::Display for Describe<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match words(self.0).as_deref() {
            Some([kind, _, seq, varid, status, ..]) => {
                let kind = match *kind {
                    GETREQ => "GETREQ",
                    GETRESP => "GETRESP",
                    SETREQ => "SETREQ",
                    _ => "?",
                };
                write!(f, "BCCMD {kind} #{seq} varid {varid:#06x} status {status}")
            }
            _ => write!(f, "BCCMD (malformed, {} bytes)", self.0.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY: Identity = Identity {
        build_id: 0x1234,
        chip_version: 0x4422,
        chip_revision: 0x22,
        interface_version: 1,
        analogue_version: 0x22,
    };

    fn message(words: &[u16]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn answer(bccmd: &mut Bccmd, request: &[u16]) -> Vec<u16> {
        match bccmd.request(&message(request)) {
            Outcome::Answer(bytes) => words(&bytes).unwrap(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_build_id_is_read() {
        let mut bccmd = Bccmd::new(IDENTITY);
        let response = answer(&mut bccmd, &[GETREQ, 9, 7, varid::BUILD_ID, 0, 0, 0, 0, 0]);
        assert_eq!(response, [GETRESP, 9, 7, varid::BUILD_ID, status::OK, 0x1234, 0, 0, 0]);
        let response = answer(&mut bccmd, &[GETREQ, 9, 8, varid::ANALOGUE_VERSION, 0, 0, 0, 0, 0]);
        assert_eq!(response, [GETRESP, 9, 8, varid::ANALOGUE_VERSION, status::OK, 0x22, 0, 0, 0]);
    }

    #[test]
    fn persistent_store_keys_read_back_what_was_set() {
        let mut bccmd = Bccmd::new(IDENTITY);
        let get = [GETREQ, 9, 1, varid::PS, 0, 0x01FE, 1, 0, 0];
        assert_eq!(answer(&mut bccmd, &get)[4], status::NO_VALUE);
        let set = [SETREQ, 9, 2, varid::PS, 0, 0x01FE, 1, 0, 0x01A8];
        assert_eq!(answer(&mut bccmd, &set)[..5], [GETRESP, 9, 2, varid::PS, status::OK]);
        assert_eq!(answer(&mut bccmd, &get)[4..], [status::OK, 0x01FE, 1, 0, 0x01A8]);
        let size = [GETREQ, 9, 3, varid::PS_SIZE, 0, 0x01FE, 0, 0, 0];
        assert_eq!(answer(&mut bccmd, &size)[5..7], [0x01FE, 1]);
    }

    #[test]
    fn unknown_variables_are_refused_and_resets_carried_out() {
        let mut bccmd = Bccmd::new(IDENTITY);
        assert_eq!(
            answer(&mut bccmd, &[GETREQ, 9, 1, 0x6666, 0, 0, 0, 0, 0])[4],
            status::NO_SUCH_VARID
        );
        let reset = message(&[SETREQ, 9, 2, varid::WARM_RESET, 0, 0, 0, 0, 0]);
        assert_eq!(bccmd.request(&reset), Outcome::Reset);
        assert_eq!(bccmd.request(&[1, 2, 3]), Outcome::Ignored);
    }

    #[test]
    fn messages_are_described() {
        let text = Describe(&message(&[GETREQ, 9, 4, varid::CHIP_VERSION, 0])).to_string();
        assert_eq!(text, "BCCMD GETREQ #4 varid 0x281a status 0");
    }

    #[test]
    fn relay_enable_and_hq_indication_are_encoded() {
        let mut bccmd = Bccmd::new(IDENTITY);
        assert_eq!(
            bccmd.request(&message(&[SETREQ, 6, 3, varid::ACCMD_RELAY_ENABLE, 0, 1])),
            Outcome::RelayEnable {
                answer: message(&[GETRESP, 6, 3, varid::ACCMD_RELAY_ENABLE, status::OK, 1]),
                enabled: true,
            }
        );
        assert_eq!(
            answer(&mut bccmd, &[SETREQ, 5, 4, varid::ACCMD_RELAY_ENABLE, 0])[4],
            status::BAD_REQUEST
        );
        assert_eq!(
            words(&hq_indication(7, 0x0804, &[1])).unwrap(),
            [GETREQ, 6, 7, 0x0804, status::OK, 1]
        );
    }
}
