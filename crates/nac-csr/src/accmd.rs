//! ACCMD, the CSR9300 audio subsystem's control protocol (Kalimba / DSPM), carried over HCI
//! vendor-specific commands (`0xFC00`) and events (`0xFF`) on CSR vendor-specific channel 21.
//!
//! Each packet starts with a channel/fragment byte (`channel = 21`, bit 6 = first fragment,
//! bit 7 = last fragment). Fragments are reassembled until the last fragment arrives; every
//! complete message gets exactly one HCI Vendor-Specific Event (`0xFF`) reply containing three
//! little-endian 16-bit header words (`resp_opid`, `payload_len_bytes`, `seq_no`), `status`,
//! and any result word.
//!
//! Only the control plane is modelled: open handles are tracked so requests for unknown or closed
//! handles fail with `status = 1`, while no audio samples pass through the emulated chip.

use std::collections::BTreeSet;
use std::fmt;

/// HCI opcode for CSR vendor-specific tunnelled commands.
pub const HCI_VENDOR_COMMAND: u16 = 0xFC00;
/// HCI event code for vendor-specific events.
const HCI_VENDOR_EVENT: u8 = 0xFF;

/// CSR vendor-specific channel for ACCMD and its fragment flags.
const CHANNEL: u8 = 21;
const CHANNEL_MASK: u8 = 0x3F;
const FIRST_FRAGMENT: u8 = 0x40;
const LAST_FRAGMENT: u8 = 0x80;
const SINGLE_FRAGMENT: u8 = FIRST_FRAGMENT | LAST_FRAGMENT | CHANNEL;

/// Minimum ACCMD frame length: `opid`, `payload_len_bytes`, and `seq_no`.
const ACCMD_HEADER_BYTES: usize = 6;

/// ACCMD status codes.
///
/// Only `0` is success and `1` is a plain failure; with any other status value the service
/// expects additional reason words to follow.
mod status {
    pub const OK: u16 = 0x0000;
    pub const FAILED: u16 = 0x0001;
}

/// Handle tags expected by Synergy's DSPM and ASM:
/// - Connection: `0x0000 | id`
/// - Stream source: `0x2000 | id`
/// - Operator: `0x4000 | (slot << 6)`, so ASM's `opid + terminal + 0x2000` (source terminal) and
///   `opid + terminal + 0xA000` (sink terminal) land in `0x6000..` and `0xE000..` without
///   colliding with stream endpoints.
/// - Stream sink: `0xA000 | id`
const CONN_TAG: u16 = 0x0000;
const SOURCE_TAG: u16 = 0x2000;
const OPERATOR_TAG: u16 = 0x4000;
const SINK_TAG: u16 = 0xA000;
const TAG_MASK: u16 = 0xE000;
const OPERATOR_SOURCE_TAG: u16 = SOURCE_TAG | OPERATOR_TAG;
const OPERATOR_SINK_TAG: u16 = SINK_TAG | OPERATOR_TAG;
const TERMINAL_MASK: u16 = 0x003F;
const OPERATOR_SLOT_MASK: u16 = 0x007F;
const ID_MASK: u16 = 0x1FFF;

/// ACCMD request opcodes.
mod req {
    pub const STREAM_GET_SOURCE: u16 = 0x0001;
    pub const STREAM_GET_SINK: u16 = 0x0002;
    pub const STREAM_CLOSE_SOURCE: u16 = 0x0003;
    pub const STREAM_CLOSE_SINK: u16 = 0x0004;
    pub const STREAM_CONFIGURE: u16 = 0x0005;
    pub const STREAM_SYNC: u16 = 0x0006;
    pub const STREAM_CONNECT: u16 = 0x0007;
    pub const STREAM_DISCONNECT: u16 = 0x0008;
    pub const OPERATOR_CREATE: u16 = 0x000A;
    pub const OPERATOR_DESTROY: u16 = 0x000B;
    pub const OPERATOR_MESSAGE: u16 = 0x000C;
    pub const OPERATOR_START: u16 = 0x000D;
    pub const OPERATOR_STOP: u16 = 0x000E;
    pub const OPERATOR_RESET: u16 = 0x000F;
}

/// ACCMD response opcodes.
mod resp {
    pub const STREAM_GET_SOURCE: u16 = 0x4001;
    pub const STREAM_GET_SINK: u16 = 0x4002;
    pub const STATUS: u16 = 0x4003;
    pub const STREAM_CONNECT: u16 = 0x4004;
    pub const OPERATOR_CREATE: u16 = 0x4006;
    pub const OPERATOR_DESTROY: u16 = 0x4007;
    pub const OPERATOR_MESSAGE: u16 = 0x4008;
    pub const OPERATOR_START: u16 = 0x4009;
    pub const OPERATOR_STOP: u16 = 0x400A;
    pub const OPERATOR_RESET: u16 = 0x400B;
}

/// Control-plane state for the chip's audio subsystem (ACCMD).
#[derive(Debug)]
pub struct Accmd {
    /// Monotonic counter shared across all handle types (`1..=0x1FFF`).
    next_id: u16,
    /// Open handles (sources, sinks, operators, connections), separated by tag bits.
    open: BTreeSet<u16>,
    /// Reassembly buffer for multi-fragment ACCMD requests.
    fragment: Vec<u8>,
}

impl Default for Accmd {
    fn default() -> Self {
        Self::new()
    }
}

impl Accmd {
    pub fn new() -> Self {
        Self { next_id: 1, open: BTreeSet::new(), fragment: Vec::new() }
    }

    /// Resets audio-subsystem state (on relay disable, power-off, or chip reset).
    pub fn reset(&mut self) {
        self.next_id = 1;
        self.open.clear();
        self.fragment.clear();
    }

    /// Whether `parameters` of an HCI `0xFC00` command targets the ACCMD vendor channel (21).
    pub fn is_channel(parameters: &[u8]) -> bool {
        parameters.first().is_some_and(|&byte| (byte & CHANNEL_MASK) == CHANNEL)
    }

    /// Handles the parameter bytes of an HCI `0xFC00` command targeting ACCMD, returning an HCI
    /// Vendor-Specific Event (`0xFF`) once a complete message has been reassembled.
    pub fn command(&mut self, parameters: &[u8]) -> Option<Vec<u8>> {
        let (&header, body) = parameters.split_first()?;
        if (header & FIRST_FRAGMENT) != 0 {
            self.fragment.clear();
        }
        self.fragment.extend_from_slice(body);
        if (header & LAST_FRAGMENT) == 0 {
            return None;
        }
        let packet = std::mem::take(&mut self.fragment);
        let Some(req) = parse_request(&packet) else {
            let seq = packet.get(4..6).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
            return Some(encode_event(resp::STATUS, seq, &[status::FAILED]));
        };
        let resp_opid = response_opid(req.opid);
        match self.dispatch(&req) {
            Ok(Some(value)) => Some(encode_event(resp_opid, req.seq, &[status::OK, value])),
            Ok(None) => Some(encode_event(resp_opid, req.seq, &[status::OK])),
            Err(()) => Some(encode_event(resp_opid, req.seq, &[status::FAILED])),
        }
    }

    fn dispatch(&mut self, req: &Request) -> Result<Option<u16>, ()> {
        match req.opid {
            req::STREAM_GET_SOURCE if req.args.len() >= 3 => {
                self.open_handle(SOURCE_TAG).map(Some).ok_or(())
            }
            req::STREAM_GET_SINK if req.args.len() >= 3 => {
                self.open_handle(SINK_TAG).map(Some).ok_or(())
            }
            req::STREAM_CLOSE_SOURCE => match req.args.as_slice() {
                [cpid] if self.close_handle(*cpid, SOURCE_TAG) => Ok(None),
                _ => Err(()),
            },
            req::STREAM_CLOSE_SINK => match req.args.as_slice() {
                [cpid] if self.close_handle(*cpid, SINK_TAG) => Ok(None),
                _ => Err(()),
            },
            req::STREAM_CONFIGURE => match req.args.as_slice() {
                [cpid, _, _, _, ..] if self.is_endpoint(*cpid) => Ok(None),
                _ => Err(()),
            },
            req::STREAM_SYNC => match req.args.as_slice() {
                [cpid1, cpid2]
                    if self.is_endpoint(*cpid1) && (*cpid2 == 0 || self.is_endpoint(*cpid2)) =>
                {
                    Ok(None)
                }
                _ => Err(()),
            },
            req::STREAM_CONNECT => match req.args.as_slice() {
                [src, dst] if self.is_source(*src) && self.is_sink(*dst) => {
                    self.open_handle(CONN_TAG).map(Some).ok_or(())
                }
                _ => Err(()),
            },
            req::STREAM_DISCONNECT => match req.args.as_slice() {
                [cid] if self.close_handle(*cid, CONN_TAG) => Ok(None),
                _ => Err(()),
            },
            req::OPERATOR_CREATE if !req.args.is_empty() => {
                self.open_handle(OPERATOR_TAG).map(Some).ok_or(())
            }
            req::OPERATOR_DESTROY => {
                let ops = self.operator_list(&req.args).ok_or(())?;
                for op in ops {
                    self.open.remove(op);
                }
                Ok(None)
            }
            req::OPERATOR_MESSAGE => match req.args.as_slice() {
                [opid, ..] if self.is_operator(*opid) => Ok(None),
                _ => Err(()),
            },
            req::OPERATOR_START | req::OPERATOR_STOP | req::OPERATOR_RESET => {
                self.operator_list(&req.args).map(|_| None).ok_or(())
            }
            _ => Err(()),
        }
    }

    fn open_handle(&mut self, tag: u16) -> Option<u16> {
        let limit = if tag == OPERATOR_TAG { OPERATOR_SLOT_MASK + 1 } else { ID_MASK };
        for _ in 0..limit {
            let id = self.next_id;
            self.next_id = (id % ID_MASK) + 1;
            let handle = if tag == OPERATOR_TAG {
                let slot = id & OPERATOR_SLOT_MASK;
                if slot == 0 {
                    continue;
                }
                OPERATOR_TAG | (slot << 6)
            } else {
                tag | id
            };
            if self.open.insert(handle) {
                return Some(handle);
            }
        }
        None
    }

    fn close_handle(&mut self, id: u16, tag: u16) -> bool {
        (id & TAG_MASK) == tag && self.open.remove(&id)
    }

    fn is_endpoint(&self, id: u16) -> bool {
        matches!(id & TAG_MASK, SOURCE_TAG | SINK_TAG) && self.open.contains(&id)
    }

    fn is_operator(&self, id: u16) -> bool {
        (id & TAG_MASK) == OPERATOR_TAG && self.open.contains(&id)
    }

    fn is_source(&self, id: u16) -> bool {
        match id & TAG_MASK {
            SOURCE_TAG => self.open.contains(&id),
            OPERATOR_SOURCE_TAG => self.is_operator((id - SOURCE_TAG) & !TERMINAL_MASK),
            _ => false,
        }
    }

    fn is_sink(&self, id: u16) -> bool {
        match id & TAG_MASK {
            SINK_TAG => self.open.contains(&id),
            OPERATOR_SINK_TAG => self.is_operator((id - SINK_TAG) & !TERMINAL_MASK),
            _ => false,
        }
    }

    fn operator_list<'a>(&self, args: &'a [u16]) -> Option<&'a [u16]> {
        let (&count, ops) = args.split_first()?;
        if count == 0 || ops.len() != usize::from(count) {
            return None;
        }
        ops.iter().all(|&opid| self.is_operator(opid)).then_some(ops)
    }
}

fn response_opid(opid: u16) -> u16 {
    match opid {
        req::STREAM_GET_SOURCE => resp::STREAM_GET_SOURCE,
        req::STREAM_GET_SINK => resp::STREAM_GET_SINK,
        req::STREAM_CONNECT => resp::STREAM_CONNECT,
        req::OPERATOR_CREATE => resp::OPERATOR_CREATE,
        req::OPERATOR_DESTROY => resp::OPERATOR_DESTROY,
        req::OPERATOR_MESSAGE => resp::OPERATOR_MESSAGE,
        req::OPERATOR_START => resp::OPERATOR_START,
        req::OPERATOR_STOP => resp::OPERATOR_STOP,
        req::OPERATOR_RESET => resp::OPERATOR_RESET,
        _ => resp::STATUS,
    }
}

fn op_name(opid: u16) -> Option<&'static str> {
    Some(match opid {
        req::STREAM_GET_SOURCE => "STREAM_GET_SOURCE",
        req::STREAM_GET_SINK => "STREAM_GET_SINK",
        req::STREAM_CLOSE_SOURCE => "STREAM_CLOSE_SOURCE",
        req::STREAM_CLOSE_SINK => "STREAM_CLOSE_SINK",
        req::STREAM_CONFIGURE => "STREAM_CONFIGURE",
        req::STREAM_SYNC => "STREAM_SYNC",
        req::STREAM_CONNECT => "STREAM_CONNECT",
        req::STREAM_DISCONNECT => "STREAM_DISCONNECT",
        req::OPERATOR_CREATE => "OPERATOR_CREATE",
        req::OPERATOR_DESTROY => "OPERATOR_DESTROY",
        req::OPERATOR_MESSAGE => "OPERATOR_MESSAGE",
        req::OPERATOR_START => "OPERATOR_START",
        req::OPERATOR_STOP => "OPERATOR_STOP",
        req::OPERATOR_RESET => "OPERATOR_RESET",
        _ => return None,
    })
}

/// An ACCMD command as the log shows it: operation, sequence number, and arguments.
pub struct Describe<'a>(pub &'a [u8]);

impl fmt::Display for Describe<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some((&header, payload)) = self.0.split_first() else {
            return write!(f, "ACCMD (empty)");
        };
        if header != SINGLE_FRAGMENT {
            let part = match (header & FIRST_FRAGMENT != 0, header & LAST_FRAGMENT != 0) {
                (true, false) => "first",
                (false, false) => "middle",
                (false, true) => "last",
                (true, true) => "single",
            };
            return write!(f, "ACCMD fragment ({part}, {} bytes)", payload.len());
        }
        match parse_request(payload) {
            Some(req) => write!(f, "ACCMD {req}"),
            None => write!(f, "ACCMD (malformed, {} bytes)", payload.len()),
        }
    }
}

struct Request {
    opid: u16,
    seq: u16,
    args: Vec<u16>,
}

impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match op_name(self.opid) {
            Some(name) => write!(f, "{name} ({:#06x}) seq {}", self.opid, self.seq)?,
            None => write!(f, "opid {:#06x} seq {}", self.opid, self.seq)?,
        }
        if !self.args.is_empty() {
            write!(f, " args [")?;
            for (i, arg) in self.args.iter().enumerate() {
                if i > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{arg:#06x}")?;
            }
            write!(f, "]")?;
        }
        if self.opid == req::STREAM_CONNECT {
            write!(f, " (control only, carries no audio)")?;
        }
        Ok(())
    }
}

fn parse_request(payload: &[u8]) -> Option<Request> {
    if payload.len() < ACCMD_HEADER_BYTES {
        return None;
    }
    let opid = u16::from_le_bytes([payload[0], payload[1]]);
    let body_bytes = usize::from(u16::from_le_bytes([payload[2], payload[3]]));
    let seq = u16::from_le_bytes([payload[4], payload[5]]);
    let body = payload.get(ACCMD_HEADER_BYTES..)?;
    if body.len() != body_bytes {
        return None;
    }
    let (pairs, []) = body.as_chunks::<2>() else { return None };
    let args = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    Some(Request { opid, seq, args })
}

fn encode_event(opid: u16, seq: u16, words: &[u16]) -> Vec<u8> {
    let body_bytes = (words.len() * 2) as u16;
    let param_len = 1 + ACCMD_HEADER_BYTES + words.len() * 2;
    let mut out = Vec::with_capacity(2 + param_len);
    out.push(HCI_VENDOR_EVENT);
    out.push(u8::try_from(param_len).expect("ACCMD response fits an HCI event"));
    out.push(SINGLE_FRAGMENT);
    out.extend_from_slice(&opid.to_le_bytes());
    out.extend_from_slice(&body_bytes.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    for word in words {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(opid: u16, seq: u16, args: &[u16]) -> Vec<u8> {
        let body_bytes = (args.len() * 2) as u16;
        let mut out = Vec::with_capacity(ACCMD_HEADER_BYTES + args.len() * 2);
        out.extend_from_slice(&opid.to_le_bytes());
        out.extend_from_slice(&body_bytes.to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        for arg in args {
            out.extend_from_slice(&arg.to_le_bytes());
        }
        out
    }

    fn req_bytes(opid: u16, seq: u16, args: &[u16]) -> Vec<u8> {
        let mut out = vec![SINGLE_FRAGMENT];
        out.extend_from_slice(&frame(opid, seq, args));
        out
    }

    fn decode(ev: Vec<u8>) -> (u16, u16, Vec<u16>) {
        assert_eq!(ev[0], HCI_VENDOR_EVENT);
        assert_eq!(ev[2], SINGLE_FRAGMENT);
        let resp_opid = u16::from_le_bytes([ev[3], ev[4]]);
        let body_bytes = usize::from(u16::from_le_bytes([ev[5], ev[6]]));
        let resp_seq = u16::from_le_bytes([ev[7], ev[8]]);
        assert_eq!(ev.len(), 9 + body_bytes);
        let words = ev[9..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        (resp_opid, resp_seq, words)
    }

    fn send(accmd: &mut Accmd, opid: u16, seq: u16, args: &[u16]) -> (u16, u16, Vec<u16>) {
        decode(accmd.command(&req_bytes(opid, seq, args)).expect("event"))
    }

    #[test]
    fn unknown_and_malformed_complete_messages_get_one_failed_answer() {
        let mut accmd = Accmd::new();
        let req = req_bytes(0x0099, 7, &[0x00AA]);
        assert!(Accmd::is_channel(&req));
        let text = Describe(&req).to_string();
        assert!(text.contains("0x0099") && text.contains("0x00aa"), "{text}");
        assert_eq!(decode(accmd.command(&req).unwrap()), (resp::STATUS, 7, vec![status::FAILED]));

        // Malformed complete message (trailing byte) is answered with 0x4003 [FAILED].
        let mut trailing = req_bytes(req::OPERATOR_CREATE, 9, &[0]);
        trailing.push(0xFF);
        assert_eq!(
            decode(accmd.command(&trailing).unwrap()),
            (resp::STATUS, 9, vec![status::FAILED])
        );
        assert_eq!(
            decode(accmd.command(&[SINGLE_FRAGMENT, 0x01, 0x00]).unwrap()),
            (resp::STATUS, 0, vec![status::FAILED])
        );
    }

    #[test]
    fn fragmented_requests_are_reassembled_and_answered_once_on_last_fragment() {
        let mut accmd = Accmd::new();
        let opid = send(&mut accmd, req::OPERATOR_CREATE, 1, &[0]).2[1];
        let full = frame(req::OPERATOR_MESSAGE, 12, &[opid, 0x0010, 0x0020, 0x0030]);
        let (first, rest) = full.split_at(4);
        let (middle, last) = rest.split_at(4);

        let p1 = [&[FIRST_FRAGMENT | CHANNEL][..], first].concat();
        let p2 = [&[CHANNEL][..], middle].concat();
        let p3 = [&[LAST_FRAGMENT | CHANNEL][..], last].concat();
        assert!(Describe(&p1).to_string().contains("first"));
        assert!(Describe(&p2).to_string().contains("middle"));
        assert!(Describe(&p3).to_string().contains("last"));

        assert_eq!(accmd.command(&p1), None);
        assert_eq!(accmd.command(&p2), None);
        assert_eq!(
            decode(accmd.command(&p3).unwrap()),
            (resp::OPERATOR_MESSAGE, 12, vec![status::OK])
        );
    }

    #[test]
    fn stream_lifecycle_validates_open_handles_and_connect_describes_no_audio() {
        let mut accmd = Accmd::new();

        assert_eq!(send(&mut accmd, req::STREAM_CLOSE_SOURCE, 1, &[0x2001]).2, [status::FAILED]);
        assert_eq!(send(&mut accmd, req::STREAM_CLOSE_SINK, 2, &[0xA002]).2, [status::FAILED]);
        assert_eq!(
            send(&mut accmd, req::STREAM_CONFIGURE, 3, &[0x2001, 0x0200, 0x3E80, 0]).2,
            [status::FAILED]
        );
        assert_eq!(send(&mut accmd, req::STREAM_SYNC, 4, &[0x2001, 0xA002]).2, [status::FAILED]);
        assert_eq!(send(&mut accmd, req::STREAM_CONNECT, 5, &[0x2001, 0xA002]).2, [status::FAILED]);
        assert_eq!(send(&mut accmd, req::STREAM_DISCONNECT, 6, &[1]).2, [status::FAILED]);

        let (op, _, w) = send(&mut accmd, req::STREAM_GET_SOURCE, 7, &[2, 0, 0]);
        assert_eq!((op, w[0]), (resp::STREAM_GET_SOURCE, status::OK));
        let src = w[1];
        assert_eq!(src & TAG_MASK, SOURCE_TAG);

        let (op, _, w) = send(&mut accmd, req::STREAM_GET_SINK, 8, &[2, 0, 0]);
        assert_eq!((op, w[0]), (resp::STREAM_GET_SINK, status::OK));
        let snk = w[1];
        assert_eq!(snk & TAG_MASK, SINK_TAG);

        assert_eq!(
            send(&mut accmd, req::STREAM_CONFIGURE, 9, &[src, 0x0200, 0x3E80, 0]).2,
            [status::OK]
        );
        assert_eq!(send(&mut accmd, req::STREAM_SYNC, 10, &[src, snk]).2, [status::OK]);
        assert_eq!(send(&mut accmd, req::STREAM_SYNC, 11, &[src, 0]).2, [status::OK]);

        let connect_req = req_bytes(req::STREAM_CONNECT, 12, &[src, snk]);
        assert!(Describe(&connect_req).to_string().contains("carries no audio"));
        let (op, _, w) = decode(accmd.command(&connect_req).unwrap());
        assert_eq!((op, w[0]), (resp::STREAM_CONNECT, status::OK));
        let cid = w[1];

        assert_eq!(send(&mut accmd, req::STREAM_DISCONNECT, 13, &[cid]).2, [status::OK]);
        assert_eq!(send(&mut accmd, req::STREAM_DISCONNECT, 14, &[cid]).2, [status::FAILED]);
        assert_eq!(send(&mut accmd, req::STREAM_CLOSE_SOURCE, 15, &[src]).2, [status::OK]);
        assert_eq!(send(&mut accmd, req::STREAM_CLOSE_SOURCE, 16, &[src]).2, [status::FAILED]);
        assert_eq!(send(&mut accmd, req::STREAM_CLOSE_SINK, 17, &[snk]).2, [status::OK]);
        assert_eq!(send(&mut accmd, req::STREAM_CLOSE_SINK, 18, &[snk]).2, [status::FAILED]);
    }

    #[test]
    fn operator_lifecycle_and_terminal_connections_are_validated() {
        let mut accmd = Accmd::new();
        let (op, _, w) = send(&mut accmd, req::OPERATOR_CREATE, 1, &[0x0000]);
        assert_eq!((op, w[0]), (resp::OPERATOR_CREATE, status::OK));
        let opid = w[1];
        assert_eq!(opid & TAG_MASK, OPERATOR_TAG);
        assert_eq!(opid & TERMINAL_MASK, 0);

        assert_eq!(send(&mut accmd, req::OPERATOR_MESSAGE, 2, &[opid, 0x0010]).2, [status::OK]);
        assert_eq!(
            send(&mut accmd, req::OPERATOR_MESSAGE, 3, &[0x40C0, 0x0010]).2,
            [status::FAILED]
        );
        assert_eq!(send(&mut accmd, req::OPERATOR_START, 4, &[1, opid]).2, [status::OK]);
        assert_eq!(send(&mut accmd, req::OPERATOR_STOP, 5, &[1, opid]).2, [status::OK]);
        assert_eq!(send(&mut accmd, req::OPERATOR_RESET, 6, &[1, opid]).2, [status::OK]);
        assert_eq!(send(&mut accmd, req::OPERATOR_START, 7, &[1, 0x40C0]).2, [status::FAILED]);

        // ASM forms operator terminals as opid + terminal + 0x2000 (source) / 0xA000 (sink).
        let op_src_term = opid + 1 + SOURCE_TAG;
        let op_snk_term = opid + 2 + SINK_TAG;
        let (_, _, w) = send(&mut accmd, req::STREAM_CONNECT, 8, &[op_src_term, op_snk_term]);
        assert_eq!(w[0], status::OK);
        assert_eq!(send(&mut accmd, req::STREAM_DISCONNECT, 9, &[w[1]]).2, [status::OK]);

        assert_eq!(send(&mut accmd, req::OPERATOR_DESTROY, 10, &[1, opid]).2, [status::OK]);
        assert_eq!(send(&mut accmd, req::OPERATOR_DESTROY, 11, &[1, opid]).2, [status::FAILED]);
        assert_eq!(send(&mut accmd, req::OPERATOR_MESSAGE, 12, &[opid]).2, [status::FAILED]);
        assert_eq!(
            send(&mut accmd, req::STREAM_CONNECT, 13, &[op_src_term, op_snk_term]).2,
            [status::FAILED]
        );
    }

    #[test]
    fn all_127_operator_slots_can_be_allocated_even_across_slot_zero() {
        let mut accmd = Accmd::new();
        accmd.next_id = 128;
        for i in 0..OPERATOR_SLOT_MASK {
            assert_eq!(send(&mut accmd, req::OPERATOR_CREATE, i, &[0]).2[0], status::OK);
        }
        assert_eq!(send(&mut accmd, req::OPERATOR_CREATE, 999, &[0]).2, [status::FAILED]);
    }

    #[test]
    fn reset_clears_open_handles() {
        let mut accmd = Accmd::new();
        let src = send(&mut accmd, req::STREAM_GET_SOURCE, 1, &[2, 0, 0]).2[1];
        let opid = send(&mut accmd, req::OPERATOR_CREATE, 2, &[0]).2[1];
        accmd.reset();
        assert_eq!(send(&mut accmd, req::STREAM_CLOSE_SOURCE, 3, &[src]).2, [status::FAILED]);
        assert_eq!(send(&mut accmd, req::OPERATOR_DESTROY, 4, &[1, opid]).2, [status::FAILED]);
        assert_eq!(
            send(&mut accmd, req::STREAM_GET_SOURCE, 5, &[2, 0, 0]).2,
            [status::OK, SOURCE_TAG | 1]
        );
    }
}
