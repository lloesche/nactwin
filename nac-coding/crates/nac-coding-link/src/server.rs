use std::io::{self, Read, Write};

use sha2::{Digest, Sha256};

use crate::frame::{self, kind};
use crate::{Error, Unit};

/// Answers requests with `unit` until `input` ends.
///
/// Nothing is done for a request before all of it is there, and the answer is sent only after it
/// is done, so a connection that breaks never leaves a change half made.
pub fn serve(unit: &mut impl Unit, mut input: impl Read, mut output: impl Write) -> io::Result<()> {
    while let Some(request) = frame::read(&mut input)? {
        match answer(unit, &request, &mut output) {
            Ok(last) => frame::write(&mut output, kind::DONE, &last)?,
            Err(Error::Refused(reason)) => {
                frame::write(&mut output, kind::FAILED, reason.as_bytes())?;
            }
            Err(Error::Connection(err) | Error::Output(err)) => return Err(err),
        }
    }
    Ok(())
}

/// Sends the answer's data and returns the content of its last frame.
fn answer(
    unit: &mut impl Unit,
    request: &frame::Frame,
    output: &mut impl Write,
) -> Result<Vec<u8>, Error> {
    let mut send = |data: &[u8]| frame::write(output, kind::DATA, data);
    match request.kind {
        kind::INFO => {
            let info = unit.info()?;
            for text in [info.firmware, info.coding_table, info.resource_table] {
                send(text.as_bytes()).map_err(Error::Connection)?;
            }
        }
        kind::ZONES => {
            for (zone, bytes) in unit.read_zones()? {
                send(&frame::encode_zone(zone, &bytes)).map_err(Error::Connection)?;
            }
        }
        kind::WRITE => {
            let changes = frame::decode_changes(&request.content).map_err(Error::Connection)?;
            unit.write_zones(&changes)?;
        }
        kind::FLASH => {
            let mut hash = Sha256::new();
            unit.read_flash(&mut |piece| {
                hash.update(piece);
                send(piece)
            })?;
            return Ok(hash.finalize().to_vec());
        }
        _ => return Err(Error::Connection(frame::unexpected())),
    }
    Ok(Vec::new())
}
