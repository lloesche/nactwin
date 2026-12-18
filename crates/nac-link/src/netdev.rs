//! Ethernet frames over a QEMU `stream` netdev: each frame preceded by its length, a 32-bit
//! big-endian number. The host's end of an emulated network link (the telematics box's, the
//! factory's) reads and writes them on the stream QEMU serves.

/// The largest frame accepted from the stream.
const MAX_STREAM_FRAME: usize = 65_536;

/// Splits the netdev stream into frames.
#[derive(Debug, Default)]
pub struct FrameBuffer {
    bytes: Vec<u8>,
}

/// A frame length the stream can't carry: the stream is out of step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("netdev stream frame of {0} bytes")]
pub struct BadFrame(pub usize);

impl FrameBuffer {
    pub fn extend(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// The next complete frame, if there is one.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, BadFrame> {
        if self.bytes.len() < 4 {
            return Ok(None);
        }
        let length = u32::from_be_bytes(self.bytes[..4].try_into().expect("four bytes")) as usize;
        if length == 0 || length > MAX_STREAM_FRAME {
            return Err(BadFrame(length));
        }
        if self.bytes.len() < 4 + length {
            return Ok(None);
        }
        let frame = self.bytes[4..4 + length].to_vec();
        self.bytes.drain(..4 + length);
        Ok(Some(frame))
    }
}

/// A frame as the stream carries it.
pub fn stream_frame(frame: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4 + frame.len());
    bytes.extend((frame.len() as u32).to_be_bytes());
    bytes.extend_from_slice(frame);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stream_carries_length_prefixed_frames() {
        let mut buffer = FrameBuffer::default();
        let mut bytes = stream_frame(&[1, 2, 3]);
        bytes.extend(stream_frame(&[4]));
        buffer.extend(&bytes[..5]);
        assert_eq!(buffer.next_frame(), Ok(None));
        buffer.extend(&bytes[5..]);
        assert_eq!(buffer.next_frame(), Ok(Some(vec![1, 2, 3])));
        assert_eq!(buffer.next_frame(), Ok(Some(vec![4])));
        assert_eq!(buffer.next_frame(), Ok(None));
        buffer.extend(&[0, 0, 0, 0]);
        assert_eq!(buffer.next_frame(), Err(BadFrame(0)));
    }
}
