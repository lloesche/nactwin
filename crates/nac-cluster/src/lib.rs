//! The vehicle's instrument cluster (a separate ECU on the CAN bus) as the Continental NAC head
//! unit drives it.
//!
//! Outgoing CAN frames from the head unit's services pass through `libCanPlugIn.so` to
//! `/dev/vuc_can` (both standard 8-byte frames and reassembled USDT segmented payloads), across
//! the VUC link, and into [`Cluster::apply`]. This crate is pure decoding and state holding: no
//! I/O, no UI, no display-text formatting, and no panics on malformed or arbitrary guest bytes.
//!
//! Decoded state is retained until updated or cleared by subsequent frames, or until the caller
//! calls [`Cluster::clear`] (e.g. on VUC reconnect, watchdog reset or ignition off); periodic
//! frame timeouts are not modelled. See `docs/cluster.md` for frame layouts and evidence status.

pub mod audio;
mod bits;
pub mod clock;
pub mod nav;
pub mod personal;

pub use audio::{
    AudioSource, MediaInfo, MediaKind, PhoneCall, ProjectionInfo, ProjectionKind, RadioBand,
    RadioInfo,
};
use bits::set;
pub use clock::Clock;
pub use nav::{
    Distance, Eta, Guidance, IntersectionRose, ManeuverPicto, ManeuverShape, Navigation,
    RoseSegment, Side,
};
pub use personal::{PersonalConfig, PersonalWidget};

/// Standard 11-bit CAN IDs sent by the head unit that carry instrument-cluster display state.
pub mod can_id {
    /// Navigation guidance (MATT Gen 3, USDT segmented): zoom, street name, junction view.
    pub const NAV_MATT_GEN3: u16 = 0x0a9;
    /// Navigation status (`InfoNav`): active, calculating, pre-instruction, arrival distance/ETA.
    pub const INFO_NAV: u16 = 0x169;
    /// Speed limit and display authorization (`InfoNav2`).
    pub const INFO_NAV2: u16 = 0x1e9;
    /// Navigation guidance (MATT Gen 1/2, USDT segmented): zoom, street name, lane guidance.
    pub const NAV_MATT_GEN2: u16 = 0x229;
    /// Audio, radio, media, phone and smartphone projection export (USDT segmented).
    pub const AUDIO_EXPORT: u16 = 0x328;
    /// Local time broadcast by the BSI.
    pub const BSI_CLOCK: u16 = 0x276;
    /// Cluster theme and `Personal` view widget configuration (`P1`, `P2`, preview).
    pub const CLUSTER_PERSONAL: u16 = 0x2e9;
    /// Compact navigation guidance (`NavRosace`).
    pub const NAV_ROSACE: u16 = 0x3a1;
}

/// Decoded head-unit state displayed by the vehicle's instrument cluster.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cluster {
    /// Current audio, radio, phone or projection source (`0x328`), if active.
    pub audio: Option<AudioSource>,
    /// Navigation guidance and road speed limit (`0x169`, `0x1e9`, `0x3a1`, `0x229`, `0x0a9`).
    pub nav: Navigation,
    /// Date and time (`0x276`), once a valid frame has been received.
    pub clock: Option<Clock>,
    /// `Personal` view widget configuration (`0x2e9`), once a valid frame has been received.
    pub personal: Option<PersonalConfig>,
}

impl Cluster {
    /// Applies one outgoing CAN frame from the head unit.
    ///
    /// Returns `true` when the decoded cluster state changed, `false` for unrecognized IDs,
    /// malformed/short payloads, or duplicate state.
    pub fn apply(&mut self, id: u16, data: &[u8]) -> bool {
        match id {
            can_id::AUDIO_EXPORT => match audio::decode_export(data) {
                audio::AudioUpdate::Source(source) => set(&mut self.audio, Some(source)),
                audio::AudioUpdate::Clear => self.audio.take().is_some(),
                audio::AudioUpdate::Ignore => false,
            },
            can_id::INFO_NAV => self.nav.apply_info_nav(data),
            can_id::INFO_NAV2 => self.nav.apply_info_nav2(data),
            can_id::NAV_ROSACE => self.nav.apply_rosace(data),
            can_id::NAV_MATT_GEN2 => self.nav.apply_matt_gen2(data),
            can_id::NAV_MATT_GEN3 => self.nav.apply_matt_gen3(data),
            can_id::BSI_CLOCK => {
                Clock::from_bsi(data).is_some_and(|clock| set(&mut self.clock, Some(clock)))
            }
            can_id::CLUSTER_PERSONAL => {
                PersonalConfig::from_can(data).is_some_and(|cfg| set(&mut self.personal, Some(cfg)))
            }
            _ => false,
        }
    }

    /// Resets all state (e.g. when the ignition switches off or the head unit restarts).
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bsi_clock_ignores_short_flashing_and_reserved_dates() {
        let mut cluster = Cluster::default();
        let data = [0x9a, 4, 12, 9, 45, 0, 0, 0];
        assert!(cluster.apply(0x276, &data));
        assert!(!cluster.apply(0x276, &[0x9b, 4, 12, 9, 45, 0, 0]));
        assert!(!cluster.apply(0x276, &[0x9b, 0x14, 1, 0, 0, 0, 0, 0]));
        assert!(!cluster.apply(0x276, &[0xfe, 4, 1, 0, 0, 0, 0, 0]));
        assert_eq!(cluster.clock.unwrap().year, 2026);
    }

    #[test]
    fn applies_frames_reports_changes_and_clears() {
        let mut cluster = Cluster::default();

        assert!(!cluster.apply(0x224, &[0x01, 0x02, 0x03]));

        let mut radio = vec![0x00, 0x01, 0x14, 0x0a];
        radio.extend_from_slice(b"SWR3");
        assert!(cluster.apply(can_id::AUDIO_EXPORT, &radio));
        assert!(!cluster.apply(can_id::AUDIO_EXPORT, &radio));
        assert!(matches!(cluster.audio, Some(AudioSource::Radio(_))));

        assert!(cluster.apply(can_id::AUDIO_EXPORT, &[0x30]));
        assert_eq!(cluster.audio, None);
        assert!(!cluster.apply(can_id::AUDIO_EXPORT, &[0x30]));

        assert!(cluster.apply(can_id::INFO_NAV2, &[80, 0xff, 0x08, 0x00]));
        assert_eq!(cluster.nav.displayed_speed_limit(), Some(80));
        assert!(cluster.apply(can_id::BSI_CLOCK, &[26, 4, 12, 9, 45, 0, 0, 0]));
        assert_eq!(
            cluster.clock,
            Some(Clock { year: 2026, month: 4, day: 12, hour: 9, minute: 45 })
        );
        assert!(cluster.apply(can_id::CLUSTER_PERSONAL, &[0x01, 0x04, 0x50, 0, 0, 0, 0, 0]));
        assert!(!cluster.apply(can_id::CLUSTER_PERSONAL, &[0x01, 0x04, 0x50, 0, 0, 0, 0, 0]));
        // Unknown widget codes must leave the prior Personal configuration intact.
        assert!(!cluster.apply(can_id::CLUSTER_PERSONAL, &[0x01, 0x00, 0x00, 0, 0, 0, 0, 0]));
        assert_eq!(
            cluster.personal,
            Some(PersonalConfig {
                left: PersonalWidget::Blank,
                right: PersonalWidget::TripComputer,
                preview: false,
            })
        );

        cluster.clear();
        assert_eq!(cluster, Cluster::default());
    }

    #[test]
    fn malformed_and_arbitrary_inputs_never_panic() {
        let ids = [
            can_id::NAV_MATT_GEN3,
            can_id::INFO_NAV,
            can_id::INFO_NAV2,
            can_id::NAV_MATT_GEN2,
            can_id::AUDIO_EXPORT,
            can_id::BSI_CLOCK,
            can_id::CLUSTER_PERSONAL,
            can_id::NAV_ROSACE,
            0x000,
            0x7ff,
            0xffff,
        ];
        let mut cluster = Cluster::default();
        let mut state: u64 = 0x5eed_cafe_1234_5678;
        let mut next_byte = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 56) as u8
        };

        for &id in &ids {
            cluster.apply(id, &[]);
            for len in 1..=16 {
                cluster.apply(id, &vec![0x00; len]);
                cluster.apply(id, &vec![0xff; len]);
            }
            cluster.apply(id, &vec![0xaa; 512]);
        }

        for _ in 0..2000 {
            let id = ids[(next_byte() as usize) % ids.len()];
            let len = (next_byte() as usize) % 161;
            let payload: Vec<u8> = (0..len).map(|_| next_byte()).collect();
            let _ = cluster.apply(id, &payload);
        }
    }
}
