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
//!         network (NCM)             link      Ethernet                  network (NCM)
//! ```
//!
//! Every step until CarPlay runs has a time limit, but for the iPhone's user unlocking it and
//! trusting this computer. Until both ends are in use, those are the limits of the requests to
//! them; from then on the one of [`carplay`]'s attempt. A step that fails or takes too long ends the
//! bridge: it isn't repeated here, as its owner starts all of it afresh, unless [`Error::is_final`].
//!
//! It starts where the unit has asked for the role switch: until then the iPhone is passed through
//! to the unit like any USB device ([`is_role_switch`] tells when). The CarPlay session and the
//! authentication are the unit's own software's; what the bridge changes on the way is in [`carplay`].

mod carplay;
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
use nac_link::usbip::ClientError;

use crate::carplay::CarPlay;
use crate::ethernet::Network;
use crate::host::{Transfer, UsbDevice, lock};
use crate::phone::Phone;
use crate::unit::Unit;
use crate::usbmux::Mux;

pub use carplay::Side;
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

/// How far a bridge is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// It connects both ends.
    Connecting,
    /// It can't go on until the iPhone's user has done this, or probably so.
    WaitsForUser(&'static str),
    /// The iPhone uses the unit's CarPlay service. When it stops doing so, the bridge ends.
    Connected,
}

/// Why the bridge ended.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the iPhone can't be taken: {0}")]
    Import(ClientError),
    #[error("the iPhone refused its CarPlay mode: unlock it; if it is unlocked, update its iOS")]
    ModeRefused,
    #[error("the iPhone didn't react to the request for its CarPlay mode")]
    ModeIgnored,
    #[error("the iPhone came back without its CarPlay mode")]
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
    #[error("the iPhone didn't accept what the head unit says it is")]
    NotIdentified,
    #[error("the iPhone didn't accept the head unit's authentication")]
    NotAuthenticated,
    #[error("{0} doesn't answer over the CarPlay connection any more")]
    Unacknowledged(Side),
    #[error("the head unit and the iPhone ended their iAP2 link")]
    LinkLost,
    #[error("CarPlay didn't start: {0}")]
    NoCarPlay(&'static str),
    #[error("{0} ended CarPlay")]
    CarPlayEnded(Side),
    #[error("the iPhone was unplugged")]
    PhoneGone,
}

impl Error {
    /// Whether another attempt would only end the same way, or bother the iPhone's user again.
    pub fn is_final(&self) -> bool {
        matches!(self, Self::NotAuthenticated | Self::Lockdown(LockdownError::Denied))
    }

    /// Whether this is the reason, whatever the unit has failed at besides: nothing more is to be
    /// done, or something by the iPhone's user.
    fn outweighs_the_units(&self) -> bool {
        self.is_final() || matches!(self, Self::PhoneGone | Self::ModeRefused)
    }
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
/// error, or one end is gone. `tell` is called with each progress. The iPhone is given back when it
/// returns.
pub fn run(route: &Route, stop: &Stop, tell: &(dyn Fn(Progress) + Sync)) -> Result<(), Error> {
    // Ends both devices' connections with the bridge, however it ends.
    let _ended = StopOnDrop(stop.clone());
    match connect(route, stop, tell)? {
        Some((unit, phone)) => pump_all(&unit, &phone, stop, tell),
        None => Ok(()),
    }
}

struct StopOnDrop(Stop);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// How the iPhone's user is asked to do something.
#[derive(Clone, Copy)]
struct User<'a> {
    stop: &'a Stop,
    tell: &'a dyn Fn(Progress),
}

/// The iPhone with its services in use.
struct ConnectedPhone {
    phone: Phone,
    carkit: lockdown::CarKit,
    network: Network,
}

/// Connects both ends; `None` if `stop` was set before that.
fn connect(
    route: &Route,
    stop: &Stop,
    tell: &dyn Fn(Progress),
) -> Result<Option<(Unit, ConnectedPhone)>, Error> {
    thread::scope(|scope| {
        // The unit gives its host a few seconds to configure it, fewer than the iPhone needs.
        let unit = scope.spawn(|| {
            let unit = Unit::connect(route.unit, stop);
            match &unit {
                Ok(_) => log::info!("iPhone: the head unit's USB gadget is configured"),
                Err(_) if stop.is_stopped() => {}
                Err(err) => log::warn!("iPhone: {err}"),
            }
            unit
        });
        let phone = connect_phone(route, stop, tell);
        if stop.is_stopped() {
            return Ok(None);
        }
        let has_ended = unit.is_finished();
        if phone.is_err() {
            // The unit isn't waited for then, and what it says to that is no reason.
            stop.stop();
        }
        match (unit.join().expect("connecting the unit doesn't panic"), phone) {
            (Ok(unit), Ok(phone)) => Ok(Some((unit, phone))),
            // Without the unit, the iPhone is of no use: its failure explains more.
            (Err(units), Err(phones)) if has_ended && !phones.outweighs_the_units() => Err(units),
            (_, Err(phones)) => Err(phones),
            (Err(_), Ok(_)) if stop.is_stopped() => Ok(None),
            (Err(units), Ok(_)) => Err(units),
        }
    })
}

fn connect_phone(
    route: &Route,
    stop: &Stop,
    tell: &dyn Fn(Progress),
) -> Result<ConnectedPhone, Error> {
    let (phone, functions) = Phone::for_carplay(&route.phone, stop)?;
    let use_services = || -> Result<_, Error> {
        let network = Network::start(&phone.device, functions.network)?;
        // At once: it should take frames by the time the iPhone looks for CarPlay.
        network.follow_status()?;
        let mux = Mux::open(&phone.device, functions.mux)?;
        let user = User { stop, tell };
        let carkit = lockdown::CarKit::open(&mux, &phone.serial, &route.pairings, user)?;
        Ok((network, carkit))
    };
    let (network, carkit) = use_services().map_err(|err| phone.reason(err))?;
    log::info!("iPhone: connected as a CarPlay phone");
    Ok(ConnectedPhone { phone, carkit, network })
}

/// Carries data one way until it fails or the bridge ends.
type Pump<'a> = dyn Fn() -> Result<(), Error> + 'a;

/// Carries the data of both functions both ways until one of the pumps ends.
fn pump_all(
    unit: &Unit,
    connected: &ConnectedPhone,
    stop: &Stop,
    tell: &(dyn Fn(Progress) + Sync),
) -> Result<(), Error> {
    let ConnectedPhone { phone, carkit, network } = connected;
    let carplay = &CarPlay::new(network.control_interface(), tell);
    let first = Mutex::new(None);
    // The first to end ends the others; what they say then is a consequence.
    let run = |pump: &Pump<'_>| {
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
        let run = &run;
        scope.spawn(|| run(&|| iap_from_unit(unit, carplay, stop)));
        scope.spawn(|| run(&|| iap_from_phone(carkit, carplay, stop)));
        scope.spawn(|| run(&|| iap_to_unit(carplay, unit, stop)));
        scope.spawn(|| run(&|| iap_to_phone(carplay, carkit, stop)));
        scope.spawn(|| run(&|| carry_networks(unit, network, carplay, stop, run)));
    });
    first.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner()).unwrap_or(Ok(()))
}

fn iap_from_unit(unit: &Unit, carplay: &CarPlay<'_>, stop: &Stop) -> Result<(), Error> {
    // One packet a read: the unit doesn't mark the end of what it writes if that fills its last
    // packet.
    let mut reads = Reads::new(&unit.device, unit.iap.endpoint_in, BULK_PACKET as u32);
    while !stop.is_stopped() {
        let data = reads.next().map_err(unit_error)?;
        carplay.take(Side::Unit, data.as_deref())?;
    }
    Ok(())
}

fn iap_from_phone(
    carkit: &lockdown::CarKit,
    carplay: &CarPlay<'_>,
    stop: &Stop,
) -> Result<(), Error> {
    while !stop.is_stopped() {
        let data = carkit.receive(POLL)?;
        if data.as_ref().is_some_and(Vec::is_empty) {
            return Err(Error::ServiceEnded);
        }
        carplay.take(Side::Phone, data.as_deref())?;
    }
    Ok(())
}

fn iap_to_phone(
    carplay: &CarPlay<'_>,
    carkit: &lockdown::CarKit,
    stop: &Stop,
) -> Result<(), Error> {
    while !stop.is_stopped() {
        if let Some(data) = carplay.next(Side::Phone, POLL) {
            carkit.send(&data)?;
        }
    }
    Ok(())
}

fn iap_to_unit(carplay: &CarPlay<'_>, unit: &Unit, stop: &Stop) -> Result<(), Error> {
    while !stop.is_stopped() {
        let Some(data) = carplay.next(Side::Unit, POLL) else { continue };
        for transfer in ending_transfers(&data) {
            let written = unit.device.write(unit.iap.endpoint_out, transfer.to_vec());
            while written.wait(POLL).map_err(unit_error)?.is_none() {
                if stop.is_stopped() {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// Starts the unit's network once the unit has logged on to the iPhone, and carries the frames both
/// ways, each in a pump of its own that `run` runs: the first to end ends the other one.
///
/// Starting it is what gives the unit's interface its carrier. The unit announces its CarPlay
/// service on it about a second later, and then not again for more than a minute. Its firewall lets
/// the announcement out only after the login, so a network that starts before is of no use.
fn carry_networks(
    unit: &Unit,
    phone: &Network,
    carplay: &CarPlay<'_>,
    stop: &Stop,
    run: &(dyn Fn(&Pump<'_>) + Sync),
) -> Result<(), Error> {
    if !carplay.wait_for_login(stop) {
        return Ok(());
    }
    let network = &Network::start(&unit.device, unit.network).map_err(unit_error)?;
    log::info!("iPhone: the head unit's network is started");
    thread::scope(|scope| {
        scope.spawn(|| {
            run(&|| {
                let watch = |frame: &[u8]| carplay.watch(Side::Phone, frame);
                Ok(ethernet::carry(phone, network, stop, watch, || {})?)
            });
        });
        run(&|| {
            let watch = |frame: &[u8]| carplay.watch(Side::Unit, frame);
            let taken = || carplay.network_is_open();
            ethernet::carry(network, phone, stop, watch, taken).map_err(unit_error)
        });
    });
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
