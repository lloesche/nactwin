//! The USB bridge for wired CarPlay between an iPhone and the emulated head unit.
//!
//! For wired CarPlay the head unit asks the iPhone to switch USB roles, becomes a USB device
//! itself and leaves the bus to the iPhone. A PC's USB port is always the host, so an iPhone on it
//! can't become one. Other CarPlay receivers therefore leave the iPhone a device and use the same
//! two functions the other way round: iAP2, through the iPhone's multiplexor, and the network.
//!
//! The bridge does that with the iPhone and is the USB host of the unit's gadget, and carries both
//! functions' data between them:
//!
//! ```text
//! head unit (guest)                          nac-iphone                      iPhone
//! gadget: iAP2, bulk endpoints  ── gadget ──  iAP2 bytes  ── USB/IP ──  usbmux → lockdown → carkit
//!         network (NCM)             link      Ethernet                  two networks (NCM)
//! ```
//!
//! It starts where the unit has asked for the role switch: until then the iPhone is passed through
//! to the unit like any USB device ([`is_role_switch`] tells when). It neither reads nor answers
//! iAP2 or CarPlay itself: the unit's own software does, with the unit's own authentication.

mod ethernet;
mod host;
mod lockdown;
mod ncm;
mod pairing;
mod phone;
mod requests;
#[cfg(any(test, feature = "testing"))]
pub mod sim;
mod tls;
mod unit;
mod usbmux;

use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use nac_link::Stop;
use nac_link::usb_descriptor::BulkPair;
use nac_link::usbip::ClientError;

use crate::ethernet::{Ethernet, Network};
use crate::host::{Transfer, UsbDevice, lock};
use crate::phone::Phone;
use crate::unit::Unit;
use crate::usbmux::Mux;

pub use host::UsbError;
pub use lockdown::LockdownError;
pub use pairing::PairingStore;
pub use phone::PhoneAddress;
pub use requests::{
    CAPABILITIES, CARPLAY_MODE, ROLE_SWITCH, asks_for_carplay, changes_configurations,
    is_role_switch,
};
pub use usbmux::MUX_INTERFACE;

/// A deadline for what lasts as long as the bridge.
const FOREVER: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);
/// How often a pump that has nothing to do looks whether the bridge has ended.
const POLL: Duration = Duration::from_millis(200);
/// USB's high-speed bulk packet.
const BULK_PACKET: usize = 512;
/// The reads under way at once on an endpoint, so that the next data finds one.
const READS: usize = 8;

/// Why the bridge ended.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the iPhone can't be taken: {0}")]
    Import(ClientError),
    #[error("the iPhone doesn't offer CarPlay over USB")]
    NoCarPlay,
    #[error("the iPhone came back without its CarPlay mode; unplug it and plug it in again")]
    ModeLost,
    #[error("the head unit didn't become a USB device: {0}")]
    NoGadget(io::Error),
    #[error("the head unit is another USB device than for CarPlay")]
    OtherGadget,
    #[error(transparent)]
    Usb(#[from] UsbError),
    #[error(transparent)]
    Lockdown(#[from] LockdownError),
    #[error("the iPhone's connection: {0}")]
    Connection(#[from] io::Error),
    #[error("the head unit ended the connection")]
    UnitGone,
    #[error("the iPhone ended its CarPlay service")]
    ServiceEnded,
    #[error("the iPhone was unplugged")]
    PhoneGone,
}

/// What a bridge connects.
#[derive(Clone, Debug)]
pub struct Route {
    pub phone: PhoneAddress,
    /// The machine's gadget link.
    pub unit: SocketAddr,
    pub pairings: PairingStore,
}

/// Runs the bridge, from the unit's request for the role switch until `stop` is set, which is no
/// error, or one end is gone. `on_connected` is called once both ends are in use. The iPhone is
/// given back when it returns.
pub fn run(route: &Route, stop: &Stop, on_connected: impl FnOnce()) -> Result<(), Error> {
    // Ends both devices' connections with the bridge, however it ends.
    let _ended = StopOnDrop(stop.clone());
    match connect(route, stop) {
        Ok((unit, phone)) => {
            on_connected();
            pump_all(&unit, &phone, stop)
        }
        Err(_) if stop.is_stopped() => Ok(()),
        Err(err) => Err(err),
    }
}

struct StopOnDrop(Stop);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// The iPhone with its services in use.
struct ConnectedPhone {
    phone: Phone,
    carkit: lockdown::CarKit,
    networks: Vec<Network>,
}

fn connect(route: &Route, stop: &Stop) -> Result<(Unit, ConnectedPhone), Error> {
    thread::scope(|scope| {
        // The unit gives its host a few seconds to configure it, fewer than the iPhone needs.
        let unit = scope.spawn(|| Unit::connect(route.unit, stop));
        let phone = connect_phone(route, stop);
        let unit = unit.join().expect("connecting the unit doesn't panic");
        match (unit, phone) {
            (_, Err(Error::PhoneGone)) => Err(Error::PhoneGone),
            // The unit's failure explains more: without it the iPhone is of no use.
            (Err(err), _) | (_, Err(err)) => Err(err),
            (Ok(unit), Ok(phone)) => {
                log::info!("iPhone: the head unit's USB gadget is configured");
                Ok((unit, phone))
            }
        }
    })
}

fn connect_phone(route: &Route, stop: &Stop) -> Result<ConnectedPhone, Error> {
    let (phone, functions) = Phone::for_carplay(&route.phone, stop)?;
    let use_services = || -> Result<_, Error> {
        let start = |function| Network::start(&phone.device, function);
        let networks = functions.networks.into_iter().map(start).collect::<Result<_, _>>()?;
        let mux = Mux::open(&phone.device, functions.mux)?;
        let carkit = lockdown::CarKit::open(&mux, &phone.serial, &route.pairings, stop)?;
        Ok((networks, carkit))
    };
    let (networks, carkit) = use_services().map_err(|err| phone.reason(err))?;
    log::info!("iPhone: connected as a CarPlay phone");
    Ok(ConnectedPhone { phone, carkit, networks })
}

/// Carries the data of both functions both ways until one of the pumps ends.
fn pump_all(unit: &Unit, connected: &ConnectedPhone, stop: &Stop) -> Result<(), Error> {
    let ConnectedPhone { phone, carkit, networks } = connected;
    let ethernet = Ethernet::new(&unit.network, networks);
    let first = Mutex::new(None);
    // The first to end ends the others; what they say then is a consequence.
    let run = |pump: &dyn Fn() -> Result<(), Error>| {
        // Also if the pump panics.
        let _ended = StopOnDrop(stop.clone());
        // Whatever failed first, a device that has left is the reason.
        let result = match pump() {
            Err(_) if stop.is_stopped() => Ok(()),
            Err(Error::UnitGone) => Err(Error::UnitGone),
            Err(_) if unit.device.is_gone() => Err(Error::UnitGone),
            Err(err) => Err(phone.reason(err)),
            Ok(()) => Ok(()),
        };
        lock(&first).get_or_insert(result);
    };
    thread::scope(|scope| {
        scope.spawn(|| run(&|| iap_to_phone(&unit.device, unit.iap, carkit, stop)));
        scope.spawn(|| run(&|| iap_to_unit(carkit, &unit.device, unit.iap, stop)));
        scope.spawn(|| run(&|| ethernet.carry_to_phone(stop).map_err(unit_error)));
        for network in 0..networks.len() {
            let (run, ethernet) = (&run, &ethernet);
            scope.spawn(move || run(&|| Ok(ethernet.carry_to_unit(network, stop)?)));
        }
    });
    first.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner()).unwrap_or(Ok(()))
}

fn iap_to_phone(
    unit: &UsbDevice,
    interface: BulkPair,
    carkit: &lockdown::CarKit,
    stop: &Stop,
) -> Result<(), Error> {
    // One packet a read: the unit doesn't mark the end of what it writes if that fills its last
    // packet.
    let mut reads = Reads::new(unit, interface.endpoint_in, BULK_PACKET as u32);
    while !stop.is_stopped() {
        match reads.next() {
            Ok(Some(data)) => carkit.send(&data)?,
            Ok(None) => {}
            Err(err) => return Err(unit_error(err)),
        }
    }
    Ok(())
}

fn iap_to_unit(
    carkit: &lockdown::CarKit,
    unit: &UsbDevice,
    interface: BulkPair,
    stop: &Stop,
) -> Result<(), Error> {
    while !stop.is_stopped() {
        let Some(data) = carkit.receive(POLL)? else { continue };
        if data.is_empty() {
            return Err(Error::ServiceEnded);
        }
        for transfer in ending_transfers(&data) {
            let written = unit.write(interface.endpoint_out, transfer.to_vec());
            while written.wait(POLL).map_err(unit_error)?.is_none() {
                if stop.is_stopped() {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// The gadget going away is how the unit ends the connection.
fn unit_error(err: UsbError) -> Error {
    match err {
        UsbError::Gone => Error::UnitGone,
        err => err.into(),
    }
}

/// `data` cut into transfers that all end with a partial packet, which the unit takes as their
/// end: it reads until it has one.
fn ending_transfers(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let ends = data.len() - usize::from(data.len().is_multiple_of(BULK_PACKET) && !data.is_empty());
    let (most, last) = data.split_at(ends);
    [most, last].into_iter().filter(|transfer| !transfer.is_empty())
}

/// Several reads of an endpoint at once, completing in order.
struct Reads<'a> {
    device: &'a UsbDevice,
    endpoint: u8,
    length: u32,
    under_way: VecDeque<Transfer>,
}

impl<'a> Reads<'a> {
    fn new(device: &'a UsbDevice, endpoint: u8, length: u32) -> Self {
        let under_way = (0..READS).map(|_| device.read(endpoint, length)).collect();
        Self { device, endpoint, length, under_way }
    }

    /// The next data, `None` if none came for a while.
    fn next(&mut self) -> Result<Option<Vec<u8>>, UsbError> {
        let Some(data) = self.under_way[0].wait(POLL)? else { return Ok(None) };
        self.under_way.pop_front();
        self.under_way.push_back(self.device.read(self.endpoint, self.length));
        Ok(Some(data))
    }
}

#[cfg(test)]
mod tests;
