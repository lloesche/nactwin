//! The iPhone's side of the bridge: a USB device that is told to be a CarPlay phone.
//!
//! An iPhone that remains a USB device offers what CarPlay needs, its multiplexor and network
//! functions, in configurations it only has after a vendor request. The request makes it leave the
//! bus and come back. It has them until its port is reset or it is unplugged, so whatever takes it
//! over then has to leave the port alone.

use std::fmt;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::Duration;

use nac_link::usb_descriptor::Configuration;
use nac_link::usbip::{self, ClientError, NO_DEVICE, UsbIpError};
use nac_link::{Deadline, Stop};

use crate::host::{UsbDevice, UsbError};
use crate::ncm::NcmFunction;
use crate::requests::CARPLAY_MODE;
use crate::usbmux::MuxInterface;
use crate::{Error, FOREVER};

const IMPORT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the iPhone may take to come back, and the host to have it ready to be used.
const RETURN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long it may take to leave the bus, and to answer before: usually a second, but six were seen. A
/// server may wait nearly as long before it says that the iPhone stays.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(12);
const INTERVAL: Duration = Duration::from_millis(200);

/// The class, subclass and protocol of an interface an iPhone has only in its CarPlay mode. Since
/// iOS 17 it offers the multiplexor and network functions outside that mode too: the login works
/// there, but CarPlay never starts.
const CARPLAY_MODE_INTERFACE: (u8, u8, u8) = (0xff, 0xfd, 0x01);

/// Where an iPhone is found: on a USB/IP server, by its bus id there.
#[derive(Clone)]
pub struct PhoneAddress {
    pub server: SocketAddr,
    /// May be a secret between the server and us.
    pub bus_id: String,
}

impl fmt::Debug for PhoneAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhoneAddress").field("server", &self.server).finish_non_exhaustive()
    }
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
    /// The one for CarPlay, its first. The other one is for computers that use its connection:
    /// bringing that up makes it a personal hotspot.
    pub network: NcmFunction,
}

impl Phone {
    /// Takes the iPhone and has it offer CarPlay's functions, configured.
    ///
    /// It is asked for its CarPlay mode each time, also if it is in it: after a session that its host
    /// has ended, an iPhone may stay in that mode and take a new session, but never start CarPlay.
    pub fn for_carplay(address: &PhoneAddress, stop: &Stop) -> Result<(Self, Functions), Error> {
        let phone = Self::import_when_free(address, stop)?;
        let deadline = Deadline::after(LEAVE_TIMEOUT).with_stop(stop);
        match phone.device.start_control(CARPLAY_MODE, Vec::new()).wait(LEAVE_TIMEOUT) {
            Err(UsbError::Stalled) => return Err(phone.reason(Error::ModeRefused)),
            // It may be gone before its answer is through.
            Ok(Some(_)) | Err(UsbError::Gone) => {
                while !phone.device.is_gone() && deadline.sleep(INTERVAL).is_ok() {}
            }
            Ok(None) | Err(_) => {}
        }
        if !phone.device.is_gone() {
            log::warn!("iPhone: it doesn't react to the request for its CarPlay mode");
            let functions = phone.configure()?.ok_or(Error::ModeIgnored)?;
            return Ok((phone, functions));
        }
        drop(phone);
        let phone = Self::import_when_free(address, stop)?;
        let functions = phone.configure()?.ok_or(Error::ModeLost)?;
        Ok((phone, functions))
    }

    /// Why the bridge can't go on with the iPhone after `err`: if it has left the bus, that is,
    /// unless its last word was final.
    pub fn reason(&self, err: Error) -> Error {
        if !err.is_final() && self.device.has_left() { Error::PhoneGone } else { err }
    }

    /// Takes the iPhone as soon as the server has it to give: it may be on its way back to the
    /// bus, or just given back. One the server doesn't have in time is unplugged; any other
    /// refusal is an error.
    fn import_when_free(address: &PhoneAddress, stop: &Stop) -> Result<Self, Error> {
        let deadline = Deadline::after(RETURN_TIMEOUT).with_stop(stop);
        loop {
            match Self::import(address, stop) {
                Err(Error::Import(err)) => {
                    log::debug!("iPhone: not there yet: {err}");
                    let absent =
                        matches!(err, ClientError::Protocol(UsbIpError::ImportRefused(NO_DEVICE)));
                    deadline
                        .sleep(INTERVAL)
                        .map_err(|_| if absent { Error::PhoneGone } else { Error::Import(err) })?;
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

    /// Sets the configuration with CarPlay's functions, if the iPhone has it: of several, the last
    /// with the interface of its CarPlay mode.
    fn configure(&self) -> Result<Option<Functions>, Error> {
        self.set_carplay_configuration().map_err(|err| self.reason(err.into()))
    }

    fn set_carplay_configuration(&self) -> Result<Option<Functions>, UsbError> {
        let usable = |configuration: Configuration| {
            let mux = MuxInterface::find(&configuration)?;
            let network = NcmFunction::all(&configuration).into_iter().next()?;
            Some((configuration, Functions { mux, network }))
        };
        let found = self.device.configurations()?.into_iter().filter_map(usable);
        let Some((configuration, functions)) = found.max_by_key(|(it, _)| is_carplay_mode(it))
        else {
            return Ok(None);
        };
        if !is_carplay_mode(&configuration) {
            log::warn!("iPhone: it isn't in its CarPlay mode, and CarPlay won't start");
        }
        self.device.set_configuration(configuration.value)?;
        Ok(Some(functions))
    }
}

fn is_carplay_mode(configuration: &Configuration) -> bool {
    let mut interfaces = configuration.interfaces.values();
    interfaces.any(|it| (it.class, it.subclass, it.protocol) == CARPLAY_MODE_INTERFACE)
}
