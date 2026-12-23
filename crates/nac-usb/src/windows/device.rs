//! Host USB device enumeration via `usbipd-win`.
//!
//! `usbipd state` outputs a JSON snapshot of all USB devices visible to Windows (without needing
//! administrator privileges). Each entry carries the bus id, a human-readable description, the
//! Windows PnP instance id (from which vendor and product ids are extracted), whether the device
//! has been shared (`PersistedGuid` set via `usbipd bind`), whether it was force-bound, and
//! whether a client is currently attached.

use std::io;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;

use crate::backend::{DeviceIdentity, HostDevice, ShareState};

use super::process::run_command_capture;
use super::resolve_usbipd_exe;

/// How long `usbipd state` may take before it is killed and reported as timed out.
const ENUMERATE_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum stdout size accepted from `usbipd state` (1 MiB).
const MAX_STATE_OUTPUT: usize = 1 << 20;

/// Failure while querying `usbipd state`.
pub(super) enum EnumerateError {
    NotInstalled,
    Failed(String),
}

#[derive(Deserialize)]
struct RawState {
    #[serde(rename = "Devices", default)]
    devices: Vec<RawDevice>,
}

#[derive(Deserialize)]
struct RawDevice {
    #[serde(rename = "BusId")]
    bus_id: Option<String>,
    #[serde(rename = "ClientIPAddress")]
    client_ip: Option<String>,
    #[serde(rename = "Description")]
    description: Option<String>,
    #[serde(rename = "InstanceId")]
    instance_id: Option<String>,
    #[serde(rename = "IsForced", default)]
    is_forced: bool,
    #[serde(rename = "PersistedGuid")]
    persisted_guid: Option<String>,
}

fn parse_state(json: &str) -> Result<RawState, serde_json::Error> {
    serde_json::from_str(json.trim_start_matches('\u{feff}'))
}

/// Parses the JSON output of `usbipd state` into currently connected host USB devices.
///
/// Persisted devices that are currently unplugged have a `null` `BusId` and are skipped. Entries
/// with missing or unparseable VID/PID or invalid bus ids are ignored rather than failing the
/// whole list.
pub(super) fn parse_usbipd_state(json: &str) -> Result<Vec<HostDevice>, serde_json::Error> {
    let raw = parse_state(json)?;
    let mut devices = Vec::new();
    for entry in raw.devices {
        let Some(id) = entry.bus_id.map(|s| s.trim().to_owned()).filter(|s| is_valid_bus_id(s))
        else {
            continue;
        };
        let instance_id = entry.instance_id.unwrap_or_default();
        let Some((vendor_id, product_id)) = parse_vid_pid(&instance_id) else {
            continue;
        };
        let description = entry
            .description
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("USB device {:04x}:{:04x}", vendor_id, product_id));
        let share = match (
            entry.client_ip.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            entry.persisted_guid.filter(|s| !s.trim().is_empty()),
        ) {
            (Some(by), _) => ShareState::Attached { by, driver_replaced: entry.is_forced },
            (None, Some(_)) => ShareState::Shared { driver_replaced: entry.is_forced },
            (None, None) => ShareState::NotShared,
        };
        let identity = identity(&instance_id, &id);
        devices.push(HostDevice {
            id,
            identity,
            vendor_id,
            product_id,
            description,
            can_attach: matches!(share, ShareState::Shared { .. }),
            share,
            setup: None,
        });
    }
    devices.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(devices)
}

/// Returns whether `bus_id` is a valid USB/IP bus identifier (`1..32` ASCII digits, `.` or `-`,
/// starting and ending with an ASCII digit, e.g. `"1-4"` or `"2-3.1"`). Rejecting leading dashes
/// and arbitrary characters ensures elevated `usbipd` parameter formatting cannot inject flags or
/// extra arguments.
pub(super) fn is_valid_bus_id(bus_id: &str) -> bool {
    let bytes = bus_id.as_bytes();
    !bytes.is_empty()
        && bytes.len() < 32
        && bytes[0].is_ascii_digit()
        && bytes[bytes.len() - 1].is_ascii_digit()
        && bytes.iter().all(|b| b.is_ascii_digit() || *b == b'-' || *b == b'.')
}

/// Extracts `(vendor_id, product_id)` from a Windows PnP instance id such as
/// `USB\VID_1234&PID_5678\SERIAL` (case-insensitive).
fn parse_vid_pid(instance_id: &str) -> Option<(u16, u16)> {
    let upper = instance_id.to_ascii_uppercase();
    let vid = extract_hex4(&upper, "VID_")?;
    let pid = extract_hex4(&upper, "PID_")?;
    Some((vid, pid))
}

/// The device's identity from its instance id, whose last part is the device's serial number, or for
/// a device without one, a number Windows makes for the port, which contains `&`. Such a device is
/// known at the same port only.
pub(super) fn identity(instance_id: &str, bus_id: &str) -> DeviceIdentity {
    let id = instance_id.to_ascii_uppercase();
    let (_, last) = id.rsplit_once('\\').unwrap_or_default();
    if last.is_empty() || last.contains('&') {
        DeviceIdentity::new(format!("{id} at {bus_id}"))
    } else {
        DeviceIdentity::new(id)
    }
}

fn extract_hex4(haystack: &str, prefix: &str) -> Option<u16> {
    let start = haystack.find(prefix)? + prefix.len();
    let digits = haystack.get(start..start + 4)?;
    u16::from_str_radix(digits, 16).ok()
}

/// The devices `usbipd state` lists now.
pub(super) fn enumerate_usbipd(shutdown: &AtomicBool) -> Result<Vec<HostDevice>, EnumerateError> {
    parse_usbipd_state(&read_state(shutdown)?).map_err(unreadable)
}

/// The Windows PnP instance id of the device now at `bus_id`. It may contain the serial number, so
/// it doesn't belong in logs or messages.
pub(super) fn instance_id(bus_id: &str, shutdown: &AtomicBool) -> Result<String, String> {
    let state = read_state(shutdown).and_then(|json| parse_state(&json).map_err(unreadable));
    let state = state.map_err(|err| match err {
        EnumerateError::NotInstalled => "usbipd-win is not installed".to_owned(),
        EnumerateError::Failed(message) => message,
    })?;
    let mut devices = state.devices.into_iter();
    devices
        .find(|device| device.bus_id.as_deref().map(str::trim) == Some(bus_id))
        .and_then(|device| device.instance_id)
        .ok_or_else(|| "it isn't plugged in any more".to_owned())
}

fn unreadable(err: serde_json::Error) -> EnumerateError {
    EnumerateError::Failed(format!("unreadable usbipd state JSON: {err}"))
}

/// Runs `usbipd state` on the host, killing the subprocess promptly if `shutdown` is set or
/// [`ENUMERATE_TIMEOUT`] elapses.
fn read_state(shutdown: &AtomicBool) -> Result<String, EnumerateError> {
    let Some(exe) = resolve_usbipd_exe() else {
        return Err(EnumerateError::NotInstalled);
    };
    match run_command_capture(
        exe.as_os_str(),
        &["state"],
        ENUMERATE_TIMEOUT,
        MAX_STATE_OUTPUT,
        shutdown,
    ) {
        Ok(output) => Ok(output),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Err(EnumerateError::NotInstalled),
        Err(err) => Err(EnumerateError::Failed(err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connected_shared_attached_and_unplugged_devices() {
        let json = r#"{
            "Devices": [
                {
                    "BusId": "2-4",
                    "ClientIPAddress": null,
                    "Description": "Example Mobile Device",
                    "InstanceId": "USB\\VID_1209&PID_0001\\TESTSERIAL0001",
                    "IsForced": false,
                    "PersistedGuid": "00000000-0000-0000-0000-000000000001"
                },
                {
                    "BusId": "1-2",
                    "ClientIPAddress": "127.0.0.1",
                    "Description": "Example Flash Drive",
                    "InstanceId": "USB\\VID_1209&PID_0002\\TESTSERIAL0002",
                    "IsForced": true,
                    "PersistedGuid": "00000000-0000-0000-0000-000000000002"
                },
                {
                    "BusId": "3-1",
                    "ClientIPAddress": null,
                    "Description": "Example Unshared Peripheral",
                    "InstanceId": "USB\\Vid_1209&Pid_0003\\TESTSERIAL0003",
                    "IsForced": false,
                    "PersistedGuid": null
                },
                {
                    "BusId": null,
                    "ClientIPAddress": null,
                    "Description": "Unplugged Persisted Drive",
                    "InstanceId": "USB\\VID_1209&PID_0004\\TESTSERIAL0004",
                    "IsForced": false,
                    "PersistedGuid": "00000000-0000-0000-0000-000000000004"
                }
            ]
        }"#;

        let devices = parse_usbipd_state(json).unwrap();
        assert_eq!(devices.len(), 3);
        // Sorted by BusId.
        assert_eq!(devices[0].id, "1-2");
        assert_eq!(devices[0].vid_pid(), "1209:0002");
        assert_eq!(
            devices[0].share,
            ShareState::Attached { by: "127.0.0.1".into(), driver_replaced: true }
        );
        assert_eq!(devices[1].id, "2-4");
        assert_eq!(devices[1].vendor_id, 0x1209);
        assert_eq!(devices[1].product_id, 0x0001);
        assert_eq!(devices[1].share, ShareState::Shared { driver_replaced: false });
        assert_eq!(devices[2].id, "3-1");
        assert_eq!(devices[2].vid_pid(), "1209:0003");
        assert_eq!(devices[2].share, ShareState::NotShared);
        assert_eq!([0, 1, 2].map(|at| devices[at].can_attach), [false, true, false]);
    }

    #[test]
    fn a_device_is_known_by_its_serial_number_or_else_by_its_port() {
        let stick = r"USB\VID_1209&PID_0001\TESTSERIAL0001";
        assert_eq!(identity(stick, "1-2"), identity(&stick.to_lowercase(), "2-4"));
        assert_ne!(
            identity(stick, "1-2"),
            identity(r"USB\VID_1209&PID_0001\TESTSERIAL0002", "1-2")
        );
        let nameless = r"USB\VID_1209&PID_0001\5&1A2B3C4D&0&2";
        assert_eq!(identity(nameless, "1-2"), identity(nameless, "1-2"));
        assert_ne!(identity(nameless, "1-2"), identity(nameless, "1-3"));
    }

    #[test]
    fn ignores_entries_without_valid_vid_pid_and_rejects_malformed_json() {
        let json = r#"{
            "Devices": [
                {"BusId": "1-1", "Description": "No IDs", "InstanceId": "PCI\\VEN_8086"},
                {"BusId": "  ", "Description": "Blank bus", "InstanceId": "USB\\VID_1209&PID_0001\\X"},
                {"BusId": "1-2; calc", "Description": "Bad bus id", "InstanceId": "USB\\VID_1209&PID_0001\\Z"},
                {"BusId": "1-3", "Description": "", "InstanceId": "USB\\VID_1209&PID_0001\\Y"}
            ]
        }"#;
        let devices = parse_usbipd_state(json).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].description, "USB device 1209:0001");
        assert!(!is_valid_bus_id("1-2; calc"));
        assert!(!is_valid_bus_id("---"));
        assert!(!is_valid_bus_id("-1"));
        assert!(!is_valid_bus_id("1-"));
        assert!(is_valid_bus_id("2-3.1"));

        let with_bom = "\u{feff}{\"Devices\":[]}";
        assert!(parse_usbipd_state(with_bom).unwrap().is_empty());

        assert!(parse_usbipd_state("not json at all").is_err());
        assert!(parse_vid_pid("USB\\VID_ZZZZ&PID_1234\\0").is_none());
        assert!(parse_vid_pid("USB\\VID_123").is_none());
    }
}
