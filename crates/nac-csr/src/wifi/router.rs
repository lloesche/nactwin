//! The primitives between CSR's Wi-Fi SME and the driver's router, as `/dev/unifi0` carries them.
//!
//! Each write of the SME is one primitive and each read one back, serialized by Synergy (see
//! [`super::wire`]): the transport's header (the primitive's class, its source and destination
//! queues), then the primitive itself, which repeats them in its event header (its type, class,
//! destination and source) before its fields. A read is preceded by the driver's log header (see
//! [`read`]). The classes are the router's (`0x0400`, data packets), the router control's
//! (`0x0401`, everything the SME asks of the driver) and the SME's (`0x0404`, which the driver's
//! wireless extensions use); `0x0453` is the router control's fast path for HIP signals.
//!
//! The types and layouts are the driver's (its converters' tables and its `…Ser`/`…Des`
//! functions, `unifi_sdio.ko`).

use super::wire::{Reader, TooLong, Truncated, Writer};

/// Primitive classes.
pub mod class {
    pub const ROUTER: u16 = 0x0400;
    pub const ROUTER_CTRL: u16 = 0x0401;
    pub const SME: u16 = 0x0404;
    /// The SME's HIP requests on the router control's fast path.
    pub const HIP_FAST: u16 = 0x0453;
}

/// The router control's primitive types this driver takes or gives: requests and responses
/// from the SME, then confirms and indications to it (from `0x8000`).
pub mod kind {
    pub const CONFIGURE_POWER_MODE_REQ: u16 = 0x00;
    pub const HIP_REQ: u16 = 0x01;
    pub const MEDIA_STATUS_REQ: u16 = 0x02;
    pub const PORT_CONFIGURE_REQ: u16 = 0x04;
    pub const QOS_CONTROL_REQ: u16 = 0x05;
    pub const WIFI_OFF_REQ: u16 = 0x0E;
    pub const WIFI_OFF_RES: u16 = 0x0F;
    pub const WIFI_ON_REQ: u16 = 0x10;
    pub const WIFI_ON_RES: u16 = 0x11;
    pub const MODE_SET_REQ: u16 = 0x13;
    pub const CAPABILITIES_REQ: u16 = 0x17;
    pub const INTERFACE_ADD_REQ: u16 = 0x1C;
    pub const INTERFACE_DEL_REQ: u16 = 0x1D;
    pub const VIF_ADD_REQ: u16 = 0x1E;
    pub const VIF_DEL_REQ: u16 = 0x1F;
    pub const MIB_FILE_FETCH_REQ: u16 = 0x21;

    pub const HIP_IND: u16 = 0x8000;
    pub const PORT_CONFIGURE_CFM: u16 = 0x8002;
    pub const WIFI_OFF_CFM: u16 = 0x800C;
    pub const WIFI_ON_IND: u16 = 0x800D;
    pub const WIFI_ON_CFM: u16 = 0x800E;
    pub const CAPABILITIES_CFM: u16 = 0x8017;
    pub const INTERFACE_ADD_CFM: u16 = 0x801C;
    pub const INTERFACE_DEL_CFM: u16 = 0x801D;
    pub const VIF_ADD_CFM: u16 = 0x801E;
    pub const VIF_DEL_CFM: u16 = 0x801F;
    pub const MIB_FILE_FETCH_CFM: u16 = 0x8022;

    /// The names, for the log.
    const NAMES: [(u16, &str); 27] = [
        (CONFIGURE_POWER_MODE_REQ, "ConfigurePowerModeReq"),
        (HIP_REQ, "HipReq"),
        (MEDIA_STATUS_REQ, "MediaStatusReq"),
        (PORT_CONFIGURE_REQ, "PortConfigureReq"),
        (QOS_CONTROL_REQ, "QosControlReq"),
        (WIFI_OFF_REQ, "WifiOffReq"),
        (WIFI_OFF_RES, "WifiOffRes"),
        (WIFI_ON_REQ, "WifiOnReq"),
        (WIFI_ON_RES, "WifiOnRes"),
        (MODE_SET_REQ, "ModeSetReq"),
        (CAPABILITIES_REQ, "CapabilitiesReq"),
        (INTERFACE_ADD_REQ, "InterfaceAddReq"),
        (INTERFACE_DEL_REQ, "InterfaceDelReq"),
        (VIF_ADD_REQ, "VifAddReq"),
        (VIF_DEL_REQ, "VifDelReq"),
        (MIB_FILE_FETCH_REQ, "MibFileFetchReq"),
        (HIP_IND, "HipInd"),
        (PORT_CONFIGURE_CFM, "PortConfigureCfm"),
        (WIFI_OFF_CFM, "WifiOffCfm"),
        (WIFI_ON_IND, "WifiOnInd"),
        (WIFI_ON_CFM, "WifiOnCfm"),
        (CAPABILITIES_CFM, "CapabilitiesCfm"),
        (INTERFACE_ADD_CFM, "InterfaceAddCfm"),
        (INTERFACE_DEL_CFM, "InterfaceDelCfm"),
        (VIF_ADD_CFM, "VifAddCfm"),
        (VIF_DEL_CFM, "VifDelCfm"),
        (MIB_FILE_FETCH_CFM, "MibFileFetchCfm"),
    ];

    /// The type's name, for the log.
    pub fn name(kind: u16) -> String {
        super::named(&NAMES, kind)
    }
}

/// The router's primitive types: the SME's subscriptions to data packets.
pub mod router_kind {
    pub const MA_PACKET_SUBSCRIBE_REQ: u16 = 0x00;
    pub const MA_PACKET_UNSUBSCRIBE_REQ: u16 = 0x01;
    pub const MA_PACKET_SUBSCRIBE_CFM: u16 = 0x8000;
    pub const MA_PACKET_UNSUBSCRIBE_CFM: u16 = 0x8001;

    const NAMES: [(u16, &str); 4] = [
        (MA_PACKET_SUBSCRIBE_REQ, "MaPacketSubscribeReq"),
        (MA_PACKET_UNSUBSCRIBE_REQ, "MaPacketUnsubscribeReq"),
        (MA_PACKET_SUBSCRIBE_CFM, "MaPacketSubscribeCfm"),
        (MA_PACKET_UNSUBSCRIBE_CFM, "MaPacketUnsubscribeCfm"),
    ];

    /// The type's name, for the log.
    pub fn name(kind: u16) -> String {
        super::named(&NAMES, kind)
    }
}

/// The name `kind` has in `names`, or the type as a number.
fn named(names: &[(u16, &str)], kind: u16) -> String {
    names
        .iter()
        .find(|&&(named, _)| named == kind)
        .map_or_else(|| format!("type {kind:#06x}"), |&(_, name)| name.to_owned())
}

/// Where a primitive comes from and goes: Synergy's queues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub source: u16,
    pub destination: u16,
}

impl Route {
    /// The way back.
    pub fn reply(self) -> Self {
        Self { source: self.destination, destination: self.source }
    }
}

/// A primitive the SME wrote, its header parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Primitive<'a> {
    pub class: u16,
    pub route: Route,
    /// The type, within the class.
    pub kind: u16,
    /// The fields after the event header.
    pub fields: &'a [u8],
}

impl<'a> Primitive<'a> {
    /// The primitive in a write of the SME. The fast path's HIP requests carry no event header
    /// of the usual kind: their fields are all that follows the transport's header.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Truncated> {
        let mut reader = Reader::new(bytes);
        let class = reader.u16()?;
        let route = Route { source: reader.u16()?, destination: reader.u16()? };
        if class == class::HIP_FAST {
            return Ok(Self { class, route, kind: kind::HIP_REQ, fields: reader.rest() });
        }
        let kind = reader.u16()?;
        // The event header's class, destination and source, as the transport's.
        reader.bytes(6)?;
        Ok(Self { class, route, kind, fields: reader.rest() })
    }
}

/// The SME's requests of the router control that the emulated driver acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Power the chip's Wi-Fi up; `values` are MIB settings for the driver.
    WifiOn {
        client: u16,
        values: Vec<u8>,
    },
    /// The SME has taken the chip on (status 0) or gives up.
    WifiOnResponse {
        client: u16,
        status: u16,
    },
    WifiOff {
        client: u16,
    },
    WifiOffResponse {
        client: u16,
    },
    Capabilities {
        client: u16,
    },
    /// Adds network interface `tag` with `address`.
    InterfaceAdd {
        tag: u16,
        client: u16,
        address: [u8; 6],
    },
    InterfaceDel {
        tag: u16,
        client: u16,
    },
    VifAdd {
        tag: u16,
        client: u16,
        vif: u16,
    },
    VifDel {
        tag: u16,
        client: u16,
        vif: u16,
    },
    PortConfigure {
        tag: u16,
        client: u16,
        address: [u8; 6],
    },
    /// Interface `tag` takes on a mode (`CsrWifiRouterCtrlMode`): one that sends beacons (an
    /// access point, 3, or a P2P group owner, 7) or not (a station, a P2P client, none).
    ModeSet {
        tag: u16,
        master: bool,
    },
    MibFileFetch {
        client: u16,
    },
    /// A HIP signal for the chip, with its bulk data.
    Hip {
        signal: Vec<u8>,
        data: [Vec<u8>; 2],
    },
    /// The router's: pass frames of `protocol` (an EtherType) received on interface `tag` to
    /// the SME.
    MaPacketSubscribe {
        tag: u16,
        protocol: u16,
    },
    MaPacketUnsubscribe {
        tag: u16,
        handle: u8,
    },
}

impl Request {
    /// The request `primitive` is, or `None` for the types the driver takes without an answer
    /// (configuration it keeps, in the emulator only logged).
    pub fn parse(primitive: &Primitive) -> Result<Option<Self>, Truncated> {
        let mut fields = Reader::new(primitive.fields);
        let fields = &mut fields;
        if primitive.class == class::ROUTER {
            return Ok(match primitive.kind {
                router_kind::MA_PACKET_SUBSCRIBE_REQ => {
                    let (tag, _encapsulation) = (fields.u16()?, fields.u8()?);
                    Some(Request::MaPacketSubscribe { tag, protocol: fields.u16()? })
                }
                router_kind::MA_PACKET_UNSUBSCRIBE_REQ => {
                    Some(Request::MaPacketUnsubscribe { tag: fields.u16()?, handle: fields.u8()? })
                }
                _ => None,
            });
        }
        if primitive.class != class::ROUTER_CTRL && primitive.class != class::HIP_FAST {
            return Ok(None);
        }
        Ok(Some(match primitive.kind {
            kind::HIP_REQ if primitive.class == class::HIP_FAST => hip_fast(fields)?,
            kind::HIP_REQ => {
                let signal = fields.bytes16()?.to_vec();
                let data = [fields.bytes16()?.to_vec(), fields.bytes16()?.to_vec()];
                Request::Hip { signal, data }
            }
            kind::WIFI_ON_REQ => {
                let client = fields.u16()?;
                let length = fields.u32()?;
                let values = fields.bytes(length as usize)?.to_vec();
                Request::WifiOn { client, values }
            }
            kind::WIFI_ON_RES => {
                Request::WifiOnResponse { client: fields.u16()?, status: fields.u16()? }
            }
            kind::WIFI_OFF_REQ => Request::WifiOff { client: fields.u16()? },
            kind::WIFI_OFF_RES => Request::WifiOffResponse { client: fields.u16()? },
            kind::CAPABILITIES_REQ => Request::Capabilities { client: fields.u16()? },
            kind::INTERFACE_ADD_REQ => Request::InterfaceAdd {
                tag: fields.u16()?,
                client: fields.u16()?,
                address: fields.array()?,
            },
            kind::INTERFACE_DEL_REQ => {
                Request::InterfaceDel { tag: fields.u16()?, client: fields.u16()? }
            }
            kind::VIF_ADD_REQ => {
                Request::VifAdd { tag: fields.u16()?, client: fields.u16()?, vif: fields.u16()? }
            }
            kind::VIF_DEL_REQ => {
                Request::VifDel { tag: fields.u16()?, client: fields.u16()?, vif: fields.u16()? }
            }
            kind::PORT_CONFIGURE_REQ => {
                let (tag, client) = (fields.u16()?, fields.u16()?);
                // The uncontrolled and the controlled port's actions.
                fields.bytes(4)?;
                Request::PortConfigure { tag, client, address: fields.array()? }
            }
            kind::MODE_SET_REQ => {
                let (tag, _client) = (fields.u16()?, fields.u16()?);
                Request::ModeSet { tag, master: matches!(fields.u8()?, 3 | 7) }
            }
            kind::MIB_FILE_FETCH_REQ => Request::MibFileFetch { client: fields.u16()? },
            _ => return Ok(None),
        }))
    }
}

/// A HIP request on the fast path: the packed signal, then its bulk data, back to back, the
/// data's lengths those of the signal's references (its fifth and seventh 16-bit fields).
fn hip_fast(fields: &mut Reader) -> Result<Request, Truncated> {
    let bytes = fields.rest();
    let mut header = Reader::new(bytes);
    header.bytes(8)?;
    let first = usize::from(header.u16()?);
    header.bytes(2)?;
    let second = usize::from(header.u16()?);
    let signal_length = bytes.len().checked_sub(first + second).ok_or(Truncated)?;
    let mut rest = Reader::new(bytes);
    let signal = rest.bytes(signal_length)?.to_vec();
    let data = [rest.bytes(first)?.to_vec(), rest.bytes(second)?.to_vec()];
    Ok(Request::Hip { signal, data })
}

/// The chip's and the driver's versions, as the SME learns them when the chip is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Versions {
    pub chip_id: u32,
    pub chip_version: u32,
    pub firmware_build: u32,
    pub firmware_hip: u32,
    pub router_build: &'static str,
    pub router_hip: u32,
}

/// The router control's confirms and indications that the emulated driver sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    WifiOnInd {
        client: u16,
        status: u16,
        versions: Versions,
    },
    WifiOnCfm {
        client: u16,
        status: u16,
    },
    WifiOffCfm {
        client: u16,
    },
    CapabilitiesCfm {
        client: u16,
        command_queue: u16,
        traffic_queue: u16,
    },
    InterfaceAddCfm {
        client: u16,
        tag: u16,
        status: u16,
    },
    InterfaceDelCfm {
        client: u16,
        tag: u16,
        status: u16,
    },
    VifAddCfm {
        client: u16,
        tag: u16,
        status: u16,
    },
    VifDelCfm {
        client: u16,
        tag: u16,
        status: u16,
    },
    PortConfigureCfm {
        client: u16,
        tag: u16,
        status: u16,
        address: [u8; 6],
    },
    MibFileFetchCfm {
        client: u16,
        status: u16,
    },
    /// A HIP signal from the chip, with its bulk data.
    HipInd {
        signal: Vec<u8>,
        data: [Vec<u8>; 2],
    },
    /// The router's.
    MaPacketSubscribeCfm {
        tag: u16,
        handle: u8,
        status: u16,
    },
    MaPacketUnsubscribeCfm {
        tag: u16,
        status: u16,
    },
}

impl Reply {
    pub fn kind(&self) -> u16 {
        match self {
            Reply::WifiOnInd { .. } => kind::WIFI_ON_IND,
            Reply::WifiOnCfm { .. } => kind::WIFI_ON_CFM,
            Reply::WifiOffCfm { .. } => kind::WIFI_OFF_CFM,
            Reply::CapabilitiesCfm { .. } => kind::CAPABILITIES_CFM,
            Reply::InterfaceAddCfm { .. } => kind::INTERFACE_ADD_CFM,
            Reply::InterfaceDelCfm { .. } => kind::INTERFACE_DEL_CFM,
            Reply::VifAddCfm { .. } => kind::VIF_ADD_CFM,
            Reply::VifDelCfm { .. } => kind::VIF_DEL_CFM,
            Reply::PortConfigureCfm { .. } => kind::PORT_CONFIGURE_CFM,
            Reply::MibFileFetchCfm { .. } => kind::MIB_FILE_FETCH_CFM,
            Reply::HipInd { .. } => kind::HIP_IND,
            Reply::MaPacketSubscribeCfm { .. } => router_kind::MA_PACKET_SUBSCRIBE_CFM,
            Reply::MaPacketUnsubscribeCfm { .. } => router_kind::MA_PACKET_UNSUBSCRIBE_CFM,
        }
    }

    /// The reply's class: the router's or its control's.
    pub fn class(&self) -> u16 {
        match self {
            Reply::MaPacketSubscribeCfm { .. } | Reply::MaPacketUnsubscribeCfm { .. } => {
                class::ROUTER
            }
            _ => class::ROUTER_CTRL,
        }
    }

    /// The reply serialized as the driver writes it for the SME, on `route`; a HIP indication's
    /// signal or data can be too long for its fields.
    pub fn encode(&self, route: Route) -> Result<Vec<u8>, TooLong> {
        let class = self.class();
        let header = Writer::new()
            .u16(class)
            .u16(route.source)
            .u16(route.destination)
            .u16(self.kind())
            .u16(class)
            .u16(route.destination)
            .u16(route.source);
        let status_of = |writer: Writer, client: u16, tag: u16, status: u16| {
            writer.u16(client).u16(tag).u16(status)
        };
        Ok(match self {
            Reply::WifiOnInd { client, status, versions } => header
                .u16(*client)
                .u16(*status)
                .u32(versions.chip_id)
                .u32(versions.chip_version)
                .u32(versions.firmware_build)
                .u32(versions.firmware_hip)
                .string(versions.router_build)
                .u32(versions.router_hip)
                // The service id.
                .u32(0),
            Reply::WifiOnCfm { client, status } | Reply::MibFileFetchCfm { client, status } => {
                header.u16(*client).u16(*status)
            }
            // The driver's controlling indication: none.
            Reply::WifiOffCfm { client } => header.u16(*client).u8(0),
            Reply::CapabilitiesCfm { client, command_queue, traffic_queue } => {
                header.u16(*client).u16(*command_queue).u16(*traffic_queue)
            }
            Reply::InterfaceAddCfm { client, tag, status }
            | Reply::InterfaceDelCfm { client, tag, status }
            | Reply::VifAddCfm { client, tag, status }
            | Reply::VifDelCfm { client, tag, status } => status_of(header, *client, *tag, *status),
            Reply::PortConfigureCfm { client, tag, status, address } => {
                status_of(header, *client, *tag, *status).bytes(address)
            }
            Reply::HipInd { signal, data } => {
                header.bytes16(signal)?.bytes16(&data[0])?.bytes16(&data[1])?
            }
            // No offset for the frames' allocation.
            Reply::MaPacketSubscribeCfm { tag, handle, status } => {
                header.u16(*tag).u8(*handle).u16(*status).u16(0)
            }
            Reply::MaPacketUnsubscribeCfm { tag, status } => header.u16(*tag).u16(*status),
        }
        .finish())
    }
}

/// What a read of `/dev/unifi0` gives the SME: the driver's log header (the whole length, a
/// timestamp, a direction and the primitive's length, 32 bits each), then the primitive.
pub fn read(primitive: &[u8]) -> Vec<u8> {
    let length = u32::try_from(primitive.len()).expect("a primitive of at most 64 KiB");
    Writer::new().u32(16 + length).u32(0).u32(0).u32(length).bytes(primitive).finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SME: Route = Route { source: 0x0001, destination: 0x0002 };

    #[test]
    fn a_request_is_parsed_after_both_headers() {
        let bytes = Writer::new()
            .u16(class::ROUTER_CTRL)
            .u16(1)
            .u16(2)
            .u16(kind::INTERFACE_ADD_REQ)
            .u16(class::ROUTER_CTRL)
            .u16(2)
            .u16(1)
            .u16(0)
            .u16(0x55)
            .bytes(&[2, 0, 0, 0, 0, 9])
            .finish();
        let primitive = Primitive::parse(&bytes).unwrap();
        assert_eq!(primitive.route, SME);
        assert_eq!(
            Request::parse(&primitive),
            Ok(Some(Request::InterfaceAdd { tag: 0, client: 0x55, address: [2, 0, 0, 0, 0, 9] }))
        );
        let truncated = Primitive::parse(&bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(Request::parse(&truncated), Err(Truncated));
    }

    /// The fast path: the transport's header, the packed signal (whose references give the
    /// bulk data's lengths), then the data.
    #[test]
    fn a_hip_request_on_the_fast_path() {
        let signal = [0x08, 0x02, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0x55, 0x66];
        let bytes = [&[0x53, 0x04, 1, 0, 2, 0][..], &signal, &[7, 8, 9], &[10]].concat();
        let primitive = Primitive::parse(&bytes).unwrap();
        assert_eq!((primitive.class, primitive.kind), (class::HIP_FAST, kind::HIP_REQ));
        assert_eq!(
            Request::parse(&primitive),
            Ok(Some(Request::Hip { signal: signal.to_vec(), data: [vec![7, 8, 9], vec![10]] }))
        );
    }

    #[test]
    fn the_wifi_on_indication_carries_the_versions() {
        let versions = Versions {
            chip_id: 0x4422,
            chip_version: 0x44,
            firmware_build: 0x666C,
            firmware_hip: 0x0A00,
            router_build: "7.1.12",
            router_hip: 0x0A00,
        };
        let bytes =
            Reply::WifiOnInd { client: 0, status: 0, versions }.encode(SME.reply()).unwrap();
        let expected = Writer::new()
            .bytes(&[0x01, 0x04, 0x02, 0x00, 0x01, 0x00])
            .bytes(&[0x0D, 0x80, 0x01, 0x04, 0x01, 0x00, 0x02, 0x00])
            .bytes(&[0, 0, 0, 0])
            .u32(0x4422)
            .u32(0x44)
            .u32(0x666C)
            .u32(0x0A00)
            .bytes(b"7.1.12\0")
            .u32(0x0A00)
            .u32(0)
            .finish();
        assert_eq!(bytes, expected);
    }

    #[test]
    fn a_read_has_the_log_header() {
        assert_eq!(read(&[7, 7]), [18, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 7, 7]);
    }

    #[test]
    fn types_are_named() {
        assert_eq!(kind::name(kind::WIFI_ON_REQ), "WifiOnReq");
        assert_eq!(kind::name(kind::MIB_FILE_FETCH_REQ), "MibFileFetchReq");
        assert_eq!(kind::name(kind::WIFI_ON_CFM), "WifiOnCfm");
        assert_eq!(kind::name(0x0050), "type 0x0050");
        assert_eq!(router_kind::name(router_kind::MA_PACKET_SUBSCRIBE_CFM), "MaPacketSubscribeCfm");
    }
}
