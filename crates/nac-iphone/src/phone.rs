//! The iPhone's side of the bridge: a USB device that is told to be a CarPlay phone.
//!
//! An iPhone that remains a USB device offers what CarPlay needs, its multiplexor and a network
//! function, in configurations it only has after a vendor request. The request makes it leave the
//! bus and come back. It has them until its port is reset or it is unplugged, so whatever takes it
//! over then has to leave the port alone.

use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::Duration;

use nac_link::usbip::{self, ClientError, UsbIpError};
use nac_link::usbredir::Setup;
use nac_link::{Deadline, Stop};

use crate::host::{UsbDevice, UsbError};
use crate::ncm::NcmFunction;
use crate::usbmux::MuxInterface;
use crate::{Error, FOREVER};

/// Asks for the configurations of a phone in a car (request `0x52`, mode 4); one byte comes back.
const CARPLAY_CONFIGURATIONS: Setup =
    Setup { request_type: 0xc0, request: 0x52, value: 0, index: 4, length: 1 };
const IMPORT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the iPhone may take to come back, and the host to have it ready to be used.
const RETURN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long it may take to leave the bus.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);
const INTERVAL: Duration = Duration::from_millis(200);

/// Where an iPhone is found: on a USB/IP server, by its bus id there.
#[derive(Clone, Debug)]
pub struct PhoneAddress {
    pub server: SocketAddr,
    pub bus_id: String,
}

/// An iPhone taken from the USB/IP server. Dropping it gives it back.
pub(crate) struct Phone {
    pub device: UsbDevice,
    pub serial: String,
    connection: TcpStream,
}

impl Drop for Phone {
    fn drop(&mut self) {
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}

/// The CarPlay phone's functions.
pub(crate) struct Functions {
    pub mux: MuxInterface,
    pub network: NcmFunction,
}

impl Phone {
    /// Takes the iPhone and has it offer CarPlay's functions, configured.
    pub fn for_carplay(address: &PhoneAddress, stop: &Stop) -> Result<(Self, Functions), Error> {
        let phone = Self::import_when_free(address, stop)?;
        if let Some(functions) = phone.configure()? {
            return Ok((phone, functions));
        }
        match phone.device.control_in(CARPLAY_CONFIGURATIONS) {
            // It may be gone before its answer is through.
            Ok(_) | Err(UsbError::Gone) => {}
            Err(UsbError::Stalled) => return Err(Error::NoCarPlay),
            Err(err) => return Err(phone.reason(err.into())),
        }
        let deadline = Deadline::after(LEAVE_TIMEOUT).with_stop(stop);
        while !phone.device.is_gone() {
            deadline.sleep(INTERVAL).map_err(|err| Error::Import(err.into()))?;
        }
        drop(phone);
        let phone = Self::import_when_free(address, stop)?;
        let functions = phone.configure()?.ok_or(Error::ModeLost)?;
        Ok((phone, functions))
    }

    /// Why the bridge can't go on with the iPhone after `err`: if it has left the bus, that is.
    pub fn reason(&self, err: Error) -> Error {
        if self.device.has_left() { Error::PhoneGone } else { err }
    }

    /// Takes the iPhone as soon as the server has it to give: it may be on its way back to the
    /// bus, or just given back. One the server doesn't have in time is unplugged.
    fn import_when_free(address: &PhoneAddress, stop: &Stop) -> Result<Self, Error> {
        let deadline = Deadline::after(RETURN_TIMEOUT).with_stop(stop);
        loop {
            match Self::import(address, stop) {
                Err(Error::Import(err)) => {
                    log::debug!("iPhone: not there yet: {err}");
                    let refused =
                        matches!(err, ClientError::Protocol(UsbIpError::ImportRefused(_)));
                    deadline
                        .sleep(INTERVAL)
                        .map_err(|_| if refused { Error::PhoneGone } else { Error::Import(err) })?;
                }
                phone => return phone,
            }
        }
    }

    fn import(address: &PhoneAddress, stop: &Stop) -> Result<Self, Error> {
        let deadline = Deadline::after(IMPORT_TIMEOUT).with_stop(stop);
        let taken = deadline.connect(address.server).map_err(Into::into).and_then(|connection| {
            connection.set_nodelay(true)?;
            let mut io = deadline.io(connection.try_clone()?);
            let id = usbip::import(&mut io, &address.bus_id)?.devid();
            drop(io);
            let always = Deadline::after(FOREVER).with_stop(stop);
            let (reader, writer) = (connection.try_clone()?, connection.try_clone()?);
            Ok((UsbDevice::new(always.io(reader), always.io(writer), id)?, connection))
        });
        let (device, connection) = taken.map_err(Error::Import)?;
        let mut phone = Self { device, connection, serial: String::new() };
        match phone.device.serial_number() {
            Ok(serial) => phone.serial = serial,
            Err(err) => return Err(phone.reason(err.into())),
        }
        Ok(phone)
    }

    /// Sets the configuration with CarPlay's functions, if the iPhone has it. Of several, the last
    /// has the most: the iPhone's own network sharing besides.
    fn configure(&self) -> Result<Option<Functions>, Error> {
        self.set_carplay_configuration().map_err(|err| self.reason(err.into()))
    }

    fn set_carplay_configuration(&self) -> Result<Option<Functions>, UsbError> {
        for configuration in self.device.configurations()?.into_iter().rev() {
            let mux = MuxInterface::find(&configuration);
            if let (Some(mux), Some(network)) = (mux, NcmFunction::find(&configuration)) {
                self.device.set_configuration(configuration.value)?;
                return Ok(Some(Functions { mux, network }));
            }
        }
        Ok(None)
    }
}
