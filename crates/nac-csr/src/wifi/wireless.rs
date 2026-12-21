//! The UniFi interfaces' wireless extensions (`SIOCSIW…`/`SIOCGIW…`).
//!
//! Requests and answers use the unit's 32-bit ARM layout for `union iwreq_data` (16 bytes) and
//! `struct iw_event` (packed stream in `SIOCGIWSCAN`), bypassing the x86-64 guest kernel's
//! `iwe_stream_add_*` compat mismatch under `/qemu-arm`.

use super::call::WIRELESS_REQUEST;
use super::network::{ActiveAp, CHANNEL, FREQUENCY_MHZ};
use super::wpa;

/// Wireless extension commands (`SIOCSIW…`/`SIOCGIW…`) and scan events (`IWEV…`).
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
    pub const IWEVQUAL: u16 = 0x8C01;
    pub const IWEVGENIE: u16 = 0x8C05;
}

/// What the kernel's wireless extensions are, in the unit's kernel.
const WIRELESS_EXT: u8 = 22;
/// The version the driver was written for.
const WIRELESS_EXT_SOURCE: u8 = 21;

/// Verified `struct iw_range` layout (Linux 6.6 UAPI, identical on ARM32 and x86-64).
const RANGE_SIZE: usize = 568;
const RANGE_MAX_QUAL: usize = 44;
const RANGE_AVG_QUAL: usize = 48;
const RANGE_NUM_BITRATES: usize = 52;
const RANGE_BITRATES: usize = 56;
const RANGE_VERSIONS: usize = 280;
const RANGE_NUM_CHANNELS: usize = 304;
const RANGE_NUM_FREQUENCY: usize = 306;
const RANGE_FREQ: usize = 308;
const RANGE_ENC_CAPA: usize = 564;

/// `IW_ENC_CAPA_WPA | IW_ENC_CAPA_WPA2 | IW_ENC_CAPA_CIPHER_TKIP | IW_ENC_CAPA_CIPHER_CCMP`.
/// Deliberately omits `IW_ENC_CAPA_4WAY_HANDSHAKE` (`0x10`) so `wpa_supplicant` runs the real
/// 4-way handshake in userspace over `AF_PACKET` (`0x888E`).
pub const ENC_CAPA: u32 = 0x0000_000F;

/// Fixed strong signal level reported for the in-range virtual AP: -45 dBm (qual 70/70).
const SIGNAL_QUAL: u8 = 70;
const SIGNAL_DBM_LEVEL: u8 = (-45i8) as u8;
/// `IW_QUAL_QUAL_UPDATED (0x01) | IW_QUAL_LEVEL_UPDATED (0x02) | IW_QUAL_DBM (0x08) |
/// IW_QUAL_NOISE_INVALID (0x40)` (from Linux `<linux/wireless.h>`).
const QUAL_DBM: u8 = 0x08;
const QUAL_UPDATED_DBM: u8 = 0x01 | 0x02 | QUAL_DBM | 0x40;

/// Maximum advertised 802.11g bitrate (54 Mbps).
const BITRATE_54M: i32 = 54_000_000;
/// 2.4 GHz channels 1..=13 in MHz.
const CHANNELS_2GHZ: [i32; 13] =
    [2412, 2417, 2422, 2427, 2432, 2437, 2442, 2447, 2452, 2457, 2462, 2467, 2472];

pub const E2BIG: i32 = -7;
const EOPNOTSUPP: i32 = -95;
/// `ARPHRD_ETHER`.
const ARPHRD_ETHER: u16 = 1;
/// `IW_ENCODE_DISABLED` / `IW_ENCODE_NOKEY`.
const ENCODE_DISABLED: u16 = 0x8000;
const ENCODE_NOKEY: u16 = 0x0800;

/// The setting commands the driver accepts.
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

/// Read-only view of an associated station for WEXT `GIW*` replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Association<'a> {
    pub bssid: [u8; 6],
    pub ssid: &'a str,
    pub secured: bool,
}

/// The answer to a request: a status, the request back and the extra data got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub status: i32,
    pub request: [u8; WIRELESS_REQUEST],
    pub extra: Vec<u8>,
}

impl Answer {
    pub(crate) fn ok(request: [u8; WIRELESS_REQUEST], extra: Vec<u8>) -> Self {
        Self { status: 0, request, extra }
    }

    pub(crate) fn err(status: i32, request: [u8; WIRELESS_REQUEST]) -> Self {
        Self { status, request, extra: Vec::new() }
    }

    /// The answer as the driver's call returns it: the request, then the extra data.
    pub fn bytes(&self) -> Vec<u8> {
        [&self.request[..], &self.extra].concat()
    }
}

/// Extracts `iw_point.length` from an ARM32 `union iwreq_data`.
pub fn point_length(request: &[u8; WIRELESS_REQUEST]) -> usize {
    usize::from(u16::from_le_bytes([request[4], request[5]]))
}

/// Extracts `iw_point.flags` from an ARM32 `union iwreq_data`.
pub fn point_flags(request: &[u8; WIRELESS_REQUEST]) -> u16 {
    u16::from_le_bytes([request[6], request[7]])
}

/// Encodes a `struct sockaddr` (`ARPHRD_ETHER` + 6-byte MAC) into `union iwreq_data`.
pub fn sockaddr(mac: [u8; 6]) -> [u8; WIRELESS_REQUEST] {
    let mut out = [0u8; WIRELESS_REQUEST];
    out[0..2].copy_from_slice(&ARPHRD_ETHER.to_le_bytes());
    out[2..8].copy_from_slice(&mac);
    out
}

/// Encodes a `struct iw_freq` (8 bytes) for a frequency in MHz and channel number.
fn iw_freq(mhz: i32, channel: u8) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[0..4].copy_from_slice(&mhz.to_le_bytes());
    out[4..6].copy_from_slice(&6i16.to_le_bytes()); // * 10^6 Hz
    out[6] = channel;
    out
}

/// Builds the 568-byte `struct iw_range` advertising 2.4 GHz channels and WPA/WPA2 CCMP/TKIP.
pub fn range_bytes() -> Vec<u8> {
    let mut range = vec![0u8; RANGE_SIZE];
    // max_qual / avg_qual (dBm scale, qual out of 70).
    range[RANGE_MAX_QUAL..RANGE_MAX_QUAL + 4].copy_from_slice(&[SIGNAL_QUAL, 0, 0, QUAL_DBM]);
    range[RANGE_AVG_QUAL..RANGE_AVG_QUAL + 4].copy_from_slice(&[
        SIGNAL_QUAL / 2,
        (-70i8) as u8,
        0,
        QUAL_DBM,
    ]);
    // Standard 802.11b/g bitrates.
    const RATES: [i32; 4] = [1_000_000, 11_000_000, 24_000_000, BITRATE_54M];
    range[RANGE_NUM_BITRATES] = RATES.len() as u8;
    for (i, rate) in RATES.iter().enumerate() {
        let off = RANGE_BITRATES + i * 4;
        range[off..off + 4].copy_from_slice(&rate.to_le_bytes());
    }
    range[RANGE_VERSIONS] = WIRELESS_EXT;
    range[RANGE_VERSIONS + 1] = WIRELESS_EXT_SOURCE;
    range[RANGE_NUM_CHANNELS..RANGE_NUM_CHANNELS + 2]
        .copy_from_slice(&(CHANNELS_2GHZ.len() as u16).to_le_bytes());
    range[RANGE_NUM_FREQUENCY] = CHANNELS_2GHZ.len() as u8;
    for (i, &mhz) in CHANNELS_2GHZ.iter().enumerate() {
        let off = RANGE_FREQ + i * 8;
        range[off..off + 8].copy_from_slice(&iw_freq(mhz, (i + 1) as u8));
    }
    range[RANGE_ENC_CAPA..RANGE_ENC_CAPA + 4].copy_from_slice(&ENC_CAPA.to_le_bytes());
    range
}

/// Appends one packed ARM32 `struct iw_event` (header `[len: u16, cmd: u16]` + payload).
fn push_event(buf: &mut Vec<u8>, cmd: u16, payload: &[u8]) {
    let len = u16::try_from(4 + payload.len()).expect("WEXT event fits u16");
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(&cmd.to_le_bytes());
    buf.extend_from_slice(payload);
}

/// Appends one packed ARM32 `iw_point` `struct iw_event` (`IW_EV_POINT_PK_LEN = 8` + data).
fn push_point_event(buf: &mut Vec<u8>, cmd: u16, flags: u16, data: &[u8]) {
    let len = u16::try_from(8 + data.len()).expect("WEXT point event fits u16");
    let data_len = u16::try_from(data.len()).expect("WEXT point payload fits u16");
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(&cmd.to_le_bytes());
    buf.extend_from_slice(&data_len.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(data);
}

/// Encodes scan results for `ap` in exact ARM32 `struct iw_event` wire layout.
///
/// Returns `-E2BIG` when `max_len` is non-zero and smaller than the encoded result so
/// `wpa_supplicant` retries with a larger buffer.
pub fn encode_scan_results(ap: Option<&ActiveAp<'_>>, max_len: usize) -> Result<Vec<u8>, i32> {
    let Some(ap) = ap else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(160);
    // 1. BSSID (starts the BSS entry in wpa_driver_wext_get_scan_results).
    push_event(&mut out, command::GIWAP, &sockaddr(ap.bssid));
    // 2. ESSID.
    push_point_event(&mut out, command::GIWESSID, 1, ap.ssid.as_bytes());
    // 3. Mode (Master / Infrastructure BSS).
    push_event(&mut out, command::GIWMODE, &(Mode::Master as u32).to_le_bytes());
    // 4. Frequency / channel (2437 MHz, ch 6).
    push_event(&mut out, command::GIWFREQ, &iw_freq(FREQUENCY_MHZ as i32, CHANNEL));
    // 5. Signal quality (-45 dBm, qual 70/70).
    push_event(&mut out, command::IWEVQUAL, &[SIGNAL_QUAL, SIGNAL_DBM_LEVEL, 0, QUAL_UPDATED_DBM]);
    // 6. Privacy capability (Open vs WPA2).
    let encode_flags = if ap.is_wpa2() { ENCODE_NOKEY } else { ENCODE_DISABLED };
    push_point_event(&mut out, command::GIWENCODE, encode_flags, &[]);
    // 7. Maximum bitrate (54 Mbps).
    let mut rate = [0u8; 8];
    rate[0..4].copy_from_slice(&BITRATE_54M.to_le_bytes());
    push_event(&mut out, command::GIWRATE, &rate);
    // 8. RSN IE (WPA2-PSK CCMP) when secured.
    if ap.is_wpa2() {
        push_point_event(&mut out, command::IWEVGENIE, 0, &wpa::RSN_IE);
    }
    if max_len > 0 && out.len() > max_len {
        return Err(E2BIG);
    }
    Ok(out)
}

/// Answers `command` with `request` for an interface in `mode`, idle (no active association).
pub fn answer(command: u16, request: [u8; WIRELESS_REQUEST], mode: Mode) -> Answer {
    answer_with(command, request, mode, None, None)
}

/// Answers `command` with `request` given an optional active scan AP and current association.
pub fn answer_with(
    command: u16,
    request: [u8; WIRELESS_REQUEST],
    mode: Mode,
    ap: Option<&ActiveAp<'_>>,
    assoc: Option<Association<'_>>,
) -> Answer {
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
        command::GIWAP => {
            let bssid = assoc.map_or([0; 6], |a| a.bssid);
            Answer::ok(sockaddr(bssid), Vec::new())
        }
        command::GIWFREQ => {
            reply = [0; WIRELESS_REQUEST];
            if assoc.is_some() {
                reply[..8].copy_from_slice(&iw_freq(FREQUENCY_MHZ as i32, CHANNEL));
            }
            Answer::ok(reply, Vec::new())
        }
        command::GIWRATE => {
            reply = [0; WIRELESS_REQUEST];
            if assoc.is_some() {
                reply[..4].copy_from_slice(&BITRATE_54M.to_le_bytes());
            }
            Answer::ok(reply, Vec::new())
        }
        command::GIWESSID => match assoc {
            Some(a) => Answer::ok(point(request, 1), a.ssid.as_bytes().to_vec()),
            None => Answer::ok(point(request, 0), Vec::new()),
        },
        command::GIWRANGE => Answer::ok(point(request, 0), range_bytes()),
        command::SIWSCAN => Answer::ok(request, Vec::new()),
        command::GIWSCAN => match encode_scan_results(ap, point_length(&request)) {
            Ok(bytes) => Answer::ok(point(request, 0), bytes),
            Err(status) => Answer::err(status, point(request, 0)),
        },
        command::GIWENCODE => {
            let flags = match assoc {
                Some(a) if a.secured => ENCODE_NOKEY,
                _ => ENCODE_DISABLED,
            };
            Answer::ok(point(request, flags), Vec::new())
        }
        // RTS, fragmentation, power management: off; no authentication parameter, no IE.
        command::GIWRTS | command::GIWFRAG | command::GIWPOWER => {
            let mut reply = [0; WIRELESS_REQUEST];
            reply[5] = 1;
            Answer::ok(reply, Vec::new())
        }
        command::GIWAUTH => Answer::ok([0; WIRELESS_REQUEST], Vec::new()),
        command::GIWGENIE | command::GIWENCODEEXT => Answer::ok(point(request, 0), Vec::new()),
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
    use crate::wifi::network::AP_BSSID;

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
    fn range_advertises_wpa2_ccmp_at_exact_uapi_offsets() {
        let range = answer(command::GIWRANGE, [0; 16], Mode::Managed);
        assert_eq!(range.extra.len(), 568);
        assert_eq!(range.extra[280], 22);
        assert_eq!(range.extra[281], 21);
        assert_eq!(u16::from_le_bytes([range.extra[304], range.extra[305]]), 13);
        assert_eq!(range.extra[306], 13);
        assert_eq!(u32::from_le_bytes(range.extra[564..568].try_into().unwrap()), ENC_CAPA);
        // Must NOT set IW_ENC_CAPA_4WAY_HANDSHAKE (0x10) so wpa_supplicant runs EAPOL 4-way.
        assert_eq!(ENC_CAPA & 0x10, 0);
    }

    #[test]
    fn scan_stream_packs_exact_arm32_iw_event_records_and_respects_e2big() {
        let ap = ActiveAp { bssid: AP_BSSID, ssid: "nactwin", passphrase: Some("secret12") };
        let encoded = encode_scan_results(Some(&ap), 4096).unwrap();

        // Walk the packed ARM32 iw_event stream from start to end and verify every command.
        let mut pos = 0;
        let mut cmds = Vec::new();
        let mut saw_rsn = false;
        while pos < encoded.len() {
            let len = u16::from_le_bytes([encoded[pos], encoded[pos + 1]]) as usize;
            let cmd = u16::from_le_bytes([encoded[pos + 2], encoded[pos + 3]]);
            assert!(len >= 8 && pos + len <= encoded.len(), "bad event len {len} at {pos}");
            if cmd == command::GIWAP {
                assert_eq!(len, 20);
                assert_eq!(&encoded[pos + 6..pos + 12], &AP_BSSID);
            } else if cmd == command::GIWESSID {
                assert_eq!(len, 8 + 7);
                assert_eq!(&encoded[pos + 8..pos + 15], b"nactwin");
            } else if cmd == command::IWEVGENIE {
                assert_eq!(len, 8 + wpa::RSN_IE.len());
                assert_eq!(&encoded[pos + 8..pos + 8 + wpa::RSN_IE.len()], &wpa::RSN_IE);
                saw_rsn = true;
            }
            cmds.push(cmd);
            pos += len;
        }
        assert_eq!(pos, encoded.len());
        assert!(saw_rsn);
        assert_eq!(
            cmds,
            [
                command::GIWAP,
                command::GIWESSID,
                command::GIWMODE,
                command::GIWFREQ,
                command::IWEVQUAL,
                command::GIWENCODE,
                command::GIWRATE,
                command::IWEVGENIE,
            ]
        );
        // Too-small caller buffer returns -E2BIG.
        assert_eq!(encode_scan_results(Some(&ap), encoded.len() - 1), Err(E2BIG));
        // Open AP omits IWEVGENIE and sets IW_ENCODE_DISABLED.
        let open = ActiveAp { bssid: AP_BSSID, ssid: "nactwin", passphrase: None };
        let open_bytes = encode_scan_results(Some(&open), 4096).unwrap();
        assert_eq!(open_bytes.len(), encoded.len() - (8 + wpa::RSN_IE.len()));
    }

    #[test]
    fn scans_are_supported_and_find_nothing_when_idle() {
        assert_eq!(answer(command::SIWSCAN, [0; 16], Mode::Managed).status, 0);
        assert!(answer(command::GIWSCAN, [0; 16], Mode::Managed).extra.is_empty());
        assert_eq!(answer(0x8B26, [0; 16], Mode::Managed).status, EOPNOTSUPP);
        assert_eq!(answer(0x8B2B, [0; 16], Mode::Managed).request[6..8], [0, 0x80]);
    }
}
