//! USB configuration, interface and endpoint descriptor parser.
//!
//! QEMU's `usb-redir` protocol needs [`InterfaceInfo`] and [`EndpointInfo`] packets before
//! `DeviceConnect` and after every `SetConfiguration` or `SetAltSetting`. USB/IP's `OP_REP_IMPORT`
//! does not carry endpoint descriptors, so the bridge fetches the device's configuration
//! descriptors via standard `GET_DESCRIPTOR` control transfers and parses them here.

use std::collections::BTreeMap;

use crate::usbredir::{Endpoint, EndpointInfo, EndpointType, InterfaceInfo, Speed};

/// Standard USB descriptor types (USB 2.0 / 3.0 Table 9-5).
const DESC_CONFIGURATION: u8 = 0x02;
const DESC_INTERFACE: u8 = 0x04;
const DESC_ENDPOINT: u8 = 0x05;

/// Maximum number of interfaces `usb-redir`'s `InterfaceInfo` packet can describe.
const MAX_INTERFACES: usize = 32;

/// One parsed USB configuration descriptor, with all its interfaces and alternate settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    /// Value passed to `SET_CONFIGURATION` (`bConfigurationValue`).
    pub value: u8,
    /// Interfaces keyed by `(bInterfaceNumber, bAlternateSetting)`.
    pub interfaces: BTreeMap<(u8, u8), InterfaceAlt>,
}

/// One alternate setting of a USB interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceAlt {
    pub number: u8,
    pub alternate: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoints: Vec<EndpointDesc>,
}

/// The addresses of the bulk endpoints an interface has for data in each direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BulkPair {
    pub endpoint_in: u8,
    pub endpoint_out: u8,
}

impl InterfaceAlt {
    /// The interface's first bulk endpoint in each direction, if it has both.
    pub fn bulk_pair(&self) -> Option<BulkPair> {
        let bulk = |direction| {
            let mut endpoints = self.endpoints.iter();
            endpoints
                .find(|found| found.kind == EndpointType::Bulk && found.address & 0x80 == direction)
                .map(|found| found.address)
        };
        Some(BulkPair { endpoint_in: bulk(0x80)?, endpoint_out: bulk(0)? })
    }
}

/// One endpoint within an interface alternate setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndpointDesc {
    pub address: u8,
    pub kind: EndpointType,
    /// Raw `wMaxPacketSize` field from the USB endpoint descriptor (bits 10..0 carry the base
    /// size; bits 12..11 carry high-bandwidth additional transactions per microframe).
    pub max_packet_size: u16,
    pub interval: u8,
}

impl EndpointDesc {
    /// Maximum byte payload per microframe/frame decoded from raw `wMaxPacketSize`.
    pub fn effective_max_packet_size(self) -> u16 {
        let base = self.max_packet_size & 0x07ff;
        let mult = ((self.max_packet_size >> 11) & 0x03) + 1;
        base.saturating_mul(mult)
    }
}

/// Errors while parsing a raw USB configuration descriptor blob.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DescriptorError {
    #[error("configuration descriptor is too short ({0} bytes)")]
    TooShort(usize),
    #[error("first descriptor is type {0:#04x}, expected configuration (0x02)")]
    WrongType(u8),
    #[error("descriptor at offset {offset} has invalid length {length}")]
    InvalidLength { offset: usize, length: u8 },
}

/// Reads the `wTotalLength` field from a 9-byte (or longer) configuration descriptor header.
pub fn configuration_total_length(header: &[u8]) -> Result<u16, DescriptorError> {
    if header.len() < 9 {
        return Err(DescriptorError::TooShort(header.len()));
    }
    if header[1] != DESC_CONFIGURATION {
        return Err(DescriptorError::WrongType(header[1]));
    }
    if header[0] < 9 {
        return Err(DescriptorError::InvalidLength { offset: 0, length: header[0] });
    }
    let total = u16::from_le_bytes([header[2], header[3]]);
    if total < u16::from(header[0]) {
        return Err(DescriptorError::InvalidLength { offset: 0, length: header[0] });
    }
    Ok(total)
}

/// Parses a complete USB configuration descriptor (configuration + interface + endpoint
/// descriptors, skipping class/vendor-specific descriptors in between).
pub fn parse_configuration(bytes: &[u8]) -> Result<Configuration, DescriptorError> {
    let total = usize::from(configuration_total_length(bytes)?);
    let end = total.min(bytes.len());
    if usize::from(bytes[0]) > end {
        return Err(DescriptorError::InvalidLength { offset: 0, length: bytes[0] });
    }
    let value = bytes[5];
    let mut interfaces: BTreeMap<(u8, u8), InterfaceAlt> = BTreeMap::new();
    let mut current: Option<(u8, u8)> = None;

    let mut offset = usize::from(bytes[0]);
    while offset < end {
        let len = bytes[offset];
        if len < 2 || offset + usize::from(len) > end {
            return Err(DescriptorError::InvalidLength { offset, length: len });
        }
        let kind = bytes[offset + 1];
        let slice = &bytes[offset..offset + usize::from(len)];
        match kind {
            DESC_INTERFACE if slice.len() >= 9 => {
                let number = slice[2];
                let alternate = slice[3];
                let alt = InterfaceAlt {
                    number,
                    alternate,
                    class: slice[5],
                    subclass: slice[6],
                    protocol: slice[7],
                    endpoints: Vec::new(),
                };
                interfaces.insert((number, alternate), alt);
                current = Some((number, alternate));
            }
            DESC_ENDPOINT if slice.len() >= 7 => {
                if let Some(key) = current
                    && let Some(iface) = interfaces.get_mut(&key)
                {
                    let address = slice[2];
                    let kind = match slice[3] & 0x03 {
                        0 => EndpointType::Control,
                        1 => EndpointType::Iso,
                        2 => EndpointType::Bulk,
                        _ => EndpointType::Interrupt,
                    };
                    // Pass the raw wMaxPacketSize field through unchanged: QEMU's
                    // `usb_ep_set_max_packet_size` decodes bits 10..0 and bits 12..11 itself,
                    // matching `usbredirhost`.
                    let max_packet_size = u16::from_le_bytes([slice[4], slice[5]]);
                    let interval = slice[6];
                    iface.endpoints.push(EndpointDesc { address, kind, max_packet_size, interval });
                }
            }
            _ => {}
        }
        offset += usize::from(len);
    }

    Ok(Configuration { value, interfaces })
}

/// Control endpoint 0 (OUT and IN), always present on every USB device.
pub fn control_endpoints(speed: Speed) -> Vec<Endpoint> {
    let max_packet_size = match speed {
        Speed::Low => 8,
        Speed::Super => 512,
        Speed::Full | Speed::High | Speed::Unknown => 64,
    };
    vec![
        Endpoint {
            address: 0x00,
            kind: EndpointType::Control,
            interval: 0,
            interface: 0,
            max_packet_size,
        },
        Endpoint {
            address: 0x80,
            kind: EndpointType::Control,
            interval: 0,
            interface: 0,
            max_packet_size,
        },
    ]
}

impl Configuration {
    /// Builds `usb-redir` `InterfaceInfo` and `EndpointInfo` packets for the currently active
    /// alternate settings (`alt_settings` maps interface number -> alternate setting; interfaces
    /// not listed default to alternate setting 0).
    pub fn redir_info(
        &self,
        speed: Speed,
        alt_settings: &BTreeMap<u8, u8>,
    ) -> (InterfaceInfo, EndpointInfo) {
        let mut interfaces = Vec::new();
        let mut endpoints = control_endpoints(speed);

        for iface in self.active_interfaces(alt_settings).take(MAX_INTERFACES) {
            interfaces.push([iface.number, iface.class, iface.subclass, iface.protocol]);
            for ep in &iface.endpoints {
                endpoints.push(Endpoint {
                    address: ep.address,
                    kind: ep.kind,
                    interval: ep.interval,
                    interface: iface.number,
                    max_packet_size: ep.max_packet_size,
                });
            }
        }

        (InterfaceInfo { interfaces }, EndpointInfo { endpoints })
    }

    /// Looks up `address` in the currently active alternate settings without allocating.
    pub fn find_endpoint(
        &self,
        alt_settings: &BTreeMap<u8, u8>,
        address: u8,
    ) -> Option<EndpointDesc> {
        self.active_interfaces(alt_settings)
            .flat_map(|iface| iface.endpoints.iter())
            .find(|ep| ep.address == address)
            .copied()
    }

    /// Returns endpoint addresses belonging to `interface` in its given `alt` setting.
    pub fn interface_endpoints(&self, interface: u8, alt: u8) -> Vec<u8> {
        self.interfaces
            .get(&(interface, alt))
            .or_else(|| self.interfaces.get(&(interface, 0)))
            .map(|iface| iface.endpoints.iter().map(|ep| ep.address).collect())
            .unwrap_or_default()
    }

    /// Yields the active [`InterfaceAlt`] for each distinct interface number in ascending order.
    fn active_interfaces<'a>(
        &'a self,
        alt_settings: &'a BTreeMap<u8, u8>,
    ) -> impl Iterator<Item = &'a InterfaceAlt> {
        let mut last_num: Option<u8> = None;
        self.interfaces.keys().filter_map(move |&(num, _)| {
            if last_num == Some(num) {
                return None;
            }
            last_num = Some(num);
            let alt = alt_settings.get(&num).copied().unwrap_or(0);
            self.interfaces.get(&(num, alt)).or_else(|| self.interfaces.get(&(num, 0)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal high-speed mass storage configuration (1 interface, bulk IN 0x81, bulk OUT 0x02).
    fn mass_storage_config() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[9, 0x02, 32, 0, 1, 1, 0, 0x80, 50]);
        bytes.extend_from_slice(&[9, 0x04, 0, 0, 2, 0x08, 0x06, 0x50, 0]);
        bytes.extend_from_slice(&[7, 0x05, 0x81, 0x02, 0x00, 0x02, 0]);
        bytes.extend_from_slice(&[7, 0x05, 0x02, 0x02, 0x00, 0x02, 0]);
        bytes
    }

    #[test]
    fn parses_mass_storage_configuration_and_builds_redir_info() {
        let raw = mass_storage_config();
        assert_eq!(configuration_total_length(&raw).unwrap(), 32);
        let cfg = parse_configuration(&raw).unwrap();
        assert_eq!(cfg.value, 1);
        let (ifaces, eps) = cfg.redir_info(Speed::High, &BTreeMap::new());
        assert_eq!(ifaces.interfaces, vec![[0, 0x08, 0x06, 0x50]]);
        assert_eq!(eps.endpoints.len(), 4);
        assert_eq!(eps.endpoints[2].address, 0x81);
        assert_eq!(eps.endpoints[2].kind, EndpointType::Bulk);
        assert_eq!(eps.endpoints[2].max_packet_size, 512);
        assert_eq!(eps.endpoints[3].address, 0x02);
    }

    #[test]
    fn preserves_raw_wmaxpacketsize_for_high_bandwidth_endpoints() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[9, 0x02, 25, 0, 1, 1, 0, 0x80, 50]);
        bytes.extend_from_slice(&[9, 0x04, 0, 0, 1, 0x0e, 0x02, 0x00, 0]);
        // High-bandwidth 3x1024 endpoint: bits 12..11 = 2 (0x1000), bits 10..0 = 1024 (0x0400) -> 0x1400.
        bytes.extend_from_slice(&[7, 0x05, 0x85, 0x03, 0x00, 0x14, 1]);

        let cfg = parse_configuration(&bytes).unwrap();
        let (_, eps) = cfg.redir_info(Speed::High, &BTreeMap::new());
        assert_eq!(eps.endpoints[2].max_packet_size, 0x1400);
        let ep = cfg.find_endpoint(&BTreeMap::new(), 0x85).unwrap();
        assert_eq!(ep.max_packet_size, 0x1400);
        assert_eq!(ep.effective_max_packet_size(), 3072);
    }

    #[test]
    fn selects_alternate_setting_endpoints_and_skips_class_descriptors() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[9, 0x02, 39, 0, 1, 2, 0, 0x80, 50]);
        bytes.extend_from_slice(&[9, 0x04, 0, 0, 0, 0x03, 0x01, 0x01, 0]);
        bytes.extend_from_slice(&[5, 0x21, 0x11, 0x01, 0x00]);
        bytes.extend_from_slice(&[9, 0x04, 0, 1, 1, 0x03, 0x01, 0x02, 0]);
        bytes.extend_from_slice(&[7, 0x05, 0x83, 0x03, 64, 0, 4]);

        let cfg = parse_configuration(&bytes).unwrap();
        assert_eq!(cfg.value, 2);

        let (_, eps0) = cfg.redir_info(Speed::Full, &BTreeMap::new());
        assert_eq!(eps0.endpoints.len(), 2, "alt 0 has only EP0 IN/OUT");

        let alts = BTreeMap::from([(0, 1)]);
        let (ifaces1, eps1) = cfg.redir_info(Speed::Full, &alts);
        assert_eq!(ifaces1.interfaces, vec![[0, 0x03, 0x01, 0x02]]);
        assert_eq!(eps1.endpoints.len(), 3);
        assert_eq!(eps1.endpoints[2].address, 0x83);
        assert_eq!(eps1.endpoints[2].kind, EndpointType::Interrupt);
        assert_eq!(eps1.endpoints[2].interval, 4);
    }

    #[test]
    fn rejects_malformed_and_truncated_descriptors() {
        assert!(matches!(parse_configuration(&[]), Err(DescriptorError::TooShort(0))));
        assert!(matches!(
            parse_configuration(&[9, 0x01, 9, 0, 1, 1, 0, 0, 0]),
            Err(DescriptorError::WrongType(0x01))
        ));
        let mut zero_len = vec![9, 0x02, 12, 0, 1, 1, 0, 0, 0];
        zero_len.extend_from_slice(&[0, 0x04, 0]);
        assert!(matches!(
            parse_configuration(&zero_len),
            Err(DescriptorError::InvalidLength { offset: 9, length: 0 })
        ));
        let mut past_end = vec![9, 0x02, 20, 0, 1, 1, 0, 0, 0];
        past_end.extend_from_slice(&[9, 0x04, 0, 0]);
        assert!(matches!(
            parse_configuration(&past_end),
            Err(DescriptorError::InvalidLength { offset: 9, length: 9 })
        ));
        // wTotalLength smaller than bLength must be rejected.
        assert!(matches!(
            configuration_total_length(&[9, 0x02, 4, 0, 1, 1, 0, 0, 0]),
            Err(DescriptorError::InvalidLength { offset: 0, length: 9 })
        ));
        // bLength larger than the provided slice must be rejected.
        assert!(matches!(
            parse_configuration(&[12, 0x02, 12, 0, 1, 1, 0, 0, 0]),
            Err(DescriptorError::InvalidLength { offset: 0, length: 12 })
        ));
    }
}
