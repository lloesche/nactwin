//! The chip's Wi-Fi, UniFi, with the logic of its driver: what the guest's `unifi_sdio` relays.
//!
//! On the unit, CSR's UniFi driver (`unifi_sdio.ko`) runs the chip's Wi-Fi service and its user
//! space SME, `unifi_helper`, drives it through `/dev/unifi0`: Synergy primitives for the driver's
//! router ([`router`]), which passes HIP signals ([`hip`]) to the chip and back, brings the chip
//! up and adds the network interfaces. In the emulator the driver in the guest only relays (see
//! `emu/kernel/modules/csr/unifi_sdio.c`), and this is the rest: the router, the driver's ioctls,
//! wireless extensions ([`wireless`]) and proc file, and the chip ([`chip`]).

pub mod call;
pub mod chip;
pub mod hip;
pub mod mib;
pub mod network;
pub mod router;
pub mod station;
pub mod wire;
pub mod wireless;
pub mod wpa;

use std::collections::BTreeMap;
use std::time::Instant;

use crate::link::{Carrier, Device, WifiEvent};
use call::{Call, ioctl};
use chip::Chip;
use hip::Signal;
pub use network::{Control, Network, NetworkError, Security};
use router::{Primitive, Reply, Request, Versions};
use station::{Effects, Station};

/// The driver's build and the version of the host interface protocol it speaks.
const DRIVER_BUILD: &str = "7.1.12";
const HIP_VERSION: u32 = 0x0A00;
/// The chip's Wi-Fi as it reports itself.
const VERSIONS: Versions = Versions {
    chip_id: 0x4422,
    chip_version: 0x44,
    firmware_build: chip::FIRMWARE_BUILD,
    firmware_hip: HIP_VERSION,
    router_build: DRIVER_BUILD,
    router_hip: HIP_VERSION,
};
/// The SME's network interfaces: tags 0 to 2 (the station, the P2P device, the hotspot).
const INTERFACES: usize = 3;

const EINVAL: i32 = -22;
const ENOTTY: i32 = -25;
const ENODEV: i32 = -19;

/// What the Wi-Fi does for the guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Bytes for an open of a Wi-Fi device to read.
    Read { client: u32, bytes: Vec<u8> },
    /// The answer to a call of the driver.
    Return { call: u32, status: i32, bytes: Vec<u8> },
    /// The network interface of the SME's interface `index` is registered with this address,
    /// or not.
    Interface { index: u32, present: bool, address: [u8; 6] },
    /// A carrier change and/or wireless extension event for `index`.
    Event { index: u32, carrier: Carrier, event: Option<WifiEvent> },
    /// An Ethernet frame received on `index` (to be injected into the guest netdev).
    Receive { index: u32, frame: Vec<u8> },
    /// An authorized Ethernet frame transmitted by the guest station for the host slirp network.
    NetSend { frame: Vec<u8> },
}

/// What the Wi-Fi did: its outputs and lines for the log.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub outputs: Vec<Output>,
    pub notices: Vec<String>,
}

impl Outcome {
    fn notice(&mut self, notice: String) {
        self.notices.push(notice);
    }

    fn output(&mut self, output: Output) {
        self.outputs.push(output);
    }
}

/// A network interface the SME added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Interface {
    address: [u8; 6],
    mode: wireless::Mode,
}

/// The chip's Wi-Fi and its driver.
#[derive(Debug)]
pub struct Wifi {
    /// The opens of the driver's devices.
    clients: BTreeMap<u32, Device>,
    /// The open the SME declared itself on.
    sme: Option<u32>,
    /// The SME's network interfaces, by tag.
    interfaces: [Option<Interface>; INTERFACES],
    /// The EtherTypes whose received frames go to the SME, by subscription handle.
    subscriptions: BTreeMap<u8, (u16, u16)>,
    chip: Chip,
    /// Station (`unifi0`, interface 0) virtual AP, WEXT association and WPA2-PSK state.
    station: Station,
}

impl Default for Wifi {
    fn default() -> Self {
        Self::new()
    }
}

impl Wifi {
    /// The Wi-Fi as its driver finds it when it loads, with an empty virtual air.
    pub fn new() -> Self {
        Self::with_network(Network::default())
    }

    /// The Wi-Fi as its driver finds it when it loads, with initial virtual network `network`.
    pub fn with_network(network: Network) -> Self {
        Self {
            clients: BTreeMap::new(),
            sme: None,
            interfaces: [None; INTERFACES],
            subscriptions: BTreeMap::new(),
            chip: Chip::new(),
            station: Station::new(network),
        }
    }

    /// Live-updates the virtual Wi-Fi network configuration.
    pub fn set_network(&mut self, network: Network) -> Outcome {
        let mut outcome = Outcome::default();
        let effects = self.station.set_network(network);
        apply_station_effects(effects, &mut outcome);
        outcome
    }

    /// Next timer deadline for the Wi-Fi side (WPA2 4-way handshake timers).
    pub fn deadline(&self) -> Option<Instant> {
        self.station.deadline()
    }

    /// Runs the Wi-Fi timers when `now` reaches [`Self::deadline`].
    pub fn timer(&mut self, now: Instant) -> Outcome {
        let mut outcome = Outcome::default();
        let effects = self.station.timer(now);
        apply_station_effects(effects, &mut outcome);
        outcome
    }

    /// An Ethernet frame transmitted by the guest on `index`.
    pub fn transmit(&mut self, index: u32, frame: Vec<u8>, now: Instant) -> Outcome {
        let mut outcome = Outcome::default();
        if index == 0 {
            let effects = self.station.transmit(frame, now);
            apply_station_effects(effects, &mut outcome);
        }
        outcome
    }

    /// An Ethernet frame received from the host slirp network for the station.
    pub fn net_receive(&mut self, frame: Vec<u8>) -> Outcome {
        let mut outcome = Outcome::default();
        let effects = self.station.net_receive(frame);
        apply_station_effects(effects, &mut outcome);
        outcome
    }

    pub fn opened(&mut self, client: u32, device: Device) -> Outcome {
        self.clients.insert(client, device);
        let mut outcome = Outcome::default();
        outcome.notice(format!("{} opened ({client})", path(device)));
        outcome
    }

    pub fn closed(&mut self, client: u32) -> Outcome {
        let mut outcome = Outcome::default();
        let device = self.clients.remove(&client);
        outcome.notice(format!("{} closed ({client})", device.map_or("?", path)));
        if self.sme == Some(client) {
            outcome.notice("the SME has gone".into());
            self.sme = None;
        }
        outcome
    }

    /// A write of a client: a primitive for the router from the SME.
    pub fn write(&mut self, client: u32, bytes: &[u8]) -> Outcome {
        let mut outcome = Outcome::default();
        let primitive = match Primitive::parse(bytes) {
            Ok(primitive) => primitive,
            Err(err) => {
                outcome.notice(format!("({client}) wrote {bytes:02x?}: {err}"));
                return outcome;
            }
        };
        let name = match primitive.class {
            router::class::ROUTER => router::router_kind::name(primitive.kind),
            _ => router::kind::name(primitive.kind),
        };
        let request = match Request::parse(&primitive) {
            Ok(request) => request,
            Err(err) => {
                outcome.notice(format!("SME: {name} {bytes:02x?}: {err}"));
                return outcome;
            }
        };
        let Some(request) = request else {
            outcome.notice(format!(
                "SME: {name} (class {:#06x}, type {:#06x}) {:02x?}",
                primitive.class, primitive.kind, primitive.fields
            ));
            return outcome;
        };
        let route = primitive.route.reply();
        for reply in self.request(request, &mut outcome) {
            if !matches!(reply, Reply::HipInd { .. }) {
                outcome.notice(format!("driver: {reply:?}"));
            }
            match reply.encode(route) {
                Ok(primitive) => {
                    outcome.output(Output::Read { client, bytes: router::read(&primitive) });
                }
                Err(err) => outcome.notice(format!("driver: {err} dropped")),
            }
        }
        outcome
    }

    /// Does what the SME asks; returns the replies.
    fn request(&mut self, request: Request, outcome: &mut Outcome) -> Vec<Reply> {
        if !matches!(request, Request::Hip { .. }) {
            outcome.notice(format!("SME: {request:?}"));
        }
        match request {
            Request::WifiOn { client, .. } => {
                self.chip = Chip::new();
                vec![Reply::WifiOnInd { client, status: 0, versions: VERSIONS }]
            }
            Request::WifiOnResponse { client, status } => {
                vec![Reply::WifiOnCfm { client, status }]
            }
            Request::WifiOff { client } => {
                for index in 0..INTERFACES {
                    self.interface(index, None, outcome);
                }
                vec![Reply::WifiOffCfm { client }]
            }
            Request::WifiOffResponse { .. } => Vec::new(),
            Request::Capabilities { client } => {
                vec![Reply::CapabilitiesCfm { client, command_queue: 0, traffic_queue: 0 }]
            }
            Request::InterfaceAdd { tag, client, address } => {
                let status = self.interface(usize::from(tag), Some(address), outcome);
                vec![Reply::InterfaceAddCfm { client, tag, status }]
            }
            Request::InterfaceDel { tag, client } => {
                let status = self.interface(usize::from(tag), None, outcome);
                vec![Reply::InterfaceDelCfm { client, tag, status }]
            }
            Request::VifAdd { tag, client, .. } => {
                vec![Reply::VifAddCfm { client, tag, status: 0 }]
            }
            Request::VifDel { tag, client, .. } => {
                vec![Reply::VifDelCfm { client, tag, status: 0 }]
            }
            Request::PortConfigure { tag, client, address } => {
                vec![Reply::PortConfigureCfm { client, tag, status: 0, address }]
            }
            // The chip has cached no MIB file of a configuration layer: the SME takes its own.
            Request::MibFileFetch { client } => vec![Reply::MibFileFetchCfm { client, status: 0 }],
            Request::ModeSet { tag, master } => {
                let mode = if master { wireless::Mode::Master } else { wireless::Mode::Managed };
                if let Some(Some(interface)) = self.interfaces.get_mut(usize::from(tag)) {
                    interface.mode = mode;
                }
                Vec::new()
            }
            Request::Hip { signal, data } => self.hip(&signal, &data, outcome),
            // The air is empty: nothing will come of it, but the SME is told it will.
            Request::MaPacketSubscribe { tag, protocol } => {
                let handle = (0..=u8::MAX).find(|handle| !self.subscriptions.contains_key(handle));
                let Some(handle) = handle else {
                    return vec![Reply::MaPacketSubscribeCfm { tag, handle: 0, status: 1 }];
                };
                self.subscriptions.insert(handle, (tag, protocol));
                vec![Reply::MaPacketSubscribeCfm { tag, handle, status: 0 }]
            }
            Request::MaPacketUnsubscribe { tag, handle } => {
                let status = u16::from(self.subscriptions.remove(&handle).is_none());
                vec![Reply::MaPacketUnsubscribeCfm { tag, status }]
            }
        }
    }

    /// Passes a HIP signal to the chip; returns its answer.
    fn hip(&mut self, bytes: &[u8], data: &[Vec<u8>; 2], outcome: &mut Outcome) -> Vec<Reply> {
        let signal = match Signal::parse(bytes) {
            Ok(signal) => signal,
            Err(err) => {
                outcome.notice(format!("SME: HIP signal {bytes:02x?}: {err}"));
                return Vec::new();
            }
        };
        let answer = self.chip.signal(&signal, data);
        outcome.notice(format!("SME: {} ({:#06x}): {}", signal.name(), signal.id, answer.notice));
        answer
            .signals
            .into_iter()
            .filter_map(|(signal, data)| match signal.encode(&data) {
                Ok(packed) => {
                    outcome.notice(format!("chip: {}", signal.name()));
                    Some(Reply::HipInd { signal: packed, data })
                }
                Err(err) => {
                    outcome.notice(format!("chip: {}: {err} dropped", signal.name()));
                    None
                }
            })
            .collect()
    }

    /// Registers the network interface of the SME's interface `index` with `address`, or
    /// unregisters it; returns the status for the SME.
    fn interface(&mut self, index: usize, address: Option<[u8; 6]>, outcome: &mut Outcome) -> u16 {
        let Some(slot) = self.interfaces.get_mut(index) else { return 1 };
        if slot.map(|interface| interface.address) == address {
            return 0;
        }
        *slot = address.map(|address| Interface { address, mode: wireless::Mode::Managed });
        if index == 0 {
            self.station.set_interface(address);
        }
        let index = u32::try_from(index).expect("three interfaces");
        outcome.output(Output::Interface {
            index,
            present: address.is_some(),
            address: address.unwrap_or_default(),
        });
        0
    }

    /// A call of the driver: what it asks, answered.
    pub fn call(&mut self, call: u32, request: &[u8]) -> Outcome {
        self.call_at(call, request, Instant::now())
    }

    /// A call of the driver at `now` (used for deterministic handshake timers).
    pub fn call_at(&mut self, call: u32, request: &[u8], now: Instant) -> Outcome {
        let mut outcome = Outcome::default();
        let mut station_effects = Effects::default();
        let (status, bytes) = match Call::parse(request) {
            Ok(Call::Ioctl { client, command, argument }) => {
                self.ioctl(client, command, &argument, &mut outcome)
            }
            Ok(Call::Wireless { interface, command, request, extra }) => {
                let mode = self
                    .interfaces
                    .get(usize::from(interface))
                    .and_then(|interface| interface.map(|interface| interface.mode))
                    .unwrap_or(wireless::Mode::Managed);
                let answer = if interface == 0 {
                    let (answer, effects) =
                        self.station.wireless(command, request, &extra, mode, now);
                    station_effects = effects;
                    answer
                } else {
                    wireless::answer(command, request, mode)
                };
                outcome.notice(format!(
                    "unifi{interface}: wireless {command:#06x}: {}",
                    answer.status
                ));
                (answer.status, answer.bytes())
            }
            Ok(Call::Proc) => (0, self.proc().into_bytes()),
            Err(err) => {
                outcome.notice(format!("driver call {request:02x?}: {err}"));
                (EINVAL, Vec::new())
            }
        };
        outcome.output(Output::Return { call, status, bytes });
        apply_station_effects(station_effects, &mut outcome);
        outcome
    }

    /// An ioctl of a device; returns the status and what the command reads.
    fn ioctl(
        &mut self,
        client: u32,
        command: u32,
        argument: &[u8],
        outcome: &mut Outcome,
    ) -> (i32, Vec<u8>) {
        outcome.notice(format!(
            "({client}) {} ({command:#010x}) {argument:02x?}",
            ioctl::name(command)
        ));
        if !self.clients.contains_key(&client) {
            return (ENODEV, Vec::new());
        }
        let value = || argument.first_chunk::<4>().map(|value| u32::from_le_bytes(*value));
        match command {
            ioctl::SME_PRESENT => {
                self.sme = (value() == Some(1)).then_some(client);
                (0, Vec::new())
            }
            ioctl::BUILD_TYPE => (0, argument.to_vec()),
            ioctl::GET_INIT_STATUS | ioctl::GET_UDI_ENABLE => (0, vec![0; 4]),
            ioctl::SET_UDI_ENABLE
            | ioctl::SET_DEBUG
            | ioctl::INIT_HW
            | ioctl::INIT_NETDEV
            | ioctl::SET_UDI_LOG_MASK
            | ioctl::CFG_PERIOD_TRAFFIC
            | ioctl::CFG_UAPSD_TRAFFIC => (0, Vec::new()),
            ioctl::SOFTMAC_CFG => (EINVAL, Vec::new()),
            _ => (ENOTTY, Vec::new()),
        }
    }

    /// `/proc/driver/unifi0`: the driver's, the firmware's and the chip's versions, the lines
    /// `wifimgr` picks out of it for its version record.
    fn proc(&self) -> String {
        format!(
            "UniFi SDIO Driver: {DRIVER_BUILD}\n\
             Firmware (ROM) build:{}, Patch:{}\n\
             Chip ID {}\n\
             Chip Version {:04X}\n",
            VERSIONS.firmware_build,
            chip::FIRMWARE_PATCH,
            VERSIONS.chip_id,
            VERSIONS.chip_version
        )
    }
}

fn apply_station_effects(effects: Effects, outcome: &mut Outcome) {
    for notice in effects.notices {
        outcome.notice(notice);
    }
    for (carrier, event) in effects.events {
        outcome.output(Output::Event { index: 0, carrier, event });
    }
    for frame in effects.to_guest {
        outcome.output(Output::Receive { index: 0, frame });
    }
    for frame in effects.to_net {
        outcome.output(Output::NetSend { frame });
    }
}

fn path(device: Device) -> &'static str {
    match device {
        Device::Unifi => "/dev/unifi0",
        Device::Udi => "/dev/unifiudi0",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::Writer;

    fn primitive(kind: u16, fields: &[u8]) -> Vec<u8> {
        let class = router::class::ROUTER_CTRL;
        Writer::new()
            .u16(class)
            .u16(0x0010)
            .u16(0x0020)
            .u16(kind)
            .u16(class)
            .u16(0x0020)
            .u16(0x0010)
            .bytes(fields)
            .finish()
    }

    /// The reply in a read, after the driver's log header and the transport's header.
    fn reply_kind(output: &Output) -> u16 {
        let Output::Read { bytes, .. } = output else { panic!("{output:?}") };
        u16::from_le_bytes([bytes[22], bytes[23]])
    }

    #[test]
    fn the_sme_brings_the_chip_up() {
        let mut wifi = Wifi::new();
        wifi.opened(3, Device::Unifi);
        let present =
            [&[1][..], &3u32.to_le_bytes(), &ioctl::SME_PRESENT.to_le_bytes(), &[1, 0, 0, 0]]
                .concat();
        let outcome = wifi.call(9, &present);
        assert_eq!(outcome.outputs, [Output::Return { call: 9, status: 0, bytes: vec![] }]);
        assert_eq!(wifi.sme, Some(3));

        let on = wifi.write(3, &primitive(router::kind::WIFI_ON_REQ, &[0, 0, 0, 0, 0, 0]));
        assert_eq!(
            on.outputs.iter().map(reply_kind).collect::<Vec<_>>(),
            [router::kind::WIFI_ON_IND]
        );
        let Output::Read { bytes, .. } = &on.outputs[0] else { unreachable!() };
        // To the SME's queue, from the router's.
        assert_eq!(bytes[16..22], [0x01, 0x04, 0x20, 0x00, 0x10, 0x00]);

        let response = wifi.write(3, &primitive(router::kind::WIFI_ON_RES, &[0, 0, 0, 0]));
        assert_eq!(
            response.outputs.iter().map(reply_kind).collect::<Vec<_>>(),
            [router::kind::WIFI_ON_CFM]
        );
    }

    #[test]
    fn interfaces_are_registered_as_the_sme_adds_them() {
        let mut wifi = Wifi::new();
        wifi.opened(1, Device::Unifi);
        let add = primitive(router::kind::INTERFACE_ADD_REQ, &[1, 0, 0, 0, 2, 0, 0, 0, 0, 1]);
        let outcome = wifi.write(1, &add);
        assert_eq!(
            outcome.outputs[0],
            Output::Interface { index: 1, present: true, address: [2, 0, 0, 0, 0, 1] }
        );
        assert_eq!(reply_kind(&outcome.outputs[1]), router::kind::INTERFACE_ADD_CFM);
        let off = wifi.write(1, &primitive(router::kind::WIFI_OFF_REQ, &[0, 0]));
        assert_eq!(off.outputs[0], Output::Interface { index: 1, present: false, address: [0; 6] });
    }

    #[test]
    fn the_proc_file_has_what_wifimgr_looks_for() {
        let mut wifi = Wifi::new();
        let outcome = wifi.call(1, &[3]);
        let [Output::Return { status: 0, bytes, .. }] = &outcome.outputs[..] else { panic!() };
        let text = String::from_utf8(bytes.clone()).unwrap();
        for wanted in [
            "UniFi SDIO Driver: 7.1.12",
            "Firmware (ROM) build:26220",
            "Chip ID 17442",
            "Chip Version 0044",
        ] {
            assert!(text.contains(wanted), "{wanted}: {text}");
        }
    }
}
