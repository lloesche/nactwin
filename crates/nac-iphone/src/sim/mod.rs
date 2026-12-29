//! Stand-ins for the devices at both ends of the bridge, for tests: a [`SimulatedPhone`] on a
//! USB/IP server, and a [`SimulatedUnit`] at a gadget link.

pub(crate) mod iap2;
mod lockdown;
pub(crate) mod network;
mod phone;
mod unit;
mod urbs;

pub use phone::{Fault, SimulatedPhone};
pub use unit::{SimulatedUnit, UnitFault};

/// The host's end of a USB/IP conversation, for tests that stand between a device and the bridge.
pub use crate::host::{Transfer, UsbDevice};

/// A standard descriptor: its length, type and content.
fn descriptor(kind: u8, content: &[u8]) -> Vec<u8> {
    [&[content.len() as u8 + 2, kind], content].concat()
}

/// A configuration descriptor of `interfaces` interfaces and their descriptors.
pub(crate) fn configuration(value: u8, interfaces: u8, descriptors: &[Vec<u8>]) -> Vec<u8> {
    let descriptors = descriptors.concat();
    let [low, high] = (descriptors.len() as u16 + 9).to_le_bytes();
    [descriptor(2, &[low, high, interfaces, value, 0, 0xc0, 250]), descriptors].concat()
}

/// An interface's descriptor: number, alternate setting, endpoints, class, subclass, protocol.
pub(crate) fn interface(number: u8, alternate: u8, endpoints: u8, class: [u8; 3]) -> Vec<u8> {
    descriptor(4, &[&[number, alternate, endpoints][..], &class, &[0]].concat())
}

/// A high-speed bulk endpoint's descriptor.
fn bulk(address: u8) -> Vec<u8> {
    descriptor(5, &[address, 2, 0, 2, 0])
}

/// An interrupt endpoint's descriptor.
fn interrupt(address: u8, packet: u16) -> Vec<u8> {
    let [low, high] = packet.to_le_bytes();
    descriptor(5, &[address, 3, low, high, 9])
}

fn string(text: &str) -> Vec<u8> {
    descriptor(3, &text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>())
}

/// The device's descriptors, as `GET_DESCRIPTOR` asks for them; the serial number is string 1.
struct Descriptors {
    device: Vec<u8>,
    configurations: Vec<Vec<u8>>,
    serial: &'static str,
}

impl Descriptors {
    fn new(vendor: u16, product: u16, configurations: Vec<Vec<u8>>, serial: &'static str) -> Self {
        let ([v0, v1], [p0, p1]) = (vendor.to_le_bytes(), product.to_le_bytes());
        let count = configurations.len() as u8;
        let device = descriptor(1, &[0, 2, 0, 0, 0, 64, v0, v1, p0, p1, 0, 1, 0, 0, 1, count]);
        Self { device, configurations, serial }
    }

    fn get(&self, value: u16) -> Option<Vec<u8>> {
        let [index, kind] = value.to_le_bytes();
        match (kind, index) {
            (1, 0) => Some(self.device.clone()),
            (2, index) => self.configurations.get(usize::from(index)).cloned(),
            (3, 0) => Some(descriptor(3, &[9, 4])),
            (3, 1) => Some(string(self.serial)),
            _ => None,
        }
    }
}
