//! What the guest's Wi-Fi driver asks the chip: the calls of `unifi_sdio`, which waits for the
//! answer (a status and bytes, see [`crate::link::Frame::WifiReturn`]). The first byte says what
//! is asked.

use std::fmt;

use super::wire::{Reader, Truncated};

/// The `ioctl` commands of `/dev/unifi0` (`'u'`, direction and argument size encoded).
pub mod ioctl {
    pub const GET_UDI_ENABLE: u32 = 0x8004_7501;
    pub const SET_UDI_ENABLE: u32 = 0x4004_7502;
    pub const GET_MIB: u32 = 0xC004_7503;
    pub const SET_MIB: u32 = 0x4004_7504;
    pub const CFG: u32 = 0xC004_7505;
    pub const PUTEST: u32 = 0xC004_7506;
    pub const BUILD_TYPE: u32 = 0xC001_7507;
    pub const SET_DEBUG: u32 = 0x0000_7511;
    pub const INIT_HW: u32 = 0x8001_7513;
    pub const INIT_NETDEV: u32 = 0x4006_7514;
    pub const GET_INIT_STATUS: u32 = 0x8004_7515;
    pub const SET_UDI_LOG_MASK: u32 = 0x800C_7518;
    pub const SME_PRESENT: u32 = 0x4004_7519;
    pub const CFG_PERIOD_TRAFFIC: u32 = 0x4004_7521;
    pub const CFG_UAPSD_TRAFFIC: u32 = 0x4001_7522;
    pub const SOFTMAC_CFG: u32 = 0xC004_7530;

    /// The command's name, for the log.
    pub fn name(command: u32) -> &'static str {
        match command {
            GET_UDI_ENABLE => "UNIFI_GET_UDI_ENABLE",
            SET_UDI_ENABLE => "UNIFI_SET_UDI_ENABLE",
            GET_MIB => "UNIFI_GET_MIB",
            SET_MIB => "UNIFI_SET_MIB",
            CFG => "UNIFI_CFG",
            PUTEST => "UNIFI_PUTEST",
            BUILD_TYPE => "UNIFI_BUILD_TYPE",
            SET_DEBUG => "UNIFI_SET_DEBUG",
            INIT_HW => "UNIFI_INIT_HW",
            INIT_NETDEV => "UNIFI_INIT_NETDEV",
            GET_INIT_STATUS => "UNIFI_GET_INIT_STATUS",
            SET_UDI_LOG_MASK => "UNIFI_SET_UDI_LOG_MASK",
            SME_PRESENT => "UNIFI_SME_PRESENT",
            CFG_PERIOD_TRAFFIC => "UNIFI_CFG_PERIOD_TRAFFIC",
            CFG_UAPSD_TRAFFIC => "UNIFI_CFG_UAPSD_TRAFFIC",
            SOFTMAC_CFG => "UNIFI_SOFTMAC_CFG",
            _ => "?",
        }
    }
}

/// The size of the kernel's `union iwreq_data` on the unit (32-bit ARM).
pub const WIRELESS_REQUEST: usize = 16;

/// A call of the driver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// An `ioctl` of an open device: its `argument` is what the command writes (or, for a
    /// command without one, the plain argument, 32 bits).
    Ioctl { client: u32, command: u32, argument: Vec<u8> },
    /// A wireless extension request of interface `unifi<interface>`: the request as the kernel
    /// holds it (`union iwreq_data`) and the extra data it sets.
    Wireless { interface: u8, command: u16, request: [u8; WIRELESS_REQUEST], extra: Vec<u8> },
    /// A read of `/proc/driver/unifi0`.
    Proc,
}

/// Why a call isn't one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    Kind(u8),
    Truncated,
}

impl From<Truncated> for ParseError {
    fn from(_: Truncated) -> Self {
        ParseError::Truncated
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Kind(kind) => write!(f, "a call of unknown kind {kind}"),
            ParseError::Truncated => f.write_str("a call that ends early"),
        }
    }
}

impl std::error::Error for ParseError {}

impl Call {
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut reader = Reader::new(bytes);
        Ok(match reader.u8()? {
            1 => Call::Ioctl {
                client: reader.u32()?,
                command: reader.u32()?,
                argument: reader.rest().to_vec(),
            },
            2 => Call::Wireless {
                interface: reader.u8()?,
                command: reader.u16()?,
                request: reader.array()?,
                extra: reader.rest().to_vec(),
            },
            3 => Call::Proc,
            other => return Err(ParseError::Kind(other)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_the_drivers() {
        assert_eq!(
            Call::parse(&[1, 2, 0, 0, 0, 0x19, 0x75, 0x04, 0x40, 1, 0, 0, 0]),
            Ok(Call::Ioctl { client: 2, command: ioctl::SME_PRESENT, argument: vec![1, 0, 0, 0] })
        );
        let wireless = [&[2, 1, 0x1B, 0x8B][..], &[0; 16], b"NAC"].concat();
        assert_eq!(
            Call::parse(&wireless),
            Ok(Call::Wireless {
                interface: 1,
                command: 0x8B1B,
                request: [0; 16],
                extra: b"NAC".to_vec()
            })
        );
        assert_eq!(Call::parse(&[3]), Ok(Call::Proc));
        assert_eq!(Call::parse(&[4]), Err(ParseError::Kind(4)));
        assert_eq!(Call::parse(&[1, 2]), Err(ParseError::Truncated));
        assert_eq!(ioctl::name(ioctl::SME_PRESENT), "UNIFI_SME_PRESENT");
    }
}
