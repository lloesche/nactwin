//! The gadget link: the USB cable between the head unit in its device role and the host.
//!
//! For wired CarPlay the unit becomes a USB device. In the guest its gadget sits on a virtual
//! device controller that speaks USB/IP over a socket; the guest daemon `nac-usbd` joins that
//! socket to a virtio serial port, and the host's end of the port is the gadget's USB host. A
//! virtio port has no connections of its own, so the USB/IP bytes travel in frames that say which
//! connection of the gadget they belong to:
//!
//! - [`Frame::Connected`]: the unit has the device role and its gadget is connected (guest to
//!   host). It starts a new session: a fresh USB/IP conversation with an unconfigured device;
//! - [`Frame::Data`]: USB/IP bytes of a session (`USBIP_CMD_*` to the guest, `USBIP_RET_*` back).
//!   Those of a session that has ended are dropped;
//! - [`Frame::Disconnected`]: the unit took the device role back, or its gadget is gone (guest to
//!   host).
//!
//! The host pulls the cable by closing its end of the port. A frame is its kind (one byte), the
//! session and the payload's length (little-endian `u32` each), and the payload.

/// The size of a frame's header.
const HEADER: usize = 9;
/// The longest payload of one frame.
pub const MAX_PAYLOAD: usize = 64 * 1024;

const CONNECTED: u8 = 1;
const DISCONNECTED: u8 = 2;
const DATA: u8 = 3;

/// One frame of the gadget link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    Connected { session: u32 },
    Disconnected { session: u32 },
    Data { session: u32, bytes: Vec<u8> },
}

/// The stream isn't frames of the gadget link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a gadget link frame (kind {kind}, {length} bytes)")]
pub struct FrameError {
    kind: u8,
    length: u32,
}

impl Frame {
    /// The frame's bytes on the link, without a payload's.
    fn header(kind: u8, session: u32, length: usize) -> [u8; HEADER] {
        let mut header = [0; HEADER];
        header[0] = kind;
        header[1..5].copy_from_slice(&session.to_le_bytes());
        header[5..].copy_from_slice(&(length as u32).to_le_bytes());
        header
    }

    /// The frame that says a session starts.
    pub fn connected(session: u32) -> Vec<u8> {
        Self::header(CONNECTED, session, 0).to_vec()
    }

    /// The frame that says a session has ended.
    pub fn disconnected(session: u32) -> Vec<u8> {
        Self::header(DISCONNECTED, session, 0).to_vec()
    }

    /// The frames that carry `bytes`, as many as they need.
    pub fn data(session: u32, bytes: &[u8]) -> Vec<u8> {
        bytes
            .chunks(MAX_PAYLOAD)
            .flat_map(|chunk| [&Self::header(DATA, session, chunk.len())[..], chunk].concat())
            .collect()
    }
}

/// Cuts a byte stream into frames.
#[derive(Debug, Default)]
pub struct Splitter {
    pending: Vec<u8>,
}

impl Splitter {
    /// Adds received bytes; returns the frames they complete. After an error the stream can't be
    /// followed any more.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Frame>, FrameError> {
        self.pending.extend_from_slice(bytes);
        let mut frames = Vec::new();
        let mut rest = &self.pending[..];
        while let Some((header, body)) = rest.split_first_chunk::<HEADER>() {
            let [kind, s0, s1, s2, s3, l0, l1, l2, l3] = *header;
            let session = u32::from_le_bytes([s0, s1, s2, s3]);
            let length = u32::from_le_bytes([l0, l1, l2, l3]);
            let limit = if kind == DATA { MAX_PAYLOAD } else { 0 };
            if !(CONNECTED..=DATA).contains(&kind) || length as usize > limit {
                return Err(FrameError { kind, length });
            }
            let Some((payload, after)) = body.split_at_checked(length as usize) else { break };
            frames.push(match kind {
                CONNECTED => Frame::Connected { session },
                DISCONNECTED => Frame::Disconnected { session },
                _ => Frame::Data { session, bytes: payload.to_vec() },
            });
            rest = after;
        }
        let consumed = self.pending.len() - rest.len();
        self.pending.drain(..consumed);
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_survive_any_cut_of_the_stream() {
        let long = vec![7; MAX_PAYLOAD + 1];
        let stream = [
            Frame::connected(3),
            Frame::data(3, b"urb"),
            Frame::data(3, &long),
            Frame::disconnected(3),
        ]
        .concat();
        let expected = [
            Frame::Connected { session: 3 },
            Frame::Data { session: 3, bytes: b"urb".to_vec() },
            Frame::Data { session: 3, bytes: vec![7; MAX_PAYLOAD] },
            Frame::Data { session: 3, bytes: vec![7] },
            Frame::Disconnected { session: 3 },
        ];
        for size in [1, 5, HEADER, 4096, stream.len()] {
            let mut splitter = Splitter::default();
            let frames: Vec<_> =
                stream.chunks(size).flat_map(|chunk| splitter.push(chunk).unwrap()).collect();
            assert_eq!(frames, expected, "cut every {size} bytes");
        }
    }

    #[test]
    fn a_stream_that_isnt_frames_is_an_error() {
        assert!(Splitter::default().push(&[9; HEADER]).is_err());
        let mut too_long = Frame::header(DATA, 1, MAX_PAYLOAD + 1);
        assert!(Splitter::default().push(&too_long).is_err());
        too_long = Frame::header(CONNECTED, 1, 1);
        assert!(Splitter::default().push(&too_long).is_err());
    }
}
