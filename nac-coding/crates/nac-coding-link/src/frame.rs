//! The byte stream's format: frames of one byte that says what it is, the content's length
//! (big-endian) and the content.

use std::io::{self, Read, Write};

use crate::{Error, ZoneChange};

/// No content is longer; the longest are the unit's tables.
const MAX_LEN: usize = 4 << 20;

/// The kinds of frames. A request is one frame; its answer is any number of [`kind::DATA`] and then
/// [`kind::DONE`] or [`kind::FAILED`].
pub mod kind {
    /// Request: the unit's version and tables. Answer: one frame each.
    pub const INFO: u8 = b'I';
    /// Request: all zones. Answer: one frame each, the zone's number and its bytes.
    pub const ZONES: u8 = b'Z';
    /// Request: change zones, all in one (see [`super::encode_changes`]).
    pub const WRITE: u8 = b'W';
    /// Request: the flash partition. Answer: its pieces; the last frame has its SHA-256.
    pub const FLASH: u8 = b'F';

    pub const DATA: u8 = b'd';
    pub const DONE: u8 = b'o';
    /// The content is the reason.
    pub const FAILED: u8 = b'e';
}

pub struct Frame {
    pub kind: u8,
    pub content: Vec<u8>,
}

pub fn write(output: &mut impl Write, kind: u8, content: &[u8]) -> io::Result<()> {
    let len = u32::try_from(content.len()).map_err(io::Error::other)?;
    output.write_all(&[&[kind], &len.to_be_bytes()[..], content].concat())?;
    output.flush()
}

/// The next frame, or `None` if the stream ended before it.
pub fn read(input: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut kind = [0];
    loop {
        match input.read(&mut kind) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    let mut len = [0; 4];
    input.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_LEN {
        return Err(unexpected());
    }
    let mut content = vec![0; len];
    input.read_exact(&mut content)?;
    Ok(Some(Frame { kind: kind[0], content }))
}

pub fn unexpected() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected data")
}

/// For each change the zone's number and length, then its old and its new bytes.
pub fn encode_changes(changes: &[ZoneChange]) -> Result<Vec<u8>, Error> {
    let mut content = Vec::new();
    for ZoneChange { zone, old, new } in changes {
        let len = u16::try_from(old.len()).ok().filter(|_| old.len() == new.len());
        let len = len.ok_or_else(|| {
            Error::Refused("the new content has another length than the old one".into())
        })?;
        content.extend([&zone.to_be_bytes()[..], &len.to_be_bytes(), old, new].concat());
    }
    Ok(content)
}

pub fn decode_changes(mut content: &[u8]) -> io::Result<Vec<ZoneChange>> {
    let mut changes = Vec::new();
    while !content.is_empty() {
        let (zone, rest) = decode_zone(content)?;
        let (len, rest) = rest.split_first_chunk().ok_or_else(unexpected)?;
        let len = usize::from(u16::from_be_bytes(*len));
        let (old, rest) = rest.split_at_checked(len).ok_or_else(unexpected)?;
        let (new, rest) = rest.split_at_checked(len).ok_or_else(unexpected)?;
        changes.push(ZoneChange { zone, old: old.to_vec(), new: new.to_vec() });
        content = rest;
    }
    Ok(changes)
}

pub fn encode_zone(zone: u16, bytes: &[u8]) -> Vec<u8> {
    [&zone.to_be_bytes()[..], bytes].concat()
}

pub fn decode_zone(content: &[u8]) -> io::Result<(u16, &[u8])> {
    let (zone, bytes) = content.split_first_chunk().ok_or_else(unexpected)?;
    Ok((u16::from_be_bytes(*zone), bytes))
}
