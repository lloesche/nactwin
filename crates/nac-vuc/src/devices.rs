//! The VUC's character devices as the firmware sees them.
//!
//! On the unit, Continental's `ntw.ko` runs the SPI link to the VUC and presents each logical
//! channel of it as `/dev/vuc_<channel>`: a read returns one frame, a write sends one. Byte 0 of
//! every frame names the channel in its low six bits. Frames from the VUC carry the bare channel
//! number; frames the firmware writes set bit 6 as well (`0x40 | channel`; the lifecycle manager
//! writes `0xc0 | channel`). The driver also has two devices of its own about the link's health,
//! read by the RTP router: `/dev/rtp_error` and `/dev/rtp_trace`.
//!
//! [`VucDevice`] lists the devices the firmware's processes open, plus `vuc_key3` (the driver's
//! third copy of the key channel, left unused by stock firmware). The driver registers further
//! channels (Bluetooth, amplifier, persistence, …) that nothing in the root filesystem uses, and
//! `vuc_lvds`, which only the display driver (`lvds_ts.ko`, a kernel module) reads.

use std::fmt;

/// The longest frame a channel carries (`ntw.ko`'s limit, the same for every channel but the
/// spy channel).
const MAX_FRAME: usize = 1019;
/// The spy channel's limit: link frames with a header.
const MAX_SPY_FRAME: usize = 2052;

/// Bit 6 of byte 0: the frame comes from the head unit.
pub const FROM_HEAD_UNIT: u8 = 0x40;
/// The channel bits of byte 0.
pub const CHANNEL_BITS: u8 = 0x3f;

/// A VUC character device served by the emulator (every device the firmware opens, plus
/// `vuc_key3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VucDevice {
    /// The lifecycle (NodeStateManager), see [`crate::sys`].
    Sys,
    /// Vehicle CAN data (the sensor framework), see [`crate::can`].
    Can,
    /// Panel and steering-wheel keys for the HMI, see [`crate::keys`].
    Key,
    /// The same key events for the audio system adapter.
    Key2,
    /// Third independent copy of the key channel (`ntw.ko` channel `0x33`), left free by the
    /// firmware so external readers can observe keys without stealing frames.
    Key3,
    /// Parking-beep volume and mute state (the audio system adapter), see [`crate::audio`].
    Aud,
    /// Diagnosis (the diagnosis manager), see [`crate::dia`].
    Dia,
    /// Software loading of the VUC (MotherboardLoader), see [`crate::swl`].
    Swl,
    /// The VUC's trace and error-memory channel (the SEM daemon), see [`crate::tra`].
    Tra,
    /// The driver's copy of the CAN channel's traffic, for the SEM daemon's CAN spy.
    CanSpy,
    /// The driver's trace of every link frame (`rtp_tracer`, a debugging tool).
    Spy,
    /// The radio's switched-mode power supply frequency, see [`crate::audio`].
    Rad,
    /// Engine sound generation, see [`crate::audio`].
    EngSnd,
    /// The DAB module's data, forwarded by the RTP router.
    Dab,
    /// The link's errors, one per read (the RTP router restarts the link on one).
    LinkErrors,
    /// The link's statistics as text (the RTP router prints them).
    LinkStatistics,
}

impl VucDevice {
    pub const ALL: [VucDevice; 16] = [
        VucDevice::Sys,
        VucDevice::Can,
        VucDevice::Key,
        VucDevice::Key2,
        VucDevice::Key3,
        VucDevice::Aud,
        VucDevice::Dia,
        VucDevice::Swl,
        VucDevice::Tra,
        VucDevice::CanSpy,
        VucDevice::Spy,
        VucDevice::Rad,
        VucDevice::EngSnd,
        VucDevice::Dab,
        VucDevice::LinkErrors,
        VucDevice::LinkStatistics,
    ];

    /// The device's position in [`ALL`](Self::ALL), for tables indexed by device.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The character device's name below `/dev`.
    pub const fn name(self) -> &'static str {
        match self {
            VucDevice::Sys => "vuc_sys",
            VucDevice::Can => "vuc_can",
            VucDevice::Key => "vuc_key",
            VucDevice::Key2 => "vuc_key2",
            VucDevice::Key3 => "vuc_key3",
            VucDevice::Aud => "vuc_aud",
            VucDevice::Dia => "vuc_dia",
            VucDevice::Swl => "vuc_swl",
            VucDevice::Tra => "vuc_tra",
            VucDevice::CanSpy => "vuc_canspy",
            VucDevice::Spy => "vuc_spy",
            VucDevice::Rad => "vuc_rad",
            VucDevice::EngSnd => "vuc_engsnd",
            VucDevice::Dab => "vuc_dab",
            VucDevice::LinkErrors => "rtp_error",
            VucDevice::LinkStatistics => "rtp_trace",
        }
    }

    /// The device's name in the link protocol (`wrote sys …`, see [`crate::protocol`]).
    pub fn link_name(self) -> &'static str {
        self.name().strip_prefix("vuc_").unwrap_or(self.name())
    }

    pub fn from_link_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|device| device.link_name() == name)
    }

    /// The channel number in byte 0 of the device's frames; `None` for the driver's own devices.
    /// All three key devices carry the key channel's frames.
    pub const fn channel(self) -> Option<u8> {
        Some(match self {
            VucDevice::Sys => 0x01,
            VucDevice::Can => 0x02,
            VucDevice::Key | VucDevice::Key2 | VucDevice::Key3 => 0x05,
            VucDevice::Tra => 0x07,
            VucDevice::Swl => 0x09,
            VucDevice::EngSnd => 0x0b,
            VucDevice::Dia => 0x10,
            VucDevice::Aud => 0x21,
            VucDevice::Rad => 0x22,
            VucDevice::Dab => 0x25,
            VucDevice::Spy => 0x26,
            VucDevice::CanSpy => 0x27,
            VucDevice::LinkErrors | VucDevice::LinkStatistics => return None,
        })
    }

    /// The longest write the device takes.
    pub const fn max_frame(self) -> usize {
        match self {
            VucDevice::Spy => MAX_SPY_FRAME,
            _ => MAX_FRAME,
        }
    }
}

impl fmt::Display for VucDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "/dev/{}", self.name())
    }
}

/// A frame the firmware wrote to a channel: its message type (byte 1) and parameters, if byte 0
/// names `channel` as written by the head unit.
pub fn from_head_unit(frame: &[u8], channel: u8) -> Option<(u8, &[u8])> {
    match frame {
        [first, kind, parameters @ ..]
            if first & CHANNEL_BITS == channel && first & FROM_HEAD_UNIT != 0 =>
        {
            Some((*kind, parameters))
        }
        _ => None,
    }
}

/// A frame from the VUC on `channel`: the channel, the message type and the parameters.
pub fn to_head_unit(channel: u8, kind: u8, parameters: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(2 + parameters.len());
    frame.extend([channel, kind]);
    frame.extend(parameters);
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_named_and_numbered_as_the_driver_does() {
        assert_eq!(VucDevice::Sys.name(), "vuc_sys");
        assert_eq!(VucDevice::CanSpy.link_name(), "canspy");
        assert_eq!(VucDevice::LinkErrors.link_name(), "rtp_error");
        assert_eq!(VucDevice::Key2.channel(), VucDevice::Key.channel());
        assert_eq!(VucDevice::Key3.channel(), VucDevice::Key.channel());
        assert_eq!(VucDevice::Key3.name(), "vuc_key3");
        assert_eq!(VucDevice::Key3.link_name(), "key3");
        for (index, device) in VucDevice::ALL.into_iter().enumerate() {
            assert_eq!(device.index(), index, "{device} is listed in order");
        }
        assert_eq!(VucDevice::Spy.max_frame(), 2052);
        for device in VucDevice::ALL {
            assert_eq!(VucDevice::from_link_name(device.link_name()), Some(device));
            assert!(device.channel().is_none_or(|channel| channel <= CHANNEL_BITS));
        }
        let channels: Vec<_> =
            VucDevice::ALL.iter().filter_map(|device| device.channel()).collect();
        let mut unique = channels.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), channels.len() - 2, "only the key channel has three devices");
    }

    #[test]
    fn frames_name_their_channel_and_direction() {
        assert_eq!(from_head_unit(&[0x49, 0x1a, 0x00], 0x09), Some((0x1a, &[0][..])));
        assert_eq!(from_head_unit(&[0xc1, 0x03, 0x02], 0x01), Some((0x03, &[2][..])));
        assert_eq!(from_head_unit(&[0x09, 0x1a, 0x00], 0x09), None, "from the VUC");
        assert_eq!(from_head_unit(&[0x50, 0x03], 0x09), None, "another channel");
        assert_eq!(from_head_unit(&[0x49], 0x09), None);
        assert_eq!(to_head_unit(0x0b, 0x02, &[1]), [0x0b, 0x02, 0x01]);
    }
}
