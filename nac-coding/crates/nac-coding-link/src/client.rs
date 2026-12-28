use std::io::{self, Read, Write};

use sha2::{Digest, Sha256};

use crate::frame::{self, kind};
use crate::{Error, Info, Unit, ZoneChange, Zones};

/// A unit reached through a [`serve`](crate::serve) at the other end of a byte stream.
#[derive(Debug)]
pub struct Client<R, W> {
    input: R,
    output: W,
}

impl<R: Read, W: Write> Client<R, W> {
    pub fn new(input: R, output: W) -> Self {
        Self { input, output }
    }

    /// Sends a request, passes the answer's data on, and returns the content of its last frame.
    fn request(
        &mut self,
        request: u8,
        content: &[u8],
        mut data: impl FnMut(Vec<u8>) -> io::Result<()>,
    ) -> Result<Vec<u8>, Error> {
        frame::write(&mut self.output, request, content).map_err(Error::Connection)?;
        loop {
            let answer = frame::read(&mut self.input)
                .and_then(|frame| frame.ok_or_else(|| io::ErrorKind::UnexpectedEof.into()))
                .map_err(Error::Connection)?;
            match answer.kind {
                kind::DATA => data(answer.content).map_err(Error::Connection)?,
                kind::DONE => return Ok(answer.content),
                kind::FAILED => {
                    let reason = String::from_utf8_lossy(&answer.content).into_owned();
                    return Err(Error::Refused(reason));
                }
                _ => return Err(Error::Connection(frame::unexpected())),
            }
        }
    }
}

impl<R: Read, W: Write> Unit for Client<R, W> {
    fn info(&mut self) -> Result<Info, Error> {
        let mut texts = Vec::new();
        self.request(kind::INFO, &[], |data| {
            texts.push(String::from_utf8(data).map_err(|_| frame::unexpected())?);
            Ok(())
        })?;
        let [firmware, coding_table, resource_table] =
            texts.try_into().map_err(|_| Error::Connection(frame::unexpected()))?;
        Ok(Info { firmware, coding_table, resource_table })
    }

    fn read_zones(&mut self) -> Result<Zones, Error> {
        let mut zones = Zones::new();
        self.request(kind::ZONES, &[], |data| {
            let (zone, bytes) = frame::decode_zone(&data)?;
            zones.insert(zone, bytes.to_vec());
            Ok(())
        })?;
        Ok(zones)
    }

    fn write_zones(&mut self, changes: &[ZoneChange]) -> Result<(), Error> {
        self.request(kind::WRITE, &frame::encode_changes(changes)?, |_| Err(frame::unexpected()))?;
        Ok(())
    }

    fn read_flash(&mut self, output: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> Result<(), Error> {
        let mut hash = Sha256::new();
        let mut stored = Ok(());
        let expected = self.request(kind::FLASH, &[], |piece| {
            hash.update(&piece);
            // After a failure the rest still has to be read, or the next answer couldn't be found.
            if stored.is_ok() {
                stored = output(&piece);
            }
            Ok(())
        })?;
        stored.map_err(Error::Output)?;
        if hash.finalize()[..] != expected[..] {
            return Err(Error::Refused("the flash's checksum is wrong after the transfer".into()));
        }
        Ok(())
    }
}
