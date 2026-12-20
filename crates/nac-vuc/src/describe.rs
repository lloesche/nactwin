//! What the firmware did with a VUC device, in words, for the daemon's log.

use crate::cuse_device::DeviceEvent;
use crate::devices::VucDevice;
use crate::protocol::hex;
use crate::{can, dia, sys};

/// `event` on `device` as a log line: `/dev/vuc_sys > c10302 (reached user-on)` for a frame
/// the firmware wrote; `None` for what isn't worth a line.
pub fn device_event(device: VucDevice, event: &DeviceEvent) -> Option<String> {
    Some(match event {
        DeviceEvent::Wrote { frame, .. } => match meaning(frame) {
            Some(meaning) => format!("{device} > {} ({meaning})", hex(frame)),
            None => format!("{device} > {}", hex(frame)),
        },
        DeviceEvent::Opened { handle } => format!("{device} opened (handle {handle})"),
        DeviceEvent::Released { handle } => format!("{device} closed (handle {handle})"),
        DeviceEvent::Created => return None,
    })
}

/// A frame the VUC sends, as a log line: `/dev/vuc_sys < 010202`.
pub fn sent(device: VucDevice, frame: &[u8], handle: Option<u64>) -> String {
    match handle {
        Some(handle) => format!("{device} < {} (handle {handle})", hex(frame)),
        None => format!("{device} < {}", hex(frame)),
    }
}

/// What a frame from the firmware means, where that is known and worth saying.
fn meaning(frame: &[u8]) -> Option<String> {
    if let Some(sys_frame) = sys::FirmwareFrame::parse(frame) {
        return Some(match sys_frame {
            sys::FirmwareFrame::Ready => "SoC ready".into(),
            sys::FirmwareFrame::Reached(mode) => format!("reached {}", mode.name()),
            sys::FirmwareFrame::PhoneActive(true) => "phone active".into(),
            sys::FirmwareFrame::PhoneActive(false) => "phone inactive".into(),
            sys::FirmwareFrame::EmergencyShutdownAck => "emergency shutdown ack".into(),
            sys::FirmwareFrame::Temperature(celsius) => format!("{celsius} °C"),
            sys::FirmwareFrame::SwlCriticalSection(true) => "SWL critical section start".into(),
            sys::FirmwareFrame::SwlCriticalSection(false) => "SWL critical section end".into(),
            sys::FirmwareFrame::HmiReady => "HMI ready".into(),
            sys::FirmwareFrame::FastShutdownAck => "fast shutdown ack".into(),
        });
    }
    if let Some(can::FirmwareFrame::Transmit { id, data, .. }) = can::FirmwareFrame::parse(frame) {
        return Some(format!("CAN tx 0x{id:03x} ({} B)", data.len()));
    }
    dia::FirmwareFrame::parse(frame).map(|frame| frame.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrote(frame: &[u8]) -> DeviceEvent {
        DeviceEvent::Wrote { handle: 1, frame: frame.to_vec() }
    }

    #[test]
    fn frames_are_described_with_their_meaning() {
        let line = |device, frame: &[u8]| device_event(device, &wrote(frame)).unwrap();
        assert_eq!(
            line(VucDevice::Sys, &[0xc1, 0x00, 0x00, 0x00, 0x00, 0x00]),
            "/dev/vuc_sys > c10000000000 (SoC ready)"
        );
        assert_eq!(
            line(VucDevice::Sys, &[0xc1, 0x03, 0x02]),
            "/dev/vuc_sys > c10302 (reached user-on)"
        );
        assert_eq!(
            line(VucDevice::Sys, &[0xc1, 0x05, 0x02]),
            "/dev/vuc_sys > c10502 (phone active)"
        );
        assert_eq!(line(VucDevice::Sys, &[0xc1, 0x0f, 0x01]), "/dev/vuc_sys > c10f01 (HMI ready)");
        assert_eq!(
            line(VucDevice::Sys, &[0xc1, 0x12, 0x00]),
            "/dev/vuc_sys > c11200 (fast shutdown ack)"
        );
        assert_eq!(line(VucDevice::Sys, &[0xc1, 0x0c, 45]), "/dev/vuc_sys > c10c2d (45 °C)");
        assert_eq!(
            line(VucDevice::Swl, &[0x50, 0x03, 9, 1]),
            "/dev/vuc_swl > 50030901 (DTC 9 state 1)"
        );
        assert_eq!(
            line(VucDevice::Can, &[0x42, 0x02, 0x03, 0x28, 1, 0x30]),
            "/dev/vuc_can > 420203280130 (CAN tx 0x328 (1 B))"
        );
        assert_eq!(line(VucDevice::Aud, &[0x61, 0x04, 0x01]), "/dev/vuc_aud > 610401");
        assert_eq!(sent(VucDevice::Sys, &[1, 2, 2], Some(3)), "/dev/vuc_sys < 010202 (handle 3)");
    }

    #[test]
    fn opening_and_closing_are_described_and_creation_is_not() {
        let opened = device_event(VucDevice::Key, &DeviceEvent::Opened { handle: 2 });
        assert_eq!(opened.as_deref(), Some("/dev/vuc_key opened (handle 2)"));
        let closed = device_event(VucDevice::Key, &DeviceEvent::Released { handle: 2 });
        assert_eq!(closed.as_deref(), Some("/dev/vuc_key closed (handle 2)"));
        assert_eq!(device_event(VucDevice::Key, &DeviceEvent::Created), None);
    }
}
