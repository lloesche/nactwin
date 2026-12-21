//! The telematics box as a USB device: a CDC Ethernet (ECM) function with the box's identity.
//!
//! The head unit recognises the box by its USB product string and product id alone (its udev
//! rule `80-ATB-COND-START.rules` and the telematics box manager's own check, which compares
//! udev's `ID_MODEL`/`ID_MODEL_ID` with values from persistence, defaulting to these); the
//! vendor id is never checked. The unit takes the box's network interface as `usb0`, which
//! Linux's `cdc_ether` names so only for a locally administered MAC address.
//!
//! [`UsbDevice`] is the device's whole behaviour as a pure state machine: it takes the packets
//! QEMU's `usb-redir` sends ([`GuestPacket`]) and the frames the box's network delivers, and
//! answers with packets for QEMU and frames for the network. Bulk IN requests wait until a frame
//! is there, as a real device NAKs until it has data.

use std::collections::VecDeque;

use nac_link::usbredir::{
    DeviceConnect, Endpoint, EndpointInfo, EndpointType, GuestPacket, HostPacket, InterfaceInfo,
    Setup, Speed, Status,
};

/// The box's USB identity: the variant the head unit expects in a car with an ATB2 EU box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub vendor_id: u16,
    pub product_id: u16,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    /// The MAC address of the head unit's side of the link (`usb0`), as the box announces it.
    pub host_mac: [u8; 6],
}

impl Identity {
    /// The ATB2 EU: vendor `114f` (`SIERRA WIRELESS`), product id `0201`, product string
    /// `PSA PEUGEOT CITROEN`, matching the real car's telematics box.
    pub fn atb2_eu() -> Self {
        Self {
            vendor_id: 0x114f,
            product_id: 0x0201,
            manufacturer: "SIERRA WIRELESS".into(),
            product: "PSA PEUGEOT CITROEN".into(),
            serial: "NACTWIN0001".into(),
            host_mac: [0x02, 0x50, 0x53, 0x41, 0x00, 0x01],
        }
    }
}

/// Endpoint addresses and sizes of the function.
const NOTIFY_EP: u8 = 0x81;
const DATA_IN_EP: u8 = 0x82;
const DATA_OUT_EP: u8 = 0x02;
const NOTIFY_SIZE: u16 = 16;
const BULK_SIZE: u16 = 512;
/// The notification endpoint's polling interval: 2^(8-1) microframes, 16 ms.
const NOTIFY_INTERVAL: u8 = 8;
const COMM_INTERFACE: u8 = 0;
const DATA_INTERFACE: u8 = 1;
const CONFIGURATION: u8 = 1;
/// The largest Ethernet frame the function carries (`wMaxSegmentSize`).
pub const MAX_FRAME: usize = 1514;
/// Frames from the network kept while the head unit isn't reading; older ones are dropped, as
/// a device's buffer would overflow.
const RX_QUEUE: usize = 256;

/// String descriptor indexes.
const STRING_MANUFACTURER: u8 = 1;
const STRING_PRODUCT: u8 = 2;
const STRING_SERIAL: u8 = 3;
const STRING_MAC: u8 = 4;

/// USB standard requests and descriptor types used here.
const GET_STATUS: u8 = 0;
const CLEAR_FEATURE: u8 = 1;
const SET_FEATURE: u8 = 3;
const GET_DESCRIPTOR: u8 = 6;
const DESCRIPTOR_DEVICE: u8 = 1;
const DESCRIPTOR_CONFIGURATION: u8 = 2;
const DESCRIPTOR_STRING: u8 = 3;
/// CDC class requests the head unit's driver sends to the communication interface.
const SET_ETHERNET_MULTICAST_FILTERS: u8 = 0x40;
const SET_ETHERNET_PACKET_FILTER: u8 = 0x43;

/// What the device has to send after taking a packet or a frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// Packets for QEMU, in order.
    pub packets: Vec<HostPacket>,
    /// Frames the head unit sent, for the network.
    pub frames: Vec<Vec<u8>>,
}

/// The device's state.
#[derive(Debug)]
pub struct UsbDevice {
    identity: Identity,
    /// The active configuration: [`CONFIGURATION`], or 0 while unconfigured.
    configuration: u8,
    /// The data interface's alternate setting: 1 carries the network, 0 is idle.
    data_alt: u8,
    /// Bulk IN requests waiting for a frame: id and the most bytes they take.
    reads: VecDeque<(u64, u32)>,
    /// Frames waiting for a bulk IN request.
    received: VecDeque<Vec<u8>>,
}

impl UsbDevice {
    pub fn new(identity: Identity) -> Self {
        // Configured from the start, as a device the host's kernel has already set up.
        Self {
            identity,
            configuration: CONFIGURATION,
            data_alt: 0,
            reads: VecDeque::new(),
            received: VecDeque::new(),
        }
    }

    /// What the device says when its link comes up, after both hellos: its endpoints and
    /// interfaces, then that it is connected (the protocol's order).
    pub fn connect(&self) -> Vec<HostPacket> {
        vec![
            HostPacket::EpInfo(self.endpoint_info()),
            HostPacket::InterfaceInfo(self.interface_info()),
            HostPacket::DeviceConnect(DeviceConnect {
                speed: Speed::High,
                class: 0x02,
                subclass: 0,
                protocol: 0,
                vendor_id: self.identity.vendor_id,
                product_id: self.identity.product_id,
                device_version: 0x0100,
            }),
        ]
    }

    /// Handles a packet from QEMU.
    pub fn handle(&mut self, packet: GuestPacket) -> Output {
        let mut out = Output::default();
        match packet {
            GuestPacket::Hello { .. } => {}
            GuestPacket::Reset => self.reset(),
            // Configuration 1, or 0: unconfigured. Either way the data interface starts idle.
            GuestPacket::SetConfiguration { id, configuration } => {
                let valid = matches!(configuration, 0 | CONFIGURATION);
                if valid {
                    self.cancel_reads(&mut out);
                    self.set_data_alt(0);
                    self.configuration = configuration;
                    out.packets.extend(self.info());
                }
                out.packets.push(HostPacket::ConfigurationStatus {
                    id,
                    status: if valid { Status::Success } else { Status::Stall },
                    configuration: self.configuration,
                });
            }
            GuestPacket::GetConfiguration { id } => {
                out.packets.push(HostPacket::ConfigurationStatus {
                    id,
                    status: Status::Success,
                    configuration: self.configuration,
                });
            }
            GuestPacket::SetAltSetting { id, interface, alt } => {
                let valid = self.configuration == CONFIGURATION
                    && match interface {
                        COMM_INTERFACE => alt == 0,
                        DATA_INTERFACE => alt <= 1,
                        _ => false,
                    };
                if valid {
                    if interface == DATA_INTERFACE {
                        self.cancel_reads(&mut out);
                        self.set_data_alt(alt);
                    }
                    out.packets.extend(self.info());
                }
                let status = if valid { Status::Success } else { Status::Stall };
                out.packets.push(HostPacket::AltSettingStatus { id, status, interface, alt });
                if valid && interface == DATA_INTERFACE && alt == 1 {
                    out.packets.extend(self.link_notifications());
                }
            }
            GuestPacket::GetAltSetting { id, interface } => {
                let (status, alt) = match interface {
                    COMM_INTERFACE => (Status::Success, 0),
                    DATA_INTERFACE => (Status::Success, self.data_alt),
                    _ => (Status::Stall, 0),
                };
                out.packets.push(HostPacket::AltSettingStatus { id, status, interface, alt });
            }
            GuestPacket::StartInterruptReceiving { id, endpoint } => {
                let status = if endpoint == NOTIFY_EP { Status::Success } else { Status::Invalid };
                out.packets.push(HostPacket::InterruptReceivingStatus { id, status, endpoint });
                if status == Status::Success {
                    out.packets.extend(self.link_notifications());
                }
            }
            GuestPacket::StopInterruptReceiving { id, endpoint } => {
                out.packets.push(HostPacket::InterruptReceivingStatus {
                    id,
                    status: Status::Success,
                    endpoint,
                });
            }
            GuestPacket::CancelDataPacket { id } => {
                if let Some(at) = self.reads.iter().position(|&(read, _)| read == id) {
                    self.reads.remove(at);
                    out.packets.push(bulk_reply(id, DATA_IN_EP, Status::Cancelled, Vec::new()));
                }
            }
            GuestPacket::Control { id, endpoint, setup, .. } => {
                let (status, data) = self.control(&setup);
                let length = if status != Status::Success {
                    0
                } else if setup.is_in() {
                    data.len() as u16
                } else {
                    setup.length
                };
                out.packets.push(HostPacket::Control { id, endpoint, setup, status, length, data });
            }
            GuestPacket::Bulk { id, endpoint: DATA_OUT_EP, data, .. } if self.data_alt == 1 => {
                let length = data.len() as u32;
                if !data.is_empty() {
                    out.frames.push(data);
                }
                out.packets.push(HostPacket::Bulk {
                    id,
                    endpoint: DATA_OUT_EP,
                    status: Status::Success,
                    length,
                    data: Vec::new(),
                });
            }
            GuestPacket::Bulk { id, endpoint: DATA_IN_EP, length, .. } if self.data_alt == 1 => {
                self.reads.push_back((id, length));
                self.deliver(&mut out);
            }
            GuestPacket::Bulk { id, endpoint, .. } => {
                out.packets.push(bulk_reply(id, endpoint, Status::Stall, Vec::new()));
            }
            GuestPacket::StartIsoStream { id, endpoint }
            | GuestPacket::StopIsoStream { id, endpoint } => {
                out.packets.push(HostPacket::IsoStreamStatus {
                    id,
                    status: Status::Invalid,
                    endpoint,
                });
            }
            GuestPacket::Interrupt { id, endpoint, .. } => {
                out.packets.push(HostPacket::Interrupt {
                    id,
                    endpoint,
                    status: Status::Stall,
                    length: 0,
                    data: Vec::new(),
                });
            }
            GuestPacket::Other { .. } => {}
        }
        out
    }

    /// Takes a frame from the box's network for the head unit.
    pub fn receive(&mut self, frame: Vec<u8>) -> Output {
        let mut out = Output::default();
        if self.data_alt != 1 {
            return out;
        }
        if self.received.len() == RX_QUEUE {
            self.received.pop_front();
        }
        self.received.push_back(frame);
        self.deliver(&mut out);
        out
    }

    /// Completes waiting reads with waiting frames.
    fn deliver(&mut self, out: &mut Output) {
        while !self.reads.is_empty() && !self.received.is_empty() {
            let (id, length) = self.reads.pop_front().expect("a waiting read");
            let mut frame = self.received.pop_front().expect("a waiting frame");
            frame.truncate(length as usize);
            out.packets.push(bulk_reply(id, DATA_IN_EP, Status::Success, frame));
        }
    }

    fn cancel_reads(&mut self, out: &mut Output) {
        for (id, _) in self.reads.drain(..) {
            out.packets.push(bulk_reply(id, DATA_IN_EP, Status::Cancelled, Vec::new()));
        }
    }

    fn set_data_alt(&mut self, alt: u8) {
        self.data_alt = alt;
        if alt == 0 {
            self.received.clear();
        }
    }

    fn reset(&mut self) {
        self.set_data_alt(0);
        self.reads.clear();
    }

    /// Endpoint and interface information for the current alternate settings.
    fn info(&self) -> [HostPacket; 2] {
        [HostPacket::EpInfo(self.endpoint_info()), HostPacket::InterfaceInfo(self.interface_info())]
    }

    fn endpoint_info(&self) -> EndpointInfo {
        let control = |address| Endpoint {
            address,
            kind: EndpointType::Control,
            interval: 0,
            interface: 0,
            max_packet_size: 64,
        };
        let mut endpoints = vec![control(0x00), control(0x80)];
        if self.configuration == CONFIGURATION {
            endpoints.push(Endpoint {
                address: NOTIFY_EP,
                kind: EndpointType::Interrupt,
                interval: NOTIFY_INTERVAL,
                interface: COMM_INTERFACE,
                max_packet_size: NOTIFY_SIZE,
            });
        }
        if self.data_alt == 1 {
            for address in [DATA_IN_EP, DATA_OUT_EP] {
                endpoints.push(Endpoint {
                    address,
                    kind: EndpointType::Bulk,
                    interval: 0,
                    interface: DATA_INTERFACE,
                    max_packet_size: BULK_SIZE,
                });
            }
        }
        EndpointInfo { endpoints }
    }

    /// The interfaces of the active configuration: none while unconfigured.
    fn interface_info(&self) -> InterfaceInfo {
        let interfaces = match self.configuration {
            CONFIGURATION => {
                vec![[COMM_INTERFACE, 0x02, 0x06, 0x00], [DATA_INTERFACE, 0x0a, 0x00, 0x00]]
            }
            _ => Vec::new(),
        };
        InterfaceInfo { interfaces }
    }

    /// The link is up, at high speed: NETWORK_CONNECTION and CONNECTION_SPEED_CHANGE.
    fn link_notifications(&self) -> Vec<HostPacket> {
        let notification = |code: u8, value: u16, data: &[u8]| {
            let mut bytes = vec![0xa1, code];
            bytes.extend(value.to_le_bytes());
            bytes.extend(u16::from(COMM_INTERFACE).to_le_bytes());
            bytes.extend((data.len() as u16).to_le_bytes());
            bytes.extend(data);
            let length = bytes.len() as u16;
            HostPacket::Interrupt {
                id: 0,
                endpoint: NOTIFY_EP,
                status: Status::Success,
                length,
                data: bytes,
            }
        };
        let bit_rate = 480_000_000u32.to_le_bytes();
        vec![notification(0x00, 1, &[]), notification(0x2a, 0, &[bit_rate, bit_rate].concat())]
    }

    /// A control transfer: its status and, for IN, the data (at most what was asked for).
    fn control(&self, setup: &Setup) -> (Status, Vec<u8>) {
        let reply = match (setup.request_type, setup.request) {
            (0x80, GET_DESCRIPTOR) => self.descriptor(setup.value),
            (0x80..=0x82, GET_STATUS) => Some(vec![0, 0]),
            (0x00..=0x02, CLEAR_FEATURE | SET_FEATURE) => Some(Vec::new()),
            (0x21, SET_ETHERNET_PACKET_FILTER | SET_ETHERNET_MULTICAST_FILTERS) => Some(Vec::new()),
            _ => None,
        };
        match reply {
            Some(mut data) => {
                data.truncate(usize::from(setup.length));
                (Status::Success, if setup.is_in() { data } else { Vec::new() })
            }
            None => (Status::Stall, Vec::new()),
        }
    }

    fn descriptor(&self, value: u16) -> Option<Vec<u8>> {
        let [index, kind] = value.to_le_bytes();
        match kind {
            DESCRIPTOR_DEVICE => Some(self.device_descriptor()),
            DESCRIPTOR_CONFIGURATION if index == 0 => Some(configuration_descriptor()),
            DESCRIPTOR_STRING => self.string(index),
            _ => None,
        }
    }

    fn device_descriptor(&self) -> Vec<u8> {
        let mut d = vec![18, DESCRIPTOR_DEVICE, 0x00, 0x02, 0x02, 0x00, 0x00, 64];
        d.extend(self.identity.vendor_id.to_le_bytes());
        d.extend(self.identity.product_id.to_le_bytes());
        d.extend(0x0100u16.to_le_bytes());
        d.extend([STRING_MANUFACTURER, STRING_PRODUCT, STRING_SERIAL, 1]);
        d
    }

    fn string(&self, index: u8) -> Option<Vec<u8>> {
        let text = match index {
            // The supported languages: US English.
            0 => return Some(vec![4, DESCRIPTOR_STRING, 0x09, 0x04]),
            STRING_MANUFACTURER => self.identity.manufacturer.clone(),
            STRING_PRODUCT => self.identity.product.clone(),
            STRING_SERIAL => self.identity.serial.clone(),
            STRING_MAC => self.identity.host_mac.iter().map(|b| format!("{b:02X}")).collect(),
            _ => return None,
        };
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut d = vec![(2 + 2 * units.len()) as u8, DESCRIPTOR_STRING];
        d.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
        Some(d)
    }
}

/// Configuration 1: the communication interface (ECM) with its notification endpoint and the
/// data interface, without endpoints in alternate setting 0 and with the bulk pair in 1.
fn configuration_descriptor() -> Vec<u8> {
    let interface = |number, alt, endpoints, class, subclass| {
        vec![9, 4, number, alt, endpoints, class, subclass, 0, 0]
    };
    let endpoint = |address, attributes, size: u16, interval| {
        let [low, high] = size.to_le_bytes();
        vec![7, 5, address, attributes, low, high, interval]
    };
    let [segment_low, segment_high] = (MAX_FRAME as u16).to_le_bytes();
    let body = [
        interface(COMM_INTERFACE, 0, 1, 0x02, 0x06),
        vec![5, 0x24, 0x00, 0x10, 0x01], // CDC header, release 1.10
        vec![5, 0x24, 0x06, COMM_INTERFACE, DATA_INTERFACE], // union
        vec![13, 0x24, 0x0f, STRING_MAC, 0, 0, 0, 0, segment_low, segment_high, 0, 0, 0],
        endpoint(NOTIFY_EP, 0x03, NOTIFY_SIZE, NOTIFY_INTERVAL),
        interface(DATA_INTERFACE, 0, 0, 0x0a, 0x00),
        interface(DATA_INTERFACE, 1, 2, 0x0a, 0x00),
        endpoint(DATA_IN_EP, 0x02, BULK_SIZE, 0),
        endpoint(DATA_OUT_EP, 0x02, BULK_SIZE, 0),
    ]
    .concat();
    let total = (9 + body.len()) as u16;
    let [total_low, total_high] = total.to_le_bytes();
    // Two interfaces, configuration 1, self-powered, 100 mA.
    let mut d =
        vec![9, DESCRIPTOR_CONFIGURATION, total_low, total_high, 2, CONFIGURATION, 0, 0xc0, 50];
    d.extend(body);
    d
}

fn bulk_reply(id: u64, endpoint: u8, status: Status, data: Vec<u8>) -> HostPacket {
    HostPacket::Bulk { id, endpoint, status, length: data.len() as u32, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> UsbDevice {
        UsbDevice::new(Identity::atb2_eu())
    }

    fn get(device: &UsbDevice, value: u16, length: u16) -> (Status, Vec<u8>) {
        let setup = Setup { request_type: 0x80, request: GET_DESCRIPTOR, value, index: 0, length };
        device.control(&setup)
    }

    fn string(device: &UsbDevice, index: u8) -> String {
        let (status, data) = get(device, 0x0300 | u16::from(index), 255);
        assert_eq!(status, Status::Success);
        let units: Vec<u16> =
            data[2..].chunks(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        String::from_utf16(&units).unwrap()
    }

    fn up(device: &mut UsbDevice) {
        device.handle(GuestPacket::SetAltSetting { id: 1, interface: 1, alt: 1 });
    }

    #[test]
    fn identifies_as_the_atb2_eu() {
        let device = device();
        let (_, descriptor) = get(&device, 0x0100, 18);
        assert_eq!(&descriptor[8..12], &[0x4f, 0x11, 0x01, 0x02]);
        assert_eq!(string(&device, STRING_MANUFACTURER), "SIERRA WIRELESS");
        assert_eq!(string(&device, STRING_PRODUCT), "PSA PEUGEOT CITROEN");
        // A locally administered address, so Linux names the interface usb0.
        let mac = string(&device, STRING_MAC);
        assert_eq!(mac, "025053410001");
        assert_eq!(u8::from_str_radix(&mac[..2], 16).unwrap() & 0x02, 0x02);
    }

    #[test]
    fn configuration_is_a_cdc_ethernet_function_of_consistent_length() {
        let config = configuration_descriptor();
        assert_eq!(usize::from(u16::from_le_bytes([config[2], config[3]])), config.len());
        let mut at = 0;
        let mut kinds = Vec::new();
        while at < config.len() {
            kinds.push((config[at + 1], config.get(at + 2).copied()));
            at += usize::from(config[at]);
        }
        assert_eq!(at, config.len());
        assert!(kinds.contains(&(0x24, Some(0x0f))), "an Ethernet functional descriptor");
        assert_eq!(kinds.iter().filter(|(kind, _)| *kind == 5).count(), 3);
    }

    #[test]
    fn answers_no_more_than_asked_and_stalls_unknown_requests() {
        let device = device();
        assert_eq!(get(&device, 0x0200, 9).1.len(), 9);
        assert_eq!(get(&device, 0x0600, 10).0, Status::Stall);
        let vendor = Setup { request_type: 0xc0, request: 1, value: 0, index: 0, length: 4 };
        assert_eq!(device.control(&vendor).0, Status::Stall);
        let filter = Setup {
            request_type: 0x21,
            request: SET_ETHERNET_PACKET_FILTER,
            value: 0x0e,
            index: 0,
            length: 0,
        };
        assert_eq!(device.control(&filter), (Status::Success, vec![]));
    }

    #[test]
    fn connects_with_endpoint_and_interface_info_first() {
        let packets = device().connect();
        assert!(matches!(packets[0], HostPacket::EpInfo(_)));
        assert!(matches!(packets[1], HostPacket::InterfaceInfo(_)));
        assert!(matches!(
            packets[2],
            HostPacket::DeviceConnect(DeviceConnect { vendor_id: 0x114f, product_id: 0x0201, .. })
        ));
    }

    #[test]
    fn the_data_interface_opens_with_the_link_up() {
        let mut device = device();
        let out = device.handle(GuestPacket::SetAltSetting { id: 4, interface: 1, alt: 1 });
        let HostPacket::EpInfo(info) = &out.packets[0] else { panic!("{out:?}") };
        assert!(info.endpoints.iter().any(|ep| ep.address == DATA_IN_EP));
        assert!(matches!(
            out.packets[2],
            HostPacket::AltSettingStatus { id: 4, status: Status::Success, interface: 1, alt: 1 }
        ));
        let HostPacket::Interrupt { data, .. } = &out.packets[3] else { panic!("{out:?}") };
        assert_eq!(&data[..4], &[0xa1, 0x00, 0x01, 0x00], "NETWORK_CONNECTION, connected");
        let bad = device.handle(GuestPacket::SetAltSetting { id: 5, interface: 1, alt: 2 });
        assert!(matches!(
            bad.packets[0],
            HostPacket::AltSettingStatus { status: Status::Stall, .. }
        ));
    }

    #[test]
    fn frames_flow_both_ways_once_the_data_interface_is_open() {
        let mut device = device();
        assert!(device.receive(vec![1; 60]).packets.is_empty(), "dropped while closed");
        up(&mut device);

        let sent = device.handle(GuestPacket::Bulk {
            id: 10,
            endpoint: DATA_OUT_EP,
            length: 3,
            data: vec![1, 2, 3],
        });
        assert_eq!(sent.frames, vec![vec![1, 2, 3]]);
        assert!(matches!(sent.packets[0], HostPacket::Bulk { id: 10, length: 3, .. }));

        // A read waits for a frame; a frame waits for a read.
        let read = GuestPacket::Bulk { id: 11, endpoint: DATA_IN_EP, length: 2048, data: vec![] };
        assert!(device.handle(read).packets.is_empty());
        let out = device.receive(vec![9; 64]);
        assert_eq!(out.packets, vec![bulk_reply(11, DATA_IN_EP, Status::Success, vec![9; 64])]);
        assert!(device.receive(vec![8; 64]).packets.is_empty());
        let read = GuestPacket::Bulk { id: 12, endpoint: DATA_IN_EP, length: 2048, data: vec![] };
        assert_eq!(device.handle(read).packets.len(), 1);
    }

    #[test]
    fn unconfigured_it_has_no_interfaces_and_its_reads_are_cancelled() {
        let mut device = device();
        up(&mut device);
        device.handle(GuestPacket::Bulk { id: 7, endpoint: DATA_IN_EP, length: 64, data: vec![] });
        let out = device.handle(GuestPacket::SetConfiguration { id: 8, configuration: 0 });
        assert_eq!(out.packets[0], bulk_reply(7, DATA_IN_EP, Status::Cancelled, vec![]));
        let HostPacket::InterfaceInfo(info) = &out.packets[2] else { panic!("{out:?}") };
        assert!(info.interfaces.is_empty());
        assert!(matches!(
            out.packets[3],
            HostPacket::ConfigurationStatus { id: 8, status: Status::Success, configuration: 0 }
        ));
        let alt = device.handle(GuestPacket::SetAltSetting { id: 9, interface: 1, alt: 1 });
        assert!(matches!(
            alt.packets[0],
            HostPacket::AltSettingStatus { status: Status::Stall, .. }
        ));
        let out = device.handle(GuestPacket::SetConfiguration { id: 10, configuration: 1 });
        let HostPacket::InterfaceInfo(info) = &out.packets[1] else { panic!("{out:?}") };
        assert_eq!(info.interfaces.len(), 2);
        let bad = device.handle(GuestPacket::SetConfiguration { id: 11, configuration: 2 });
        assert!(matches!(
            bad.packets[0],
            HostPacket::ConfigurationStatus { status: Status::Stall, .. }
        ));
    }

    #[test]
    fn cancelled_reads_are_answered_once() {
        let mut device = device();
        up(&mut device);
        let read = GuestPacket::Bulk { id: 20, endpoint: DATA_IN_EP, length: 2048, data: vec![] };
        device.handle(read);
        let out = device.handle(GuestPacket::CancelDataPacket { id: 20 });
        assert_eq!(out.packets, vec![bulk_reply(20, DATA_IN_EP, Status::Cancelled, vec![])]);
        assert!(device.handle(GuestPacket::CancelDataPacket { id: 20 }).packets.is_empty());
    }

    #[test]
    fn a_full_receive_queue_drops_the_oldest_frame() {
        let mut device = device();
        up(&mut device);
        for i in 0..=RX_QUEUE {
            device.receive(vec![i as u8]);
        }
        let read = GuestPacket::Bulk { id: 1, endpoint: DATA_IN_EP, length: 2048, data: vec![] };
        let out = device.handle(read);
        assert_eq!(out.packets, vec![bulk_reply(1, DATA_IN_EP, Status::Success, vec![1])]);
    }

    #[test]
    fn notifications_start_with_interrupt_receiving() {
        let mut device = device();
        let out =
            device.handle(GuestPacket::StartInterruptReceiving { id: 0, endpoint: NOTIFY_EP });
        assert!(matches!(
            out.packets[0],
            HostPacket::InterruptReceivingStatus { status: Status::Success, .. }
        ));
        assert_eq!(out.packets.len(), 3);
    }

    #[test]
    fn control_out_reports_transferred_length_on_success_and_zero_on_stall() {
        let mut device = device();
        let ok_setup = Setup {
            request_type: 0x21,
            request: SET_ETHERNET_PACKET_FILTER,
            value: 0x0e,
            index: 0,
            length: 4,
        };
        let out = device.handle(GuestPacket::Control {
            id: 1,
            endpoint: 0,
            setup: ok_setup,
            data: vec![0; 4],
        });
        assert!(matches!(
            &out.packets[0],
            HostPacket::Control { id: 1, status: Status::Success, length: 4, data, .. }
            if data.is_empty()
        ));

        let bad_setup = Setup { request_type: 0x40, request: 0x99, value: 0, index: 0, length: 4 };
        let out = device.handle(GuestPacket::Control {
            id: 2,
            endpoint: 0,
            setup: bad_setup,
            data: vec![0; 4],
        });
        assert!(matches!(
            &out.packets[0],
            HostPacket::Control { id: 2, status: Status::Stall, length: 0, data, .. }
            if data.is_empty()
        ));
    }

    #[test]
    fn refuses_isochronous_streams_and_stalls_direct_interrupt_transfers() {
        let mut device = device();
        let iso = device.handle(GuestPacket::StartIsoStream { id: 10, endpoint: 0x83 });
        assert_eq!(
            iso.packets,
            [HostPacket::IsoStreamStatus { id: 10, status: Status::Invalid, endpoint: 0x83 }]
        );
        let intr = device.handle(GuestPacket::Interrupt {
            id: 11,
            endpoint: NOTIFY_EP,
            length: 16,
            data: Vec::new(),
        });
        assert_eq!(
            intr.packets,
            [HostPacket::Interrupt {
                id: 11,
                endpoint: NOTIFY_EP,
                status: Status::Stall,
                length: 0,
                data: Vec::new(),
            }]
        );
    }
}
