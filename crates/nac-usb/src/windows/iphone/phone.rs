//! An iPhone as Windows has it: its places in the registry and among the devices, and its functions
//! through WinUSB.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io;

use nac_link::usb_descriptor::{Configuration, configuration_total_length, parse_configuration};
use nac_link::usbredir::Setup;
use nac_link::{Deadline, Stop, deadline};
use windows_sys::Win32::Foundation::{
    ERROR_BAD_COMMAND, ERROR_DEVICE_NOT_CONNECTED, ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE,
    ERROR_NO_SUCH_DEVICE,
};
use windows_sys::core::GUID;

use super::super::devnode::{self, DevNode, Property};
use super::super::hub::{Device, Port};
use super::registry::{Key, Value};
use super::server::{Armed, Failure, Functions, Handset};
use super::settings::{CARPLAY_CONFIGURATION, Filters, Settings};
use super::winusb::Interface;

/// Every iPhone since the first with a Lightning connector.
const IPHONE: &str = r"USB\VID_05AC&PID_12A8";
const DEVICES: &str = r"SYSTEM\CurrentControlSet\Enum";

/// The multiplexor's interface, the same in each configuration that has it.
pub(super) const MUX: u8 = 1;
/// The control and data interfaces of the two networks in CarPlay's configuration.
pub(super) const NETWORKS: [u8; 4] = [3, 4, 5, 6];

/// The class of interfaces nactwin opens, by which Windows finds them: ours alone.
const INTERFACE_CLASS: GUID = GUID::from_u128(0x5c0f5f0e_8d0b_4b7e_9a43_0e1c6a2d7b95);
const INTERFACE_CLASS_TEXT: &str = "{5c0f5f0e-8d0b-4b7e-9a43-0e1c6a2d7b95}";
/// The value with the classes WinUSB offers an interface under.
const INTERFACE_CLASSES: &str = "DeviceInterfaceGUIDs";

/// An iPhone known to Windows.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Iphone {
    /// Contains the serial number.
    instance_id: String,
}

impl fmt::Debug for Iphone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Iphone(..)")
    }
}

impl Iphone {
    /// The iPhones plugged in, or all Windows knows.
    pub fn all(only_present: bool) -> io::Result<Vec<Self>> {
        let ids = devnode::instances(IPHONE, only_present)?;
        // Not its interfaces, whose ids go on after the product's.
        let is_iphone = |id: &String| {
            id.get(..IPHONE.len()).is_some_and(|start| start.eq_ignore_ascii_case(IPHONE))
                && id[IPHONE.len()..].starts_with('\\')
        };
        let iphones = ids.into_iter().filter(is_iphone);
        Ok(iphones.map(|instance_id| Self { instance_id }).collect())
    }

    /// The iPhone at this bus id.
    pub fn at(bus_id: &str) -> io::Result<Option<Self>> {
        let mut present = Self::all(true)?.into_iter();
        Ok(present.find(|iphone| iphone.bus_id().is_ok_and(|found| found == bus_id)))
    }

    /// Only to tell devices apart: it contains the serial number.
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// Where it is plugged in, as `usbipd-win` has it: the hub's number and the port's.
    pub fn bus_id(&self) -> io::Result<String> {
        let location = DevNode::present(&self.instance_id)?.strings(Property::Location)?;
        location
            .first()
            .and_then(|location| parse_location(location))
            .ok_or_else(|| io::Error::other("Windows doesn't tell where it is plugged in"))
    }

    fn key(&self) -> Key {
        Key::machine(format!(r"{DEVICES}\{}", self.instance_id))
    }

    pub fn settings(&self) -> Settings {
        let filters = DeviceFilters { instance_id: self.instance_id.clone() };
        Settings::new(self.key().child("Device Parameters"), filters)
    }

    /// The instance id of one of its interfaces, which Windows makes with a name of its own for the
    /// iPhone. The interface may never have been there; an error of kind `NotFound` says that none
    /// has.
    pub fn interface_id(&self, interface: u8) -> io::Result<String> {
        let prefix = self.key().get("ParentIdPrefix")?.and_then(|value| value.as_strings());
        let prefix = prefix.unwrap_or_default().concat();
        if prefix.is_empty() {
            let unknown = "Windows doesn't know the iPhone's interfaces";
            return Err(io::Error::new(io::ErrorKind::NotFound, unknown));
        }
        Ok(format!(r"{IPHONE}&MI_{interface:02x}\{prefix}&{interface:04x}"))
    }

    fn interface_parameters(&self, interface: u8) -> io::Result<Key> {
        let id = self.interface_id(interface)?;
        Ok(Key::machine(format!(r"{DEVICES}\{id}\Device Parameters")))
    }

    /// Whether an interface is set to be offered to us, whichever driver it has.
    pub fn is_ours(&self, interface: u8) -> io::Result<bool> {
        let classes = self.interface_parameters(interface)?.get(INTERFACE_CLASSES)?;
        let classes = classes.and_then(|value| value.as_strings()).unwrap_or_default();
        Ok(classes.iter().any(|class| class.eq_ignore_ascii_case(INTERFACE_CLASS_TEXT)))
    }

    /// Has WinUSB offer an interface to us. It has to be there.
    pub fn make_ours(&self, interface: u8) -> io::Result<()> {
        let parameters = self.interface_parameters(interface)?;
        parameters.create()?;
        parameters.set(INTERFACE_CLASSES, Some(&Value::list(&[INTERFACE_CLASS_TEXT])))
    }

    /// Whether WinUSB offers an interface to us now.
    pub fn offers(&self, interface: u8) -> bool {
        self.path(interface).is_ok()
    }

    fn path(&self, interface: u8) -> io::Result<String> {
        devnode::interface(&INTERFACE_CLASS, &self.interface_id(interface)?)
    }

    pub fn port(&self) -> io::Result<Port> {
        Port::of(&self.instance_id)
    }

    /// The configurations it has now, in the order of their indices.
    pub fn configurations(&self) -> io::Result<Vec<Configuration>> {
        let port = self.port()?;
        let device = port.device()?.ok_or(io::ErrorKind::NotFound)?;
        (0..device.configurations()).map(|index| configuration(&port, index)).collect()
    }

    /// The configuration Windows has selected.
    pub fn selected(&self) -> io::Result<Option<Configuration>> {
        let value = self.port()?.device()?.map(|device| device.configuration);
        Ok(self.configurations()?.into_iter().find(|found| Some(found.value) == value))
    }

    /// Whether it is on the bus and Windows' driver for it runs.
    pub fn is_started(&self) -> bool {
        DevNode::present(&self.instance_id).is_ok_and(DevNode::is_started)
    }
}

fn configuration(port: &Port, index: u8) -> io::Result<Configuration> {
    let value = 0x0200 | u16::from(index);
    let length = configuration_total_length(&port.descriptor(value, 0, 9)?);
    let descriptors = port.descriptor(value, 0, length.map_err(io::Error::other)?)?;
    parse_configuration(&descriptors).map_err(io::Error::other)
}

/// The bus id for a location such as `Port_#0003.Hub_#0006`: `6-3`.
fn parse_location(location: &str) -> Option<String> {
    let (port, hub) = location.strip_prefix("Port_#")?.split_once(".Hub_#")?;
    let (port, hub): (u16, u16) = (port.parse().ok()?, hub.parse().ok()?);
    Some(format!("{hub}-{port}"))
}

/// The filter drivers of a device, plugged in or not.
struct DeviceFilters {
    instance_id: String,
}

impl Filters for DeviceFilters {
    fn get(&self) -> io::Result<Vec<String>> {
        DevNode::known(&self.instance_id)?.strings(Property::LowerFilters)
    }

    fn set(&self, filters: &[String]) -> io::Result<()> {
        DevNode::known(&self.instance_id)?.set_strings(Property::LowerFilters, filters)
    }
}

impl Handset for Iphone {
    fn identity(&self) -> String {
        self.instance_id.clone()
    }

    fn on_bus(&self) -> io::Result<Option<Device>> {
        match DevNode::present(&self.instance_id) {
            // Windows has taken it off its list.
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
            Ok(_) => self.port()?.device(),
        }
    }

    fn descriptor(&self, value: u16, index: u16, length: u16) -> io::Result<Vec<u8>> {
        self.port()?.descriptor(value, index, length)
    }

    fn open(&self) -> Result<Box<dyn Functions>, String> {
        let selected = self.selected().map_err(|err| format!("its hub can't be asked: {err}"))?;
        let configuration = selected.ok_or("Windows hasn't started the iPhone yet")?;
        let networks = NETWORKS.iter().filter(|_| configuration.value == CARPLAY_CONFIGURATION);
        let mut interfaces = BTreeMap::new();
        for &number in [MUX].iter().chain(networks) {
            let opened = self.path(number).and_then(|path| Interface::open(&path));
            let interface = opened.map_err(|err| {
                format!("Windows doesn't offer the iPhone's interface {number}: {err}")
            })?;
            interfaces.insert(number, interface);
        }
        let endpoints = configuration
            .interfaces
            .values()
            .filter(|interface| interfaces.contains_key(&interface.number))
            .flat_map(|interface| {
                interface.endpoints.iter().map(|endpoint| (endpoint.address, interface.number))
            })
            .collect();
        Ok(Box::new(OpenIphone { interfaces, endpoints }))
    }

    fn arm(&self) -> io::Result<Armed> {
        Ok(Box::new(self.settings().arm()?))
    }

    fn disarm(&self) -> io::Result<()> {
        self.settings().disarm().map(drop)
    }
}

/// The iPhone's interfaces that are ours.
struct OpenIphone {
    interfaces: BTreeMap<u8, Interface>,
    /// The interface each endpoint belongs to.
    endpoints: HashMap<u8, u8>,
}

impl OpenIphone {
    fn interface(&self, number: u8) -> Result<&Interface, Failure> {
        self.interfaces.get(&number).ok_or(Failure::Stalled)
    }

    fn interface_of(&self, endpoint: u8) -> Result<&Interface, Failure> {
        self.interface(*self.endpoints.get(&endpoint).ok_or(Failure::Stalled)?)
    }
}

fn failure(what: &'static str) -> impl Fn(io::Error) -> Failure {
    move |err| {
        log::debug!("iPhone: {what}: {err}");
        if err.kind() == io::ErrorKind::TimedOut || deadline::stopped(&err) {
            return Failure::NoAnswer;
        }
        match err.raw_os_error().map(|code| code as u32) {
            // What WinUSB says when the device stalls.
            Some(ERROR_GEN_FAILURE) => Failure::Stalled,
            Some(
                ERROR_BAD_COMMAND
                | ERROR_DEVICE_NOT_CONNECTED
                | ERROR_FILE_NOT_FOUND
                | ERROR_NO_SUCH_DEVICE,
            ) => Failure::Gone,
            _ => Failure::Other,
        }
    }
}

impl Functions for OpenIphone {
    fn control(
        &self,
        setup: Setup,
        data: &[u8],
        deadline: Deadline<'_>,
    ) -> Result<Vec<u8>, Failure> {
        // A request to the iPhone itself passes through any of its interfaces.
        let is_to_interface = setup.request_type & 0x1f == 1;
        let number = if is_to_interface { setup.index.to_le_bytes()[0] } else { MUX };
        let interface = self.interface(number)?;
        interface.control(setup, data, deadline).map_err(failure("a control request"))
    }

    fn set_interface(&self, interface: u8, alternate: u8) -> Result<(), Failure> {
        self.interface(interface)?.set_alternate(alternate).map_err(failure("a setting"))
    }

    fn read(&self, endpoint: u8, length: usize, stop: &Stop) -> Result<Vec<u8>, Failure> {
        self.interface_of(endpoint)?.read(endpoint, length, stop).map_err(failure("reading"))
    }

    fn write(&self, endpoint: u8, data: &[u8], stop: &Stop) -> Result<(), Failure> {
        self.interface_of(endpoint)?.write(endpoint, data, stop).map_err(failure("writing"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_gives_the_bus_id_of_usbipd() {
        assert_eq!(parse_location("Port_#0003.Hub_#0006").as_deref(), Some("6-3"));
        assert_eq!(parse_location("0000.0014.0000.001.004.000"), None);
        assert_eq!(parse_location("Port_#x.Hub_#0006"), None);
    }

    #[test]
    fn the_serial_number_stays_out_of_debug_output() {
        let iphone = Iphone { instance_id: format!(r"{IPHONE}\SERIAL") };
        assert_eq!(format!("{iphone:?}"), "Iphone(..)");
    }
}
