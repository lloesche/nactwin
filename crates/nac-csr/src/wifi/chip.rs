//! The chip's Wi-Fi subsystem, UniFi, as its firmware answers HIP signals: idle, with nobody in
//! range. It resets, keeps the MIB values it is given and gives them back, adds and removes
//! virtual interfaces, scans without finding anyone, and confirms what it is asked.
//!
//! The confirms' fields are the driver's `CSR_SIGNAL` members: most carry the virtual interface
//! the request named and a result code.

use std::collections::{BTreeMap, BTreeSet};

use super::hip::{self, Confirm, Signal, id};
use super::mib;

/// The Wi-Fi subsystem's ROM build and the patch the firmware brings for it
/// (`CSR_XXXX666C_subsys1_patch0_fw00002C39.hcf`).
pub const FIRMWARE_BUILD: u32 = 0x666C;
pub const FIRMWARE_PATCH: u32 = 0x2C39;

/// HIP result codes.
mod result {
    pub const SUCCESS: u16 = 0x0000;
    /// A request the chip can't take (here: no virtual interface left).
    pub const REFUSED: u16 = 0x0001;
}

/// The virtual interfaces the chip has, at most.
const VIFS: u16 = 8;

/// The chip's Wi-Fi.
#[derive(Debug)]
pub struct Chip {
    /// The virtual interfaces added.
    vifs: BTreeSet<u16>,
    /// The MIB: each variable's encoded entry, by its PSID.
    mib: BTreeMap<u16, Vec<u8>>,
}

/// A signal from the chip with its bulk data.
pub type Indication = (Signal, [Vec<u8>; 2]);

/// The chip's answer to a signal: its signals, and a line for the log.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub signals: Vec<Indication>,
    pub notice: String,
}

impl Answer {
    /// The request's confirm (the next id) with `fields` and no bulk data.
    fn confirm(request: &Signal, fields: &[&[u8]], notice: impl Into<String>) -> Self {
        Self { signals: vec![indication(request, request.id + 1, fields)], notice: notice.into() }
    }

    /// No signal back.
    fn none(notice: impl Into<String>) -> Self {
        Self { signals: Vec::new(), notice: notice.into() }
    }
}

/// Signal `id` from the request's receiver to its sender, with `fields` and no bulk data.
fn indication(request: &Signal, id: u16, fields: &[&[u8]]) -> Indication {
    (request.answer(id, fields.concat()), [Vec::new(), Vec::new()])
}

impl Default for Chip {
    fn default() -> Self {
        Self::new()
    }
}

impl Chip {
    /// The chip after its reset: the MIB holds the firmware's values.
    pub fn new() -> Self {
        Self { vifs: BTreeSet::new(), mib: rom() }
    }

    /// Takes a signal from the SME, with its bulk data.
    pub fn signal(&mut self, request: &Signal, data: &[Vec<u8>; 2]) -> Answer {
        // Most requests name their virtual interface (or scan, trigger, probe request) first.
        let first = field(request, 0);
        let success = &result::SUCCESS.to_le_bytes();
        match request.id {
            id::MLME_RESET_REQUEST => {
                *self = Self::new();
                Answer::confirm(request, &[success], "reset")
            }
            id::MLME_SET_REQUEST => {
                let entries = mib::entries(&data[0]);
                let notice = format!("MIB set: {}", mib::describe(&entries));
                self.mib.extend(entries.iter().map(|entry| (entry.psid, entry.bytes.to_vec())));
                // No variable failed: no status data.
                Answer::confirm(request, &[&first.to_le_bytes()], notice)
            }
            id::MLME_GET_REQUEST => self.get(request, &data[0]),
            id::MLME_ADD_VIF_REQUEST => match (1..=VIFS).find(|index| !self.vifs.contains(index)) {
                Some(index) => {
                    self.vifs.insert(index);
                    let notice = format!("virtual interface {index} added");
                    Answer::confirm(request, &[&index.to_le_bytes(), success], notice)
                }
                None => {
                    let refused = &result::REFUSED.to_le_bytes();
                    Answer::confirm(
                        request,
                        &[&0u16.to_le_bytes(), refused],
                        "no virtual interface left",
                    )
                }
            },
            id::MLME_DEL_VIF_REQUEST => {
                self.vifs.remove(&first);
                let notice = format!("virtual interface {first} removed");
                Answer::confirm(request, &[&first.to_le_bytes(), success], notice)
            }
            // A scan of empty air: accepted, and done at once, having found nobody.
            id::MLME_ADD_AUTONOMOUS_SCAN_REQUEST => {
                let fields: &[&[u8]] = &[success, &first.to_le_bytes()];
                let mut answer = Answer::confirm(request, fields, format!("scan {first}: nobody"));
                let done = id::MLME_AUTONOMOUS_SCAN_DONE_INDICATION;
                answer.signals.push(indication(request, done, fields));
                answer
            }
            id::MLME_DEL_AUTONOMOUS_SCAN_REQUEST => {
                Answer::confirm(request, &[success, &first.to_le_bytes()], "scan removed")
            }
            // Its id, then the result.
            id::MLME_ADD_PROBE_REQUEST_REQUEST => {
                Answer::confirm(request, &[&first.to_le_bytes(), success], "probe request")
            }
            // No variable failed (no status data); the interface and the trigger's id.
            id::MLME_ADD_TRIGGERED_GET_REQUEST => {
                let trigger = field(request, 2).to_le_bytes();
                Answer::confirm(request, &[&first.to_le_bytes(), &trigger], "trigger added")
            }
            id::MLME_DEL_TRIGGERED_GET_REQUEST => {
                let trigger = field(request, 2).to_le_bytes();
                Answer::confirm(
                    request,
                    &[&first.to_le_bytes(), success, &trigger],
                    "trigger removed",
                )
            }
            // No frame sent: sequence 0.
            id::MLME_GET_KEY_SEQUENCE_REQUEST => {
                Answer::confirm(request, &[&first.to_le_bytes(), success, &[0; 16]], "key sequence")
            }
            // A frame into empty air. Its confirm stays with the driver (the SME takes no
            // MA-PACKET confirm as a HIP indication), and nothing answers the frame.
            id::MA_PACKET_REQUEST => Answer::none("a frame into empty air"),
            id::MLME_TRAFFIC_INFO_REQUEST => Answer::none("traffic information"),
            id => match hip::confirm(id) {
                Some(Confirm::VifResult) => {
                    let notice = format!("virtual interface {first}");
                    Answer::confirm(request, &[&first.to_le_bytes(), success], notice)
                }
                Some(Confirm::Result) => Answer::confirm(request, &[success], ""),
                Some(Confirm::Own) | None => {
                    Answer::none(format!("not answered: {:02x?} {:02x?}", request.fields, data))
                }
            },
        }
    }

    /// MLME-GET: the variables' entries the MIB has as the values, the others' requests as the
    /// status (unknown variables); the virtual interface named.
    fn get(&self, request: &Signal, wanted: &[u8]) -> Answer {
        let wanted = mib::entries(wanted);
        // The values fit one bulk data reference; those that don't are reported as unknown.
        let (mut values, mut missing) = (Vec::new(), Vec::new());
        for entry in &wanted {
            match self.mib.get(&entry.psid) {
                Some(value) if values.len() + value.len() <= usize::from(u16::MAX) => {
                    values.extend_from_slice(value);
                }
                _ => missing.extend_from_slice(entry.bytes),
            }
        }
        let mut notice = format!("MIB get: {}", mib::describe(&wanted));
        if !missing.is_empty() {
            notice += &format!(", unknown: {missing:02x?}");
        }
        let confirm =
            request.answer(id::MLME_GET_CONFIRM, field(request, 0).to_le_bytes().to_vec());
        Answer { signals: vec![(confirm, [values, missing])], notice }
    }
}

/// The request's 16-bit field at byte `at` of its fields, 0 if it has none there.
fn field(request: &Signal, at: usize) -> u16 {
    request.fields.get(at..at + 2).map_or(0, |field| u16::from_le_bytes([field[0], field[1]]))
}

/// What the chip's firmware holds for the variables the SME reads when it takes the chip on (it
/// fails to start without them), as a single-stream 802.11n chip with the firmware's patch
/// reports them. The SME reads the capabilities as fixed-size octet strings: five bytes of basic
/// capabilities (all offered), seven of extended capabilities (20/40 MHz coexistence), up to
/// eight of HT capabilities (the HT capability information the unit's hostapd configuration
/// asks for: 40 MHz, short guard interval at 20 MHz, STBC; A-MPDU parameters), four of
/// supported MCS (0 to 7) and four of RSN capabilities (the ciphers in its first byte: WEP40
/// 0x01, WEP104 0x02, TKIP 0x04, CCMP 0x08, SMS4 0x20; the SME checks a hotspot's against them).
/// The rates are those of 802.11b and g, in units of 500 kbit/s, after their count (the SME
/// skips the first byte, and checks a hotspot's configured rates against the rest, their
/// basic-rate bit cleared).
fn rom() -> BTreeMap<u16, Vec<u8>> {
    use mib::Value::{Octets, Signed, Unsigned};
    let variables: [(u16, mib::Value); 12] = [
        // unifiFirmwarePatchBuildID.
        (0x07E7, Unsigned(FIRMWARE_PATCH)),
        // unifiBasicCapabilities, unifiExtendedCapabilities, unifiHtCapabilities,
        // unifiSupportedMcs, unifiRsnCapabilities.
        (0x07EE, Octets(&[0xFF; 5])),
        (0x07EF, Octets(&[0x01, 0, 0, 0, 0, 0, 0])),
        (0x07F0, Octets(&[0xAE, 0x01, 0x17, 0, 0, 0, 0, 0])),
        (0x07F1, Octets(&[0xFF, 0, 0, 0])),
        (0x07F2, Octets(&[0x2F, 0, 0, 0])),
        // unifiSupportedDataRatesRX.
        (
            0x07F8,
            Octets(&[12, 0x02, 0x04, 0x0B, 0x16, 0x0C, 0x12, 0x18, 0x24, 0x30, 0x48, 0x60, 0x6C]),
        ),
        // unifiWatchdogTimeout, in ms (0xFFFF would ask for core dumps).
        (0x0868, Unsigned(2000)),
        // unifiCoexScheme: none.
        (0x08FC, Unsigned(0)),
        // dot11PowerCapabilityMax and Min, in dBm.
        (0x0070, Signed(20)),
        (0x0071, Signed(0)),
        // dot11RTSThreshold: off.
        (0x0079, Unsigned(2347)),
    ];
    variables.into_iter().map(|(psid, value)| (psid, mib::entry(psid, value))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: u16, fields: &[u8]) -> Signal {
        Signal { id, receiver: 0, sender: 0xC000, fields: fields.to_vec() }
    }

    #[test]
    fn a_reset_is_confirmed() {
        let answer = Chip::new().signal(&request(id::MLME_RESET_REQUEST, &[]), &[vec![], vec![]]);
        let [(confirm, _)] = &answer.signals[..] else { panic!("{answer:?}") };
        assert_eq!(
            (confirm.id, confirm.receiver, &confirm.fields[..]),
            (id::MLME_RESET_CONFIRM, 0xC000, &[0, 0][..])
        );
    }

    #[test]
    fn the_mib_keeps_what_is_set() {
        let mut chip = Chip::new();
        let entry = vec![0x01, 0x10, 0x02, 0x00, 0x05, 0x00];
        let set = chip.signal(&request(id::MLME_SET_REQUEST, &[0, 0]), &[entry.clone(), vec![]]);
        assert_eq!(set.signals[0].1, [Vec::<u8>::new(), vec![]]);
        let get = chip.signal(
            &request(id::MLME_GET_REQUEST, &[0, 0]),
            &[vec![0x01, 0x10, 0x00, 0x00, 0x02, 0x10, 0x00, 0x00], vec![]],
        );
        let [(confirm, [values, missing])] = &get.signals[..] else { panic!() };
        assert_eq!(confirm.id, id::MLME_GET_CONFIRM);
        assert_eq!(values, &entry);
        assert_eq!(missing, &[0x02, 0x10, 0x00, 0x00]);
    }

    #[test]
    fn virtual_interfaces_are_numbered_from_one() {
        let mut chip = Chip::new();
        let add =
            request(id::MLME_ADD_VIF_REQUEST, &[1, 0, 0, 2, 0x5B, 1, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0]);
        let first = chip.signal(&add, &[vec![], vec![]]);
        assert_eq!(first.signals[0].0.fields, [1, 0, 0, 0]);
        let second = chip.signal(&add, &[vec![], vec![]]);
        assert_eq!(second.signals[0].0.fields, [2, 0, 0, 0]);
        let del = chip.signal(&request(id::MLME_DEL_VIF_REQUEST, &[1, 0]), &[vec![], vec![]]);
        assert_eq!(del.signals[0].0.fields, [1, 0, 0, 0]);
        assert_eq!(chip.signal(&add, &[vec![], vec![]]).signals[0].0.fields, [1, 0, 0, 0]);
    }

    #[test]
    fn a_scan_finds_nobody() {
        let answer = Chip::new()
            .signal(&request(id::MLME_ADD_AUTONOMOUS_SCAN_REQUEST, &[7, 0]), &[vec![], vec![]]);
        let ids: Vec<u16> = answer.signals.iter().map(|(signal, _)| signal.id).collect();
        assert_eq!(ids, [0x02A9, id::MLME_AUTONOMOUS_SCAN_DONE_INDICATION]);
        assert_eq!(answer.signals[1].0.fields, [0, 0, 7, 0]);
    }
}
