//! The unit's side of the bridge: the USB host of the head unit's gadget.
//!
//! In its device role the unit expects the iPhone to be the host. Its gadget has two functions:
//! iAP2 on a pair of bulk endpoints of a vendor interface, and a network function. It is reached
//! over the gadget link ([`nac_link::gadget_link`]) and speaks USB/IP there.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::Duration;

use nac_link::gadget_link::{Frame, Splitter};
use nac_link::usb_descriptor::{BulkPair, Configuration};
use nac_link::{Deadline, Stop};

use crate::host::{UsbDevice, UsbError};
use crate::ncm::NcmFunction;
use crate::{Error, FOREVER};

/// The class, subclass and protocol of the gadget's iAP2 interface.
const IAP_INTERFACE: (u8, u8, u8) = (0xff, 0xf0, 0x00);
/// How long the unit may take to become a USB device once it has asked the iPhone to be the host.
/// It gives the iPhone two seconds to leave first.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The unit's gadget, configured. Dropping it pulls its cable.
pub(crate) struct Unit {
    pub device: UsbDevice,
    /// The bulk endpoints of the gadget's iAP2 interface.
    pub iap: BulkPair,
    /// Not started: the unit announces its CarPlay service as soon as its network is up.
    pub network: NcmFunction,
    connection: TcpStream,
}

impl Drop for Unit {
    fn drop(&mut self) {
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}

fn find_iap(configuration: &Configuration) -> Option<BulkPair> {
    let mut interfaces = configuration.interfaces.values();
    interfaces
        .find(|found| (found.class, found.subclass, found.protocol) == IAP_INTERFACE)?
        .bulk_pair()
}

impl Unit {
    /// Waits for the unit to become a USB device and configures its gadget, as the iPhone would.
    pub fn connect(link: SocketAddr, stop: &Stop) -> Result<Self, Error> {
        let deadline = Deadline::after(CONNECT_TIMEOUT).with_stop(stop);
        let (device, connection) = deadline
            .connect(link)
            .and_then(|connection| {
                connection.set_nodelay(true)?;
                let mut frames = FrameReader {
                    io: deadline.io(connection.try_clone()?),
                    splitter: Splitter::default(),
                    frames: VecDeque::new(),
                };
                let session = loop {
                    if let Frame::Connected { session } = frames.next()? {
                        break session;
                    }
                };
                let always = Deadline::after(FOREVER).with_stop(stop);
                frames.io.set_deadline(always);
                let reader = SessionReader { frames, session, unread: VecDeque::new() };
                let writer = SessionWriter { io: always.io(connection.try_clone()?), session };
                // The unit is the only device behind the link.
                Ok((UsbDevice::new(reader, writer, 0)?, connection))
            })
            .map_err(Error::NoGadget)?;
        // Closes the connection if the gadget turns out to be another one.
        let close = |err: Error| {
            let _ = connection.shutdown(Shutdown::Both);
            err
        };
        let functions = Self::configure(&device).map_err(|err| close(err.into()))?;
        let Some((iap, network)) = functions else {
            return Err(close(Error::OtherGadget));
        };
        Ok(Self { device, iap, network, connection })
    }

    fn configure(device: &UsbDevice) -> Result<Option<(BulkPair, NcmFunction)>, UsbError> {
        for configuration in device.configurations()? {
            let iap = find_iap(&configuration);
            let network = NcmFunction::all(&configuration).into_iter().next();
            if let (Some(iap), Some(network)) = (iap, network) {
                device.set_configuration(configuration.value)?;
                return Ok(Some((iap, network)));
            }
        }
        Ok(None)
    }
}

/// The frames the guest sends.
struct FrameReader<R> {
    io: R,
    splitter: Splitter,
    frames: VecDeque<Frame>,
}

impl<R: Read> FrameReader<R> {
    fn next(&mut self) -> io::Result<Frame> {
        loop {
            if let Some(frame) = self.frames.pop_front() {
                return Ok(frame);
            }
            let mut buffer = [0; 16 * 1024];
            let read = self.io.read(&mut buffer)?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.frames.extend(self.splitter.push(&buffer[..read]).map_err(io::Error::other)?);
        }
    }
}

/// The gadget's USB/IP bytes in one session: they end with it.
struct SessionReader<R> {
    frames: FrameReader<R>,
    session: u32,
    unread: VecDeque<u8>,
}

impl<R: Read> Read for SessionReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.unread.is_empty() {
            match self.frames.next()? {
                Frame::Data { session, bytes } if session == self.session => {
                    self.unread = bytes.into();
                }
                Frame::Data { .. } => {}
                // The unit is a host again, or a device anew.
                Frame::Connected { .. } | Frame::Disconnected { .. } => return Ok(0),
            }
        }
        self.unread.read(buffer)
    }
}

struct SessionWriter<W> {
    io: W,
    session: u32,
}

impl<W: Write> Write for SessionWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.io.write_all(&Frame::data(self.session, bytes))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.io.flush()
    }
}
