//! The UniFi interfaces' wireless extensions, as the driver answers them from what it knows:
//! for an idle chip, an interface that is associated with nobody and whose scans find nothing.
//!
//! Requests and answers are the kernel's `union iwreq_data` (16 bytes on the unit's 32-bit ARM)
//! and the extra data of the commands with an `iw_point`.

use super::call::WIRELESS_REQUEST;

/// Wireless extension commands (`SIOCSIW…`/`SIOCGIW…`).
pub mod command {
    pub const SIWCOMMIT: u16 = 0x8B00;
    pub const GIWNAME: u16 = 0x8B01;
    pub const SIWFREQ: u16 = 0x8B04;
    pub const GIWFREQ: u16 = 0x8B05;
    pub const SIWMODE: u16 = 0x8B06;
    pub const GIWMODE: u16 = 0x8B07;
    pub const GIWRANGE: u16 = 0x8B0B;
    pub const SIWAP: u16 = 0x8B14;
    pub const GIWAP: u16 = 0x8B15;
    pub const SIWMLME: u16 = 0x8B16;
    pub const SIWSCAN: u16 = 0x8B18;
    pub const GIWSCAN: u16 = 0x8B19;
    pub const SIWESSID: u16 = 0x8B1A;
    pub const GIWESSID: u16 = 0x8B1B;
    pub const SIWRATE: u16 = 0x8B20;
    pub const GIWRATE: u16 = 0x8B21;
    pub const SIWRTS: u16 = 0x8B22;
    pub const GIWRTS: u16 = 0x8B23;
    pub const SIWFRAG: u16 = 0x8B24;
    pub const GIWFRAG: u16 = 0x8B25;
    pub const SIWENCODE: u16 = 0x8B2A;
    pub const GIWENCODE: u16 = 0x8B2B;
    pub const SIWPOWER: u16 = 0x8B2C;
    pub const GIWPOWER: u16 = 0x8B2D;
    pub const SIWGENIE: u16 = 0x8B30;
    pub const GIWGENIE: u16 = 0x8B31;
    pub const SIWAUTH: u16 = 0x8B32;
    pub const GIWAUTH: u16 = 0x8B33;
    pub const SIWENCODEEXT: u16 = 0x8B34;
    pub const GIWENCODEEXT: u16 = 0x8B35;
    pub const SIWPMKSA: u16 = 0x8B36;
}

/// What the kernel's wireless extensions are, in the unit's kernel.
const WIRELESS_EXT: u8 = 22;
/// The version the driver was written for.
const WIRELESS_EXT_SOURCE: u8 = 21;
/// The size of `struct iw_range` on the unit, and where its versions are.
const RANGE: usize = 568;
const RANGE_VERSIONS: usize = 280;

const EOPNOTSUPP: i32 = -95;
/// `IW_ENCODE_DISABLED`.
const ENCODE_DISABLED: u16 = 0x8000;

/// The setting commands the driver takes.
const SETS: [u16; 15] = {
    use command::*;
    [
        SIWCOMMIT,
        SIWFREQ,
        SIWMODE,
        SIWAP,
        SIWMLME,
        SIWESSID,
        SIWRATE,
        SIWRTS,
        SIWFRAG,
        SIWENCODE,
        SIWPOWER,
        SIWGENIE,
        SIWAUTH,
        SIWENCODEEXT,
        SIWPMKSA,
    ]
};

/// The mode an interface is in (`IW_MODE_…`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Managed = 2,
    Master = 3,
}

/// The answer to a request: a status, the request back and the extra data got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub status: i32,
    pub request: [u8; WIRELESS_REQUEST],
    pub extra: Vec<u8>,
}

impl Answer {
    fn ok(request: [u8; WIRELESS_REQUEST], extra: Vec<u8>) -> Self {
        Self { status: 0, request, extra }
    }

    /// The answer as the driver's call returns it: the request, then the extra data.
    pub fn bytes(&self) -> Vec<u8> {
        [&self.request[..], &self.extra].concat()
    }
}

/// Answers `command` with `request` for an interface in `mode`, idle.
pub fn answer(command: u16, request: [u8; WIRELESS_REQUEST], mode: Mode) -> Answer {
    let mut reply = request;
    match command {
        command::GIWNAME => {
            reply = [0; WIRELESS_REQUEST];
            let name = b"IEEE 802.11abgn";
            reply[..name.len()].copy_from_slice(name);
            Answer::ok(reply, Vec::new())
        }
        command::GIWMODE => {
            reply[..4].copy_from_slice(&(mode as u32).to_le_bytes());
            Answer::ok(reply, Vec::new())
        }
        // No access point: `sa_family` ARPHRD_ETHER, no address.
        command::GIWAP => {
            reply = [0; WIRELESS_REQUEST];
            reply[0] = 1;
            Answer::ok(reply, Vec::new())
        }
        // No channel, no rate: not associated.
        command::GIWFREQ | command::GIWRATE => Answer::ok([0; WIRELESS_REQUEST], Vec::new()),
        // Not associated: no ESSID (an `iw_point` with no data, flags 0).
        command::GIWESSID => Answer::ok(point(request, 0), Vec::new()),
        command::GIWRANGE => {
            let mut range = vec![0; RANGE];
            range[RANGE_VERSIONS] = WIRELESS_EXT;
            range[RANGE_VERSIONS + 1] = WIRELESS_EXT_SOURCE;
            Answer::ok(point(request, 0), range)
        }
        // A scan starts, and finds nobody.
        command::SIWSCAN => Answer::ok(request, Vec::new()),
        command::GIWSCAN => Answer::ok(point(request, 0), Vec::new()),
        // No key, nothing set: disabled.
        command::GIWENCODE => Answer::ok(point(request, ENCODE_DISABLED), Vec::new()),
        // RTS, fragmentation, power management: off; no authentication parameter, no IE.
        command::GIWRTS | command::GIWFRAG | command::GIWPOWER => {
            let mut reply = [0; WIRELESS_REQUEST];
            reply[5] = 1;
            Answer::ok(reply, Vec::new())
        }
        command::GIWAUTH => Answer::ok([0; WIRELESS_REQUEST], Vec::new()),
        command::GIWGENIE | command::GIWENCODEEXT => Answer::ok(point(request, 0), Vec::new()),
        // What the SME is told to do: taken; with nobody in range, it comes to nothing.
        command if SETS.contains(&command) => Answer::ok(request, Vec::new()),
        _ => Answer { status: EOPNOTSUPP, request, extra: Vec::new() },
    }
}

/// The request with its `iw_point`'s flags set (its pointer and length are the kernel's).
fn point(request: [u8; WIRELESS_REQUEST], flags: u16) -> [u8; WIRELESS_REQUEST] {
    let mut reply = request;
    reply[6..8].copy_from_slice(&flags.to_le_bytes());
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_station_has_a_name_a_mode_and_no_network() {
        let name = answer(command::GIWNAME, [0; 16], Mode::Managed);
        assert_eq!(&name.request[..16], b"IEEE 802.11abgn\0");
        let mode = answer(command::GIWMODE, [0; 16], Mode::Master);
        assert_eq!(mode.request[..4], [3, 0, 0, 0]);
        let essid = answer(command::GIWESSID, [0xFF; 16], Mode::Managed);
        assert_eq!(
            (essid.status, &essid.request[4..8], essid.extra.len()),
            (0, &[0xFF, 0xFF, 0, 0][..], 0)
        );
    }

    #[test]
    fn scans_are_supported_and_find_nothing() {
        let range = answer(command::GIWRANGE, [0; 16], Mode::Managed);
        assert_eq!((range.extra.len(), range.extra[280]), (568, 22));
        assert_eq!(answer(command::SIWSCAN, [0; 16], Mode::Managed).status, 0);
        assert!(answer(command::GIWSCAN, [0; 16], Mode::Managed).extra.is_empty());
        assert_eq!(answer(0x8B26, [0; 16], Mode::Managed).status, EOPNOTSUPP);
        assert_eq!(answer(0x8B2B, [0; 16], Mode::Managed).request[6..8], [0, 0x80]);
    }
}
