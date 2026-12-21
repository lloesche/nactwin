//! Pure state machine of the onboard Microchip USB4604 compound hub's two USB functions.
//!
//! - **Four-port USB 2.0 hub (`0x0424:0x4604`):** answers standard USB 2.0 descriptors, USB 2.0
//!   hub class descriptor (`0x2900` and `usbmgr`'s `0x0000`), and per-port power/status requests.
//! - **Hub Feature Controller (`0x0424:0x2530`):** answers vendor-specific interface `0xff`
//!   descriptors and Microchip vendor register reads/writes (`0xc1/0x04` and `0x41/0x03`) for the
//!   telematics box VBUS (`0x0936`) and over-current (`0x0839`) status pins.
//!
//! The two roles are strictly isolated: the hub stalls vendor register requests, and the HFC
//! stalls hub-class requests.

use std::collections::BTreeMap;
use std::io;

use nac_link::usbredir::{
    DeviceConnect, Endpoint, EndpointInfo, EndpointType, GuestPacket, HostPacket, InterfaceInfo,
    Setup, Speed, Status, UsbRedirDevice,
};

/// SMSC / Microchip vendor id expected by the firmware's USB plug-in.
pub const VENDOR_ID: u16 = 0x0424;
/// Microchip USB4604 four-port USB 2.0 hub product id.
pub const HUB_PRODUCT_ID: u16 = 0x4604;
/// Microchip USB4604 integrated Hub Feature Controller product id.
pub const HFC_PRODUCT_ID: u16 = 0x2530;
/// Downstream ports of the onboard hub (ports 1 and 2 external, port 3 telematics box, port 4
/// diagnostic/unused).
pub const PORT_COUNT: u8 = 4;

/// Hub Feature Controller register holding the telematics box VBUS sense pin (PIO43, bit 3).
pub const REG_ATB_VBUS: u16 = 0x0936;
/// Hub Feature Controller register holding the telematics box over-current pin (PIO19, bit 3,
/// active low: high means no fault).
pub const REG_ATB_OVERCURRENT: u16 = 0x0839;
/// Bit 3 of the PIO status registers (set when VBUS is present / no over-current fault).
pub const BIT_PIO_HIGH: u8 = 0x08;
/// Cap on distinct vendor registers retained so arbitrary guest writes cannot grow memory.
const MAX_REGISTERS: usize = 64;
/// Cap on bytes transferred in one sequential vendor register read or write.
const MAX_VENDOR_TRANSFER: usize = MAX_REGISTERS;

/// Hub status-change interrupt IN endpoint.
const STATUS_CHANGE_EP: u8 = 0x81;
/// Polling interval: 2^(12-1) microframes = 256 ms (standard USB 2.0 hub interval).
const STATUS_CHANGE_INTERVAL: u8 = 12;
/// One status-change byte covers the hub (bit 0) and ports 1..=4 (bits 1..=4).
const STATUS_CHANGE_SIZE: u16 = 1;
const INTERFACE_ZERO: u8 = 0;
const CONFIGURATION: u8 = 1;

/// String descriptor index for the Hub Feature Controller's product string (`"Bridge device"`).
/// Neither function exposes a manufacturer string, and the hub exposes no product string,
/// matching the car's USB4604 descriptors.
const STRING_PRODUCT: u8 = 1;

/// USB standard and class request codes.
const GET_STATUS: u8 = 0x00;
const CLEAR_FEATURE: u8 = 0x01;
const SET_FEATURE: u8 = 0x03;
const GET_DESCRIPTOR: u8 = 0x06;
const DESCRIPTOR_DEVICE: u8 = 0x01;
const DESCRIPTOR_CONFIGURATION: u8 = 0x02;
const DESCRIPTOR_STRING: u8 = 0x03;
const DESCRIPTOR_HUB: u8 = 0x29;

/// USB hub port feature selector for port power (`PORT_POWER`).
const FEATURE_PORT_POWER: u16 = 8;
/// USB hub `wPortStatus` bit indicating the port is powered (`USB_PORT_STAT_POWER`).
const PORT_STAT_POWER: u16 = 0x0100;

/// Microchip Hub Feature Controller vendor control requests.
const VENDOR_WRITE_REGISTER: u8 = 0x03;
const VENDOR_READ_REGISTER: u8 = 0x04;

/// State and identity of either USB function of the emulated Microchip USB4604 chip.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Role {
    /// Four-port High-Speed USB 2.0 hub (`0x0424:0x4604`, class `0x09`).
    Hub {
        /// Per-port power state for ports 1..=[`PORT_COUNT`].
        port_power: [bool; PORT_COUNT as usize],
    },
    /// Integrated Hub Feature Controller (`0x0424:0x2530`, vendor interface `0xff`).
    FeatureController {
        /// Hub Feature Controller register space (bounded by [`MAX_REGISTERS`]).
        registers: BTreeMap<u16, u8>,
    },
}

impl Role {
    const fn product_id(&self) -> u16 {
        match self {
            Self::Hub { .. } => HUB_PRODUCT_ID,
            Self::FeatureController { .. } => HFC_PRODUCT_ID,
        }
    }

    const fn device_class(&self) -> (u8, u8, u8) {
        match self {
            Self::Hub { .. } => (0x09, 0x00, 0x01), // USB 2.0 High-Speed Single-TT Hub
            Self::FeatureController { .. } => (0x00, 0x00, 0x00), // defined at interface level
        }
    }

    const fn interface_class(&self) -> [u8; 4] {
        match self {
            Self::Hub { .. } => [INTERFACE_ZERO, 0x09, 0x00, 0x00],
            // The stock usb_diag driver matches interface class, subclass and protocol.
            Self::FeatureController { .. } => [INTERFACE_ZERO, 0xff, 0xff, 0xff],
        }
    }

    const fn product_name(&self) -> Option<&'static str> {
        match self {
            Self::Hub { .. } => None,
            Self::FeatureController { .. } => Some("Bridge device"),
        }
    }
}

/// Pure state machine of either USB function of the emulated Microchip USB4604 chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbHubDevice {
    /// Active configuration: [`CONFIGURATION`], or 0 while unconfigured.
    configuration: u8,
    /// Function-specific identity and mutable state.
    role: Role,
}

impl UsbHubDevice {
    /// Creates the four-port USB 2.0 hub function (`0x0424:0x4604`).
    pub fn hub() -> Self {
        Self {
            // Start configured, matching QEMU's usbredir expectation of an already-ready device.
            configuration: CONFIGURATION,
            role: Role::Hub { port_power: [false; PORT_COUNT as usize] },
        }
    }

    /// Creates the integrated Hub Feature Controller function (`0x0424:0x2530`).
    pub fn feature_controller() -> Self {
        Self {
            configuration: CONFIGURATION,
            role: Role::FeatureController { registers: default_registers() },
        }
    }

    /// Packets announcing the device once both usbredir hellos are exchanged: endpoint info,
    /// interface info, then `DeviceConnect` (the protocol's required order).
    pub fn connect(&self) -> Vec<HostPacket> {
        let (class, subclass, protocol) = self.role.device_class();
        vec![
            HostPacket::EpInfo(self.endpoint_info()),
            HostPacket::InterfaceInfo(self.interface_info()),
            HostPacket::DeviceConnect(DeviceConnect {
                speed: Speed::High,
                class,
                subclass,
                protocol,
                vendor_id: VENDOR_ID,
                product_id: self.role.product_id(),
                device_version: 0x0200,
            }),
        ]
    }

    /// Processes one packet from QEMU and returns all response packets in order.
    pub fn handle(&mut self, packet: GuestPacket) -> Vec<HostPacket> {
        match packet {
            // `Hello` is consumed by `UsbRedirLink::attach` before packets reach `handle`,
            // `Other` is routed to `UsbRedirObserver::on_ignored`, and this device has no queued
            // async data transfers to cancel.
            GuestPacket::Hello { .. }
            | GuestPacket::CancelDataPacket { .. }
            | GuestPacket::Other { .. } => Vec::new(),
            GuestPacket::Reset => {
                match &mut self.role {
                    Role::Hub { port_power } => *port_power = [false; PORT_COUNT as usize],
                    Role::FeatureController { registers } => *registers = default_registers(),
                }
                Vec::new()
            }
            GuestPacket::SetConfiguration { id, configuration } => {
                let valid = matches!(configuration, 0 | CONFIGURATION);
                let mut out = Vec::new();
                if valid {
                    self.configuration = configuration;
                    if configuration == 0
                        && let Role::Hub { port_power } = &mut self.role
                    {
                        *port_power = [false; PORT_COUNT as usize];
                    }
                    out.push(HostPacket::EpInfo(self.endpoint_info()));
                    out.push(HostPacket::InterfaceInfo(self.interface_info()));
                }
                out.push(HostPacket::ConfigurationStatus {
                    id,
                    status: if valid { Status::Success } else { Status::Stall },
                    configuration: self.configuration,
                });
                out
            }
            GuestPacket::GetConfiguration { id } => vec![HostPacket::ConfigurationStatus {
                id,
                status: Status::Success,
                configuration: self.configuration,
            }],
            GuestPacket::SetAltSetting { id, interface, alt } => {
                let valid =
                    self.configuration == CONFIGURATION && interface == INTERFACE_ZERO && alt == 0;
                let mut out = Vec::new();
                if valid {
                    out.push(HostPacket::EpInfo(self.endpoint_info()));
                    out.push(HostPacket::InterfaceInfo(self.interface_info()));
                }
                out.push(HostPacket::AltSettingStatus {
                    id,
                    status: if valid { Status::Success } else { Status::Stall },
                    interface,
                    alt,
                });
                out
            }
            GuestPacket::GetAltSetting { id, interface } => {
                let status = if self.configuration == CONFIGURATION && interface == INTERFACE_ZERO {
                    Status::Success
                } else {
                    Status::Stall
                };
                vec![HostPacket::AltSettingStatus { id, status, interface, alt: 0 }]
            }
            GuestPacket::StartInterruptReceiving { id, endpoint } => {
                // Status-change notifications stay quiet because no virtual port changes state.
                let status = if matches!(self.role, Role::Hub { .. })
                    && self.configuration == CONFIGURATION
                    && endpoint == STATUS_CHANGE_EP
                {
                    Status::Success
                } else {
                    Status::Invalid
                };
                vec![HostPacket::InterruptReceivingStatus { id, status, endpoint }]
            }
            GuestPacket::StopInterruptReceiving { id, endpoint } => {
                vec![HostPacket::InterruptReceivingStatus { id, status: Status::Success, endpoint }]
            }
            GuestPacket::StartIsoStream { id, endpoint }
            | GuestPacket::StopIsoStream { id, endpoint } => {
                vec![HostPacket::IsoStreamStatus { id, status: Status::Invalid, endpoint }]
            }
            GuestPacket::Control { id, endpoint, setup, data } => {
                let (status, reply_data) = if endpoint & 0x7f == 0 {
                    self.control(&setup, &data)
                } else {
                    (Status::Stall, Vec::new())
                };
                let length = if status != Status::Success {
                    0
                } else if setup.is_in() {
                    reply_data.len() as u16
                } else {
                    data.len().min(usize::from(setup.length)) as u16
                };
                vec![HostPacket::Control { id, endpoint, setup, status, length, data: reply_data }]
            }
            GuestPacket::Bulk { id, endpoint, .. } => vec![HostPacket::Bulk {
                id,
                endpoint,
                status: Status::Stall,
                length: 0,
                data: Vec::new(),
            }],
            GuestPacket::Interrupt { id, endpoint, .. } => vec![HostPacket::Interrupt {
                id,
                endpoint,
                status: Status::Stall,
                length: 0,
                data: Vec::new(),
            }],
        }
    }

    fn endpoint_info(&self) -> EndpointInfo {
        let control = |address| Endpoint {
            address,
            kind: EndpointType::Control,
            interval: 0,
            interface: INTERFACE_ZERO,
            max_packet_size: 64,
        };
        let mut endpoints = vec![control(0x00), control(0x80)];
        if matches!(self.role, Role::Hub { .. }) && self.configuration == CONFIGURATION {
            endpoints.push(Endpoint {
                address: STATUS_CHANGE_EP,
                kind: EndpointType::Interrupt,
                interval: STATUS_CHANGE_INTERVAL,
                interface: INTERFACE_ZERO,
                max_packet_size: STATUS_CHANGE_SIZE,
            });
        }
        EndpointInfo { endpoints }
    }

    fn interface_info(&self) -> InterfaceInfo {
        let interfaces = match self.configuration {
            CONFIGURATION => vec![self.role.interface_class()],
            _ => Vec::new(),
        };
        InterfaceInfo { interfaces }
    }

    fn control(&mut self, setup: &Setup, data: &[u8]) -> (Status, Vec<u8>) {
        // Standard device, interface, and endpoint requests common to both functions.
        let reply = match (setup.request_type, setup.request) {
            (0x80, GET_DESCRIPTOR) => descriptor(&self.role, setup.value),
            (0x80, GET_STATUS) => Some(vec![0x01, 0x00]), // self-powered
            (0x81 | 0x82, GET_STATUS) => Some(vec![0x00, 0x00]),
            (0x00..=0x02, CLEAR_FEATURE | SET_FEATURE) => Some(Vec::new()),
            _ => match &mut self.role {
                Role::Hub { port_power } => hub_control(port_power, setup),
                Role::FeatureController { registers } => hfc_control(registers, setup, data),
            },
        };
        match reply {
            Some(mut body) => {
                body.truncate(usize::from(setup.length));
                (Status::Success, if setup.is_in() { body } else { Vec::new() })
            }
            None => (Status::Stall, Vec::new()),
        }
    }
}

impl UsbRedirDevice for UsbHubDevice {
    fn connect(&mut self) -> Vec<HostPacket> {
        UsbHubDevice::connect(self)
    }

    fn handle(&mut self, packet: GuestPacket) -> io::Result<Vec<HostPacket>> {
        Ok(UsbHubDevice::handle(self, packet))
    }
}

fn port_index(port: u16) -> Option<usize> {
    if (1..=u16::from(PORT_COUNT)).contains(&port) { Some(usize::from(port - 1)) } else { None }
}

/// USB 2.0 Hub Class requests (USB 2.0 spec §11.24.2), served exclusively by [`Role::Hub`].
fn hub_control(port_power: &mut [bool; PORT_COUNT as usize], setup: &Setup) -> Option<Vec<u8>> {
    match (setup.request_type, setup.request) {
        // Accept both wValue 0x2900 (kernel hub driver & libUsbPlugIn) and 0x0000 (usbmgr).
        (0xa0, GET_DESCRIPTOR)
            if (setup.value == (u16::from(DESCRIPTOR_HUB) << 8) || setup.value == 0x0000)
                && setup.index == 0 =>
        {
            Some(hub_descriptor())
        }
        (0xa0, GET_STATUS) if setup.value == 0 && setup.index == 0 => Some(vec![0, 0, 0, 0]),
        (0x20, CLEAR_FEATURE | SET_FEATURE) if setup.index == 0 => Some(Vec::new()),
        (0xa3, GET_STATUS) if setup.value == 0 => port_status(port_power, setup.index),
        (0x23, SET_FEATURE) => set_port_feature(port_power, setup.index, setup.value),
        (0x23, CLEAR_FEATURE) => clear_port_feature(port_power, setup.index, setup.value),
        _ => None,
    }
}

/// Microchip USB4604 Hub Feature Controller vendor requests, served exclusively by
/// [`Role::FeatureController`].
fn hfc_control(registers: &mut BTreeMap<u16, u8>, setup: &Setup, data: &[u8]) -> Option<Vec<u8>> {
    match (setup.request_type, setup.request) {
        (0xc1, VENDOR_READ_REGISTER) if setup.index == 0 => {
            read_registers(registers, setup.value, setup.length)
        }
        (0x41, VENDOR_WRITE_REGISTER) if setup.index == 0 => {
            write_registers(registers, setup.value, setup.length, data)
        }
        _ => None,
    }
}

/// Returns the 4-byte USB 2.0 `wPortStatus` + `wPortChange` block for `port`.
///
/// Every port reports no downstream device connected (`0x0100` when powered, `0x0000`
/// otherwise), including port 3 despite `hub_descriptor()` marking port 3 non-removable: in
/// the emulator the telematics box attaches directly to the primary xHCI controller (`usb.0`),
/// so advertising a connected device on hub port 3 would cause Linux's `hub` driver to fail
/// enumerating a nonexistent downstream device.
fn port_status(port_power: &[bool; PORT_COUNT as usize], port: u16) -> Option<Vec<u8>> {
    let powered = port_power[port_index(port)?];
    let status = if powered { PORT_STAT_POWER } else { 0 };
    let [lo, hi] = status.to_le_bytes();
    Some(vec![lo, hi, 0, 0])
}

/// Applies `SET_FEATURE` on a downstream port. Only `PORT_POWER` changes state; other port
/// features are accepted as no-ops because no virtual downstream devices attach to this hub.
fn set_port_feature(
    port_power: &mut [bool; PORT_COUNT as usize],
    port: u16,
    feature: u16,
) -> Option<Vec<u8>> {
    let idx = port_index(port)?;
    if feature == FEATURE_PORT_POWER {
        port_power[idx] = true;
    }
    Some(Vec::new())
}

/// Applies `CLEAR_FEATURE` on a downstream port. Only `PORT_POWER` changes state; non-power
/// features are accepted as no-ops because Linux's `hub` driver clears `C_PORT_*` status
/// change bits during probe.
fn clear_port_feature(
    port_power: &mut [bool; PORT_COUNT as usize],
    port: u16,
    feature: u16,
) -> Option<Vec<u8>> {
    let idx = port_index(port)?;
    if feature == FEATURE_PORT_POWER {
        port_power[idx] = false;
    }
    Some(Vec::new())
}

/// Reads `length` sequential HFC registers starting at `start` (bounded by
/// [`MAX_VENDOR_TRANSFER`] and rejecting address wraparound).
fn read_registers(registers: &BTreeMap<u16, u8>, start: u16, length: u16) -> Option<Vec<u8>> {
    let len = usize::from(length);
    if len == 0 {
        return Some(Vec::new());
    }
    if len > MAX_VENDOR_TRANSFER {
        return None;
    }
    start.checked_add(length - 1)?;
    Some((0..length).map(|off| registers.get(&(start + off)).copied().unwrap_or(0)).collect())
}

/// Atomically writes `length` sequential HFC registers starting at `start`. Rejects empty,
/// oversized, mismatched-length, wrapping, or capacity-exceeding transfers without mutating
/// any register.
fn write_registers(
    registers: &mut BTreeMap<u16, u8>,
    start: u16,
    length: u16,
    data: &[u8],
) -> Option<Vec<u8>> {
    let len = usize::from(length);
    if len == 0 || len > MAX_VENDOR_TRANSFER || data.len() != len {
        return None;
    }
    start.checked_add(length - 1)?;
    let new_keys = (0..length).filter(|&off| !registers.contains_key(&(start + off))).count();
    if registers.len() + new_keys > MAX_REGISTERS {
        return None;
    }
    for (off, &byte) in data.iter().enumerate() {
        registers.insert(start + off as u16, byte);
    }
    Some(Vec::new())
}

fn default_registers() -> BTreeMap<u16, u8> {
    BTreeMap::from([(REG_ATB_VBUS, BIT_PIO_HIGH), (REG_ATB_OVERCURRENT, BIT_PIO_HIGH)])
}

fn descriptor(role: &Role, value: u16) -> Option<Vec<u8>> {
    let [index, kind] = value.to_le_bytes();
    match kind {
        DESCRIPTOR_DEVICE if index == 0 => Some(device_descriptor(role)),
        DESCRIPTOR_CONFIGURATION if index == 0 => Some(configuration_descriptor(role)),
        DESCRIPTOR_STRING => string_descriptor(role, index),
        _ => None,
    }
}

/// 18-byte USB 2.0 device descriptor for either the USB4604 hub or its HFC function.
fn device_descriptor(role: &Role) -> Vec<u8> {
    let (class, subclass, protocol) = role.device_class();
    let product_index = if role.product_name().is_some() { STRING_PRODUCT } else { 0 };
    let mut d = vec![18, DESCRIPTOR_DEVICE, 0x00, 0x02, class, subclass, protocol, 64];
    d.extend(VENDOR_ID.to_le_bytes());
    d.extend(role.product_id().to_le_bytes());
    d.extend(0x0200u16.to_le_bytes());
    d.extend([0, product_index, 0, 1]);
    d
}

/// Configuration descriptor: Hub has 1 interface + interrupt EP `0x81` (25 B); HFC has 1 vendor
/// interface with EP0 only (18 B).
fn configuration_descriptor(role: &Role) -> Vec<u8> {
    let [iface, class, subclass, protocol] = role.interface_class();
    let body = match role {
        Role::Hub { .. } => {
            let [size_lo, size_hi] = STATUS_CHANGE_SIZE.to_le_bytes();
            [
                vec![9, 0x04, iface, 0, 1, class, subclass, protocol, 0],
                vec![7, 0x05, STATUS_CHANGE_EP, 0x03, size_lo, size_hi, STATUS_CHANGE_INTERVAL],
            ]
            .concat()
        }
        Role::FeatureController { .. } => {
            vec![9, 0x04, iface, 0, 0, class, subclass, protocol, 0]
        }
    };
    let total = (9 + body.len()) as u16;
    let [total_lo, total_hi] = total.to_le_bytes();
    // Self-powered + remote wakeup (0xe0), 2 mA max bus power.
    let mut d = vec![9, DESCRIPTOR_CONFIGURATION, total_lo, total_hi, 1, CONFIGURATION, 0, 0xe0, 1];
    d.extend(body);
    d
}

/// 9-byte USB 2.0 Hub Class Descriptor (4 ports, individual port power & per-port over-current).
fn hub_descriptor() -> Vec<u8> {
    // wHubCharacteristics = 0x0009: individual port power switching (0b01) + individual
    // over-current protection (0b01 << 3). DeviceRemovable = 0x08 marks port 3 (ATB) non-removable.
    vec![9, DESCRIPTOR_HUB, PORT_COUNT, 0x09, 0x00, 50, 1, 0x08, 0xff]
}

fn string_descriptor(role: &Role, index: u8) -> Option<Vec<u8>> {
    let text = match index {
        0 => return Some(vec![4, DESCRIPTOR_STRING, 0x09, 0x04]),
        STRING_PRODUCT => role.product_name()?,
        _ => return None,
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut d = vec![(2 + 2 * units.len()) as u8, DESCRIPTOR_STRING];
    d.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control_in(
        device: &mut UsbHubDevice,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> (Status, Vec<u8>) {
        let setup = Setup { request_type, request, value, index, length };
        let replies =
            device.handle(GuestPacket::Control { id: 1, endpoint: 0, setup, data: Vec::new() });
        let [HostPacket::Control { status, data, .. }] = replies.as_slice() else {
            panic!("expected single control reply: {replies:?}");
        };
        (*status, data.clone())
    }

    fn control_out(
        device: &mut UsbHubDevice,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        data: Vec<u8>,
    ) -> (Status, u16) {
        let setup = Setup { request_type, request, value, index, length: data.len() as u16 };
        let replies = device.handle(GuestPacket::Control { id: 2, endpoint: 0, setup, data });
        let [HostPacket::Control { status, length, data: reply_data, .. }] = replies.as_slice()
        else {
            panic!("expected single control reply: {replies:?}");
        };
        assert!(reply_data.is_empty());
        (*status, *length)
    }

    #[test]
    fn announces_both_usb4604_hub_and_hfc_functions_in_protocol_order() {
        let hub = UsbHubDevice::hub();
        let packets = hub.connect();
        assert_eq!(packets.len(), 3);
        let HostPacket::EpInfo(ep) = &packets[0] else { panic!("{packets:?}") };
        assert!(ep.endpoints.iter().any(|e| e.address == STATUS_CHANGE_EP));
        let HostPacket::InterfaceInfo(ifaces) = &packets[1] else { panic!("{packets:?}") };
        assert_eq!(ifaces.interfaces, [[0, 0x09, 0x00, 0x00]]);
        assert_eq!(
            packets[2],
            HostPacket::DeviceConnect(DeviceConnect {
                speed: Speed::High,
                class: 0x09,
                subclass: 0x00,
                protocol: 0x01,
                vendor_id: VENDOR_ID,
                product_id: HUB_PRODUCT_ID,
                device_version: 0x0200,
            })
        );

        let hfc = UsbHubDevice::feature_controller();
        let hfc_packets = hfc.connect();
        assert_eq!(hfc_packets.len(), 3);
        let HostPacket::EpInfo(ep) = &hfc_packets[0] else { panic!("{hfc_packets:?}") };
        assert!(!ep.endpoints.iter().any(|e| e.address == STATUS_CHANGE_EP));
        let HostPacket::InterfaceInfo(ifaces) = &hfc_packets[1] else { panic!("{hfc_packets:?}") };
        assert_eq!(ifaces.interfaces, [[0, 0xff, 0xff, 0xff]]);
        assert_eq!(
            hfc_packets[2],
            HostPacket::DeviceConnect(DeviceConnect {
                speed: Speed::High,
                class: 0x00,
                subclass: 0x00,
                protocol: 0x00,
                vendor_id: VENDOR_ID,
                product_id: HFC_PRODUCT_ID,
                device_version: 0x0200,
            })
        );
    }

    #[test]
    fn device_and_configuration_descriptors_are_valid_for_hub_and_hfc() {
        let mut hub = UsbHubDevice::hub();
        let (status, dev) = control_in(&mut hub, 0x80, GET_DESCRIPTOR, 0x0100, 0, 18);
        assert_eq!(status, Status::Success);
        assert_eq!(dev.len(), 18);
        assert_eq!(dev[4], 0x09, "USB_CLASS_HUB");
        assert_eq!(u16::from_le_bytes([dev[8], dev[9]]), VENDOR_ID);
        assert_eq!(u16::from_le_bytes([dev[10], dev[11]]), HUB_PRODUCT_ID);
        assert_eq!(&dev[14..17], &[0, 0, 0], "hub has no string descriptors in the car");
        assert_eq!(control_in(&mut hub, 0x80, GET_DESCRIPTOR, 0x0105, 0, 18).0, Status::Stall);
        assert_eq!(control_in(&mut hub, 0x80, GET_DESCRIPTOR, 0x0201, 0, 25).0, Status::Stall);

        let (status, cfg) = control_in(&mut hub, 0x80, GET_DESCRIPTOR, 0x0200, 0, 255);
        assert_eq!(status, Status::Success);
        assert_eq!(usize::from(u16::from_le_bytes([cfg[2], cfg[3]])), cfg.len());
        let mut offset = 0;
        while offset < cfg.len() {
            offset += usize::from(cfg[offset]);
        }
        assert_eq!(offset, cfg.len());

        let (status, lang) = control_in(&mut hub, 0x80, GET_DESCRIPTOR, 0x0300, 0, 255);
        assert_eq!((status, lang), (Status::Success, vec![4, 3, 0x09, 0x04]));
        assert_eq!(control_in(&mut hub, 0x80, GET_DESCRIPTOR, 0x0301, 0, 255).0, Status::Stall);
        assert_eq!(control_in(&mut hub, 0x80, GET_DESCRIPTOR, 0x0302, 0, 255).0, Status::Stall);

        // Hub rejects HFC vendor register requests; HFC rejects hub-class requests.
        assert_eq!(
            control_in(&mut hub, 0xc1, VENDOR_READ_REGISTER, REG_ATB_VBUS, 0, 1).0,
            Status::Stall
        );
        assert_eq!(
            control_out(&mut hub, 0x41, VENDOR_WRITE_REGISTER, REG_ATB_VBUS, 0, vec![0x00]).0,
            Status::Stall
        );

        let mut hfc = UsbHubDevice::feature_controller();
        let (status, hfc_dev) = control_in(&mut hfc, 0x80, GET_DESCRIPTOR, 0x0100, 0, 18);
        assert_eq!(status, Status::Success);
        assert_eq!(hfc_dev[4], 0x00);
        assert_eq!(u16::from_le_bytes([hfc_dev[10], hfc_dev[11]]), HFC_PRODUCT_ID);
        assert_eq!(
            &hfc_dev[14..17],
            &[0, STRING_PRODUCT, 0],
            "HFC has product string only, matching the car"
        );
        let (status, prod) =
            control_in(&mut hfc, 0x80, GET_DESCRIPTOR, 0x0300 | u16::from(STRING_PRODUCT), 0, 255);
        assert_eq!(status, Status::Success);
        let units: Vec<u16> =
            prod[2..].chunks(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "Bridge device");
        assert_eq!(control_in(&mut hfc, 0x80, GET_DESCRIPTOR, 0x0302, 0, 255).0, Status::Stall);
        let (status, hfc_cfg) = control_in(&mut hfc, 0x80, GET_DESCRIPTOR, 0x0200, 0, 255);
        assert_eq!((status, hfc_cfg.len()), (Status::Success, 18));
        assert_eq!(&hfc_cfg[14..17], &[0xff, 0xff, 0xff]);
        assert_eq!(control_in(&mut hfc, 0xa0, GET_DESCRIPTOR, 0x2900, 0, 9).0, Status::Stall);
        assert_eq!(control_in(&mut hfc, 0xa3, GET_STATUS, 0, 1, 4).0, Status::Stall);
    }

    #[test]
    fn hub_class_descriptor_answers_both_standard_and_usbmgr_queries() {
        let mut hub = UsbHubDevice::hub();
        let (status_std, desc_std) = control_in(&mut hub, 0xa0, GET_DESCRIPTOR, 0x2900, 0, 100);
        assert_eq!(status_std, Status::Success);
        assert_eq!(desc_std.len(), 9);
        assert_eq!(desc_std[1], DESCRIPTOR_HUB);
        assert_eq!(desc_std[2], PORT_COUNT);
        assert_eq!(u16::from_le_bytes([desc_std[3], desc_std[4]]), 0x0009);

        let (status_zero, desc_zero) = control_in(&mut hub, 0xa0, GET_DESCRIPTOR, 0x0000, 0, 10);
        assert_eq!(status_zero, Status::Success);
        assert_eq!(desc_zero, desc_std);

        let (status_trunc, desc_trunc) = control_in(&mut hub, 0xa0, GET_DESCRIPTOR, 0x2900, 0, 4);
        assert_eq!((status_trunc, desc_trunc.len()), (Status::Success, 4));
        assert_eq!(control_in(&mut hub, 0xa0, GET_DESCRIPTOR, 0x2a00, 0, 12).0, Status::Stall);
        assert_eq!(control_in(&mut hub, 0xa0, GET_DESCRIPTOR, 0x2900, 1, 9).0, Status::Stall);
    }

    #[test]
    fn port_power_and_status_track_each_downstream_port_and_reject_out_of_range() {
        let mut hub = UsbHubDevice::hub();
        for port in 1..=u16::from(PORT_COUNT) {
            assert_eq!(
                control_in(&mut hub, 0xa3, GET_STATUS, 0, port, 4),
                (Status::Success, vec![0, 0, 0, 0])
            );
            assert_eq!(
                control_out(&mut hub, 0x23, SET_FEATURE, FEATURE_PORT_POWER, port, vec![]),
                (Status::Success, 0)
            );
            assert_eq!(
                control_in(&mut hub, 0xa3, GET_STATUS, 0, port, 4),
                (Status::Success, vec![0x00, 0x01, 0, 0])
            );
            assert_eq!(
                control_out(&mut hub, 0x23, CLEAR_FEATURE, FEATURE_PORT_POWER, port, vec![]),
                (Status::Success, 0)
            );
            assert_eq!(
                control_in(&mut hub, 0xa3, GET_STATUS, 0, port, 4),
                (Status::Success, vec![0, 0, 0, 0])
            );
        }
        for bad in [0, u16::from(PORT_COUNT) + 1] {
            assert_eq!(control_in(&mut hub, 0xa3, GET_STATUS, 0, bad, 4).0, Status::Stall);
            assert_eq!(
                control_out(&mut hub, 0x23, SET_FEATURE, FEATURE_PORT_POWER, bad, vec![]).0,
                Status::Stall
            );
            assert_eq!(
                control_out(&mut hub, 0x23, CLEAR_FEATURE, FEATURE_PORT_POWER, bad, vec![]).0,
                Status::Stall
            );
        }
    }

    #[test]
    fn vendor_registers_support_sequential_access_and_atomic_capacity_bounds() {
        let mut hfc = UsbHubDevice::feature_controller();
        assert_eq!(
            control_in(&mut hfc, 0xc1, VENDOR_READ_REGISTER, REG_ATB_VBUS, 0, 1),
            (Status::Success, vec![BIT_PIO_HIGH])
        );
        assert_eq!(
            control_in(&mut hfc, 0xc1, VENDOR_READ_REGISTER, REG_ATB_OVERCURRENT, 0, 1),
            (Status::Success, vec![BIT_PIO_HIGH])
        );
        assert_eq!(
            control_in(&mut hfc, 0xc1, VENDOR_READ_REGISTER, 0x1234, 0, 1),
            (Status::Success, vec![0x00])
        );

        assert_eq!(
            control_out(&mut hfc, 0x41, VENDOR_WRITE_REGISTER, 0x1234, 0, vec![0x5a, 0x6b, 0x7c]),
            (Status::Success, 3)
        );
        assert_eq!(
            control_in(&mut hfc, 0xc1, VENDOR_READ_REGISTER, 0x1234, 0, 4),
            (Status::Success, vec![0x5a, 0x6b, 0x7c, 0x00])
        );
        assert_eq!(
            control_out(&mut hfc, 0x41, VENDOR_WRITE_REGISTER, 0x1234, 0, vec![]).0,
            Status::Stall
        );
        assert_eq!(
            control_out(&mut hfc, 0x41, VENDOR_WRITE_REGISTER, u16::MAX, 0, vec![1, 2]).0,
            Status::Stall
        );
        assert_eq!(
            control_in(&mut hfc, 0xc1, VENDOR_READ_REGISTER, u16::MAX, 0, 2).0,
            Status::Stall
        );
        let truncated = hfc.handle(GuestPacket::Control {
            id: 99,
            endpoint: 0,
            setup: Setup {
                request_type: 0x41,
                request: VENDOR_WRITE_REGISTER,
                value: 0x1234,
                index: 0,
                length: 4,
            },
            data: vec![0xaa],
        });
        assert!(matches!(
            truncated.as_slice(),
            [HostPacket::Control { status: Status::Stall, length: 0, .. }]
        ));

        hfc.handle(GuestPacket::Reset);
        assert_eq!(
            control_in(&mut hfc, 0xc1, VENDOR_READ_REGISTER, 0x1234, 0, 3),
            (Status::Success, vec![0, 0, 0])
        );
        assert_eq!(
            control_in(&mut hfc, 0xc1, VENDOR_READ_REGISTER, REG_ATB_VBUS, 0, 1),
            (Status::Success, vec![BIT_PIO_HIGH])
        );

        for addr in 0..(MAX_REGISTERS - 3) as u16 {
            assert_eq!(
                control_out(&mut hfc, 0x41, VENDOR_WRITE_REGISTER, 0x2000 + addr, 0, vec![0x11]).0,
                Status::Success
            );
        }
        assert_eq!(
            control_out(&mut hfc, 0x41, VENDOR_WRITE_REGISTER, 0x3ffe, 0, vec![0xaa, 0xbb]).0,
            Status::Stall
        );
        assert_eq!(
            control_in(&mut hfc, 0xc1, VENDOR_READ_REGISTER, 0x3ffe, 0, 2),
            (Status::Success, vec![0x00, 0x00])
        );
        assert_eq!(
            control_out(&mut hfc, 0x41, VENDOR_WRITE_REGISTER, 0x3ffe, 0, vec![0xaa]).0,
            Status::Success
        );
        assert_eq!(
            control_out(&mut hfc, 0x41, VENDOR_WRITE_REGISTER, REG_ATB_VBUS, 0, vec![0x00]).0,
            Status::Success
        );
    }

    #[test]
    fn configuration_interrupt_and_malformed_requests_behave_cleanly() {
        let mut hub = UsbHubDevice::hub();
        assert_eq!(
            control_out(&mut hub, 0x23, SET_FEATURE, FEATURE_PORT_POWER, 1, vec![]),
            (Status::Success, 0)
        );
        assert_eq!(
            hub.handle(GuestPacket::StartInterruptReceiving { id: 3, endpoint: STATUS_CHANGE_EP }),
            [HostPacket::InterruptReceivingStatus {
                id: 3,
                status: Status::Success,
                endpoint: STATUS_CHANGE_EP,
            }]
        );
        assert_eq!(
            hub.handle(GuestPacket::StartInterruptReceiving { id: 4, endpoint: 0x82 }),
            [HostPacket::InterruptReceivingStatus {
                id: 4,
                status: Status::Invalid,
                endpoint: 0x82
            }]
        );
        assert_eq!(
            hub.handle(GuestPacket::StartIsoStream { id: 5, endpoint: 0x83 }),
            [HostPacket::IsoStreamStatus { id: 5, status: Status::Invalid, endpoint: 0x83 }]
        );
        assert_eq!(
            hub.handle(GuestPacket::Bulk {
                id: 6,
                endpoint: 0x02,
                length: 4,
                data: vec![1, 2, 3, 4]
            }),
            [HostPacket::Bulk {
                id: 6,
                endpoint: 0x02,
                status: Status::Stall,
                length: 0,
                data: Vec::new(),
            }]
        );
        assert_eq!(
            hub.handle(GuestPacket::Interrupt {
                id: 7,
                endpoint: STATUS_CHANGE_EP,
                length: 1,
                data: Vec::new()
            }),
            [HostPacket::Interrupt {
                id: 7,
                endpoint: STATUS_CHANGE_EP,
                status: Status::Stall,
                length: 0,
                data: Vec::new(),
            }]
        );
        let bad_ep = hub.handle(GuestPacket::Control {
            id: 8,
            endpoint: 0x81,
            setup: Setup {
                request_type: 0x80,
                request: GET_DESCRIPTOR,
                value: 0x0100,
                index: 0,
                length: 18,
            },
            data: Vec::new(),
        });
        assert!(matches!(
            bad_ep.as_slice(),
            [HostPacket::Control { status: Status::Stall, length: 0, .. }]
        ));
        let uncfg = hub.handle(GuestPacket::SetConfiguration { id: 9, configuration: 0 });
        assert!(matches!(
            uncfg.last(),
            Some(HostPacket::ConfigurationStatus {
                id: 9,
                status: Status::Success,
                configuration: 0
            })
        ));
        assert_eq!(
            control_in(&mut hub, 0xa3, GET_STATUS, 0, 1, 4),
            (Status::Success, vec![0, 0, 0, 0])
        );
        assert_eq!(
            hub.handle(GuestPacket::GetAltSetting { id: 10, interface: 0 }),
            [HostPacket::AltSettingStatus { id: 10, status: Status::Stall, interface: 0, alt: 0 }]
        );
        assert_eq!(
            hub.handle(GuestPacket::SetAltSetting { id: 11, interface: 0, alt: 0 }),
            [HostPacket::AltSettingStatus { id: 11, status: Status::Stall, interface: 0, alt: 0 }]
        );
        assert_eq!(
            hub.handle(GuestPacket::StartInterruptReceiving { id: 12, endpoint: STATUS_CHANGE_EP }),
            [HostPacket::InterruptReceivingStatus {
                id: 12,
                status: Status::Invalid,
                endpoint: STATUS_CHANGE_EP
            }]
        );
        let bad_cfg = hub.handle(GuestPacket::SetConfiguration { id: 13, configuration: 2 });
        assert_eq!(
            bad_cfg,
            [HostPacket::ConfigurationStatus { id: 13, status: Status::Stall, configuration: 0 }]
        );

        for &(rt, req, val, idx, len) in &[
            (0xc1, VENDOR_READ_REGISTER, 0, 1, u16::MAX),
            (0xc1, VENDOR_READ_REGISTER, 0, 0, u16::MAX),
            (0x80, GET_DESCRIPTOR, 0xffff, 0xffff, u16::MAX),
            (0xa3, GET_STATUS, 1, 1, 0),
        ] {
            let (status, data) = control_in(&mut hub, rt, req, val, idx, len);
            assert!(data.len() <= usize::from(len));
            assert_eq!(status, Status::Stall);
        }
    }
}
