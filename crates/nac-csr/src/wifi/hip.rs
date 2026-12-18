//! HIP signals, UniFi's host interface protocol between its driver and its firmware, as the SME
//! packs them: the signal's id, its receiver's and sender's process ids, then its fields, each
//! 16-bit field and enumeration little-endian; the first two fields are the references to the
//! signal's bulk data (a slot number and a length each).
//!
//! The ids and fields are the driver's (`CSR_SIGNAL` and its members in `unifi_sdio.ko`'s debug
//! information).

use super::wire::{Reader, TooLong, Truncated, Writer};

/// Signal ids. A request's confirm is the next id.
pub mod id {
    pub const MA_PACKET_REQUEST: u16 = 0x0110;
    pub const MLME_RESET_REQUEST: u16 = 0x0200;
    pub const MLME_RESET_CONFIRM: u16 = 0x0201;
    pub const MLME_GET_REQUEST: u16 = 0x0204;
    pub const MLME_GET_CONFIRM: u16 = 0x0205;
    pub const MLME_SET_REQUEST: u16 = 0x0208;
    pub const MLME_ADD_AUTONOMOUS_SCAN_REQUEST: u16 = 0x02A8;
    pub const MLME_DEL_AUTONOMOUS_SCAN_REQUEST: u16 = 0x02AC;
    pub const MLME_AUTONOMOUS_SCAN_DONE_INDICATION: u16 = 0x02DB;
    pub const MLME_ADD_TRIGGERED_GET_REQUEST: u16 = 0x02DC;
    pub const MLME_DEL_TRIGGERED_GET_REQUEST: u16 = 0x02E0;
    pub const MLME_DEL_VIF_REQUEST: u16 = 0x0338;
    pub const MLME_GET_KEY_SEQUENCE_REQUEST: u16 = 0x0340;
    pub const MLME_ADD_VIF_REQUEST: u16 = 0x0414;
    pub const MLME_ADD_PROBE_REQUEST_REQUEST: u16 = 0x0418;
    pub const MLME_TRAFFIC_INFO_REQUEST: u16 = 0x0428;
}

/// The fields a request's confirm carries, where they are the same for many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirm {
    /// The virtual interface the request names (its first field), then a result code.
    VifResult,
    /// A result code alone.
    Result,
    /// Fields of its own (see the chip), or no confirm.
    Own,
}

/// The requests: id, name and what their confirm carries.
const REQUESTS: [(u16, &str, Confirm); 40] = [
    (0x0110, "MA-PACKET", Confirm::Own),
    (0x0114, "MA-PACKET-CANCEL", Confirm::Own),
    (0x0200, "MLME-RESET", Confirm::Own),
    (0x0204, "MLME-GET", Confirm::Own),
    (0x0208, "MLME-SET", Confirm::Own),
    (0x0210, "MLME-POWERMGT", Confirm::Result),
    (0x0244, "MLME-HL-SYNC", Confirm::Own),
    (0x0268, "MLME-SETKEYS", Confirm::VifResult),
    (0x026C, "MLME-DELETEKEYS", Confirm::VifResult),
    (0x0298, "MLME-HL-SYNC-CANCEL", Confirm::Result),
    (0x02A8, "MLME-ADD-AUTONOMOUS-SCAN", Confirm::Own),
    (0x02AC, "MLME-DEL-AUTONOMOUS-SCAN", Confirm::Own),
    (0x02B8, "MLME-SET-PACKET-FILTER", Confirm::VifResult),
    (0x02DC, "MLME-ADD-TRIGGERED-GET", Confirm::Own),
    (0x02E0, "MLME-DEL-TRIGGERED-GET", Confirm::Own),
    (0x0310, "MLME-CONNECT-STATUS", Confirm::VifResult),
    (0x0314, "MLME-MODIFY-BSS-PARAMETER", Confirm::VifResult),
    (0x0318, "MLME-ADD-TEMPLATE", Confirm::VifResult),
    (0x031C, "MLME-CONFIG-QUEUE", Confirm::VifResult),
    (0x0320, "MLME-ADD-TSPEC", Confirm::VifResult),
    (0x0324, "MLME-DEL-TSPEC", Confirm::VifResult),
    (0x0328, "MLME-START-AGGREGATION", Confirm::Own),
    (0x032C, "MLME-STOP-AGGREGATION", Confirm::Own),
    (0x0334, "MLME-START", Confirm::VifResult),
    (0x0338, "MLME-DEL-VIF", Confirm::Own),
    (0x0340, "MLME-GET-KEY-SEQUENCE", Confirm::Own),
    (0x034C, "MLME-SET-CHANNEL", Confirm::VifResult),
    (0x040C, "MLME-ADD-MULTICAST-ADDRESS", Confirm::VifResult),
    (0x0410, "MLME-CONFIG-CHANNELS", Confirm::Result),
    (0x0414, "MLME-ADD-VIF", Confirm::Own),
    (0x0418, "MLME-ADD-PROBE-REQUEST", Confirm::Own),
    (0x0420, "MLME-CANCEL-VIF-TIME", Confirm::VifResult),
    (0x0428, "MLME-TRAFFIC-INFO", Confirm::Own),
    (0x042C, "MLME-CANCEL-PACKET-TRIGGER", Confirm::VifResult),
    (0x0430, "MLME-CANCEL-PRIORITISE-MULTICAST", Confirm::VifResult),
    (0x0434, "MLME-START-TXRMC", Confirm::VifResult),
    (0x0438, "MLME-STOP-TXRMC", Confirm::VifResult),
    (0x0444, "MLME-BEACON-LISTEN-START", Confirm::VifResult),
    (0x0448, "MLME-BEACON-LISTEN-STOP", Confirm::VifResult),
    (0x0808, "DEBUG-GENERIC", Confirm::Own),
];

/// The indications: id and name.
const INDICATIONS: [(u16, &str); 13] = [
    (0x0113, "MA-PACKET"),
    (0x011B, "MA-PACKET-ERROR"),
    (0x011F, "MA-STREAM"),
    (0x0203, "MLME-MIB-ERROR"),
    (0x0287, "MLME-AUTONOMOUS-SCAN-LOSS"),
    (0x028B, "MLME-SYNCHRONISATION"),
    (0x02DB, "MLME-AUTONOMOUS-SCAN-DONE"),
    (0x02E7, "MLME-TRIGGERED-GET"),
    (0x032B, "MLME-BLOCKACK-ERROR"),
    (0x044B, "MLME-SERVICE"),
    (0x044D, "MLME-RADAR"),
    (0x0803, "DEBUG-STRING"),
    (0x080B, "DEBUG-GENERIC"),
];

/// What request `id`'s confirm carries, if `id` is a request.
pub fn confirm(id: u16) -> Option<Confirm> {
    REQUESTS.iter().find(|&&(request, ..)| request == id).map(|&(.., confirm)| confirm)
}

/// The signal's name, for the log.
pub fn name(id: u16) -> String {
    let request = |id: u16| REQUESTS.iter().find(|&&(request, ..)| request == id);
    if let Some((_, name, _)) = request(id) {
        format!("{name}.request")
    } else if let Some((_, name, _)) = request(id.wrapping_sub(1)) {
        format!("{name}.confirm")
    } else if let Some((_, name)) = INDICATIONS.iter().find(|&&(indication, _)| indication == id) {
        format!("{name}.indication")
    } else {
        format!("{id:#06x}")
    }
}

/// A packed signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub id: u16,
    pub receiver: u16,
    pub sender: u16,
    /// The fields after the bulk data references.
    pub fields: Vec<u8>,
}

impl Signal {
    pub fn parse(bytes: &[u8]) -> Result<Self, Truncated> {
        let mut reader = Reader::new(bytes);
        let (id, receiver, sender) = (reader.u16()?, reader.u16()?, reader.u16()?);
        reader.bytes(8)?;
        Ok(Self { id, receiver, sender, fields: reader.rest().to_vec() })
    }

    /// The answer of the chip's process to this request: `id` to the sender, with `fields`.
    pub fn answer(&self, id: u16, fields: Vec<u8>) -> Self {
        Self { id, receiver: self.sender, sender: self.receiver, fields }
    }

    /// The signal packed, its bulk data references giving the data's lengths.
    pub fn encode(&self, data: &[Vec<u8>; 2]) -> Result<Vec<u8>, TooLong> {
        let mut writer = Writer::new().u16(self.id).u16(self.receiver).u16(self.sender);
        for data in data {
            let length = u16::try_from(data.len()).map_err(|_| TooLong(data.len()))?;
            writer = writer.u16(0).u16(length);
        }
        Ok(writer.bytes(&self.fields).finish())
    }

    pub fn name(&self) -> String {
        name(self.id)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn signals_round_trip() {
        let request =
            Signal { id: id::MLME_RESET_REQUEST, receiver: 0x0400, sender: 0xC001, fields: vec![] };
        let bytes = request.encode(&[vec![], vec![]]).unwrap();
        assert_eq!(bytes, [0, 2, 0, 4, 1, 0xC0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(Signal::parse(&bytes), Ok(request.clone()));
        let confirm = request.answer(id::MLME_RESET_CONFIRM, vec![0, 0]);
        assert_eq!(confirm.receiver, 0xC001);
        assert_eq!(confirm.encode(&[vec![1, 2], vec![]]).unwrap()[6..10], [0, 0, 2, 0]);
        assert_eq!(confirm.encode(&[vec![0; 70_000], vec![]]), Err(TooLong(70_000)));
    }

    #[test]
    fn signals_are_named_and_listed_once() {
        assert_eq!(name(id::MLME_RESET_REQUEST), "MLME-RESET.request");
        assert_eq!(name(id::MLME_RESET_CONFIRM), "MLME-RESET.confirm");
        assert_eq!(
            name(id::MLME_AUTONOMOUS_SCAN_DONE_INDICATION),
            "MLME-AUTONOMOUS-SCAN-DONE.indication"
        );
        assert_eq!(name(0x7777), "0x7777");
        let ids = REQUESTS.iter().map(|&(id, ..)| id).chain(INDICATIONS.iter().map(|&(id, _)| id));
        let mut seen = HashSet::new();
        assert!(ids.into_iter().all(|id| seen.insert(id)));
        assert_eq!(confirm(0x0334), Some(Confirm::VifResult));
    }
}
