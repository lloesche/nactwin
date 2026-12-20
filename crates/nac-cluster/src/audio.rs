//! Audio, radio, media, phone and smartphone-projection export (`0x328`).
//!
//! From the firmware's code, frame `0x328` is a segmented (USDT) CAN frame assembled by
//! `SensorFramework`'s export component from the tuner, media, phone and projection applications
//! and sent over `/dev/vuc_can`. `B0.0` (4 bits) selects the active source type (`0` radio, `1`
//! phone, `2` media, `3` none/off, `4` projection), followed by source-specific metadata and a
//! UTF-8 label of up to 90 bytes displayed in the cluster's header bar.

use crate::bits::{decode_text, read_bits};

/// Maximum byte length of the UTF-8 audio/station/caller text field in `0x328`.
const MAX_AUDIO_TEXT_BYTES: usize = 90;
/// Sentinel for an unavailable 11-bit radio frequency or DAB channel in `0x328` type 0.
const INVALID_RADIO_FREQ: u16 = 0x7ff;
/// Base FM frequency in kHz: `freq_kHz = 50_000 + raw * 50`.
const FM_BASE_KHZ: u32 = 50_000;
const FM_STEP_KHZ: u32 = 50;
/// Sentinel for an unavailable 16-bit track number or count in `0x328` type 2.
const INVALID_TRACK: u16 = 0xffff;

/// Active audio or hands-free phone source reported to the cluster on `0x328`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioSource {
    /// Broadcast tuner (`B0.0(4b) == 0`).
    Radio(RadioInfo),
    /// Active hands-free phone call (`B0.0(4b) == 1`).
    Phone(PhoneCall),
    /// Local or Bluetooth media playback (`B0.0(4b) == 2`).
    Media(MediaInfo),
    /// Smartphone projection audio (`B0.0(4b) == 4`).
    Projection(ProjectionInfo),
}

/// Broadcast tuner band carried in `0x328` type 0 (`B1.5`, 3 bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioBand {
    /// FM band (`0` or `1`).
    Fm,
    /// DAB digital radio (`3`).
    Dab,
    /// AM band (`5`).
    Am,
    /// Unrecognized band code.
    Unknown(u8),
}

impl RadioBand {
    fn from_code(code: u8) -> Self {
        match code {
            0 | 1 => RadioBand::Fm,
            3 => RadioBand::Dab,
            5 => RadioBand::Am,
            other => RadioBand::Unknown(other),
        }
    }
}

/// Broadcast tuner state decoded from `0x328` type 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RadioInfo {
    /// Active tuner band.
    pub band: RadioBand,
    /// Tuned frequency in kHz for FM (e.g. `101_700` for 101.7 MHz) and AM (e.g. `540` kHz).
    pub frequency_khz: Option<u32>,
    /// DAB channel or ensemble index when [`Self::band`] is [`RadioBand::Dab`].
    pub dab_channel: Option<u16>,
    /// Memory preset number (`1..=15`), if one is selected.
    pub preset: Option<u8>,
    /// Station name (RDS PS or DAB label), trimmed and sanitized.
    pub station: String,
    /// True while the tuner is scanning for a station.
    pub seeking: bool,
    /// True while a traffic announcement is active.
    pub traffic_announcement: bool,
    /// True while tuner audio is muted.
    pub muted: bool,
}

/// Active hands-free call state decoded from `0x328` type 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneCall {
    /// Number of active or held calls (`0..=3`).
    pub call_count: u8,
    /// Index of the foreground call (`0..=3`).
    pub active_call: u8,
    /// Caller name or phone number, trimmed and sanitized.
    pub caller: String,
}

/// Media device kind carried in `0x328` type 2 (`B0.4`, 3 bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    /// Compact disc (`0`).
    Cd,
    /// CD changer (`1`).
    CdChanger,
    /// Auxiliary analog input (`2`).
    Aux,
    /// USB storage or iPod (`3`).
    Usb,
    /// Internal jukebox storage (`4`).
    Jukebox,
    /// Bluetooth A2DP audio (`5`).
    Bluetooth,
    /// Unrecognized device code.
    Unknown(u8),
}

impl MediaKind {
    fn from_code(code: u8) -> Self {
        match code {
            0 => MediaKind::Cd,
            1 => MediaKind::CdChanger,
            2 => MediaKind::Aux,
            3 => MediaKind::Usb,
            4 => MediaKind::Jukebox,
            5 => MediaKind::Bluetooth,
            other => MediaKind::Unknown(other),
        }
    }
}

/// Media playback state decoded from `0x328` type 2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaInfo {
    /// Active media device kind.
    pub kind: MediaKind,
    /// Current track number, when reported (non-zero and not `0xffff`).
    pub track: Option<u16>,
    /// Total track count in the active playlist or folder, when reported.
    pub total_tracks: Option<u16>,
    /// Track title or filename, trimmed and sanitized.
    pub title: String,
    /// True while media playback is muted.
    pub muted: bool,
}

/// Smartphone projection kind carried in `0x328` type 4 (`B0.4`, 3 bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectionKind {
    /// MirrorLink (`5`, from firmware code).
    MirrorLink,
    /// Apple CarPlay (`6`, inferred).
    CarPlay,
    /// Android Auto (`7`, from firmware code).
    AndroidAuto,
    /// Unrecognized projection code.
    Unknown(u8),
}

impl ProjectionKind {
    fn from_code(code: u8) -> Self {
        match code {
            5 => ProjectionKind::MirrorLink,
            6 => ProjectionKind::CarPlay,
            7 => ProjectionKind::AndroidAuto,
            other => ProjectionKind::Unknown(other),
        }
    }
}

/// Smartphone projection audio state decoded from `0x328` type 4.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionInfo {
    /// Active smartphone projection protocol.
    pub kind: ProjectionKind,
    /// Track or app label, trimmed and sanitized.
    pub title: String,
    /// True while projection audio is muted.
    pub muted: bool,
}

/// Outcome of decoding a `0x328` frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AudioUpdate {
    /// Set the active source.
    Source(AudioSource),
    /// Explicitly cleared (`B0.0(4b) == 3`: off / no active source).
    Clear,
    /// Malformed or unrecognized payload — leave previous state unchanged.
    Ignore,
}

/// Decodes a `0x328` USDT audio/phone export payload.
pub(crate) fn decode_export(data: &[u8]) -> AudioUpdate {
    let Some(source_type) = read_bits(data, 0, 0, 4) else {
        return AudioUpdate::Ignore;
    };
    match source_type {
        0 => decode_radio(data).map_or(AudioUpdate::Ignore, AudioUpdate::Source),
        1 => decode_phone(data).map_or(AudioUpdate::Ignore, AudioUpdate::Source),
        2 => decode_media(data).map_or(AudioUpdate::Ignore, AudioUpdate::Source),
        3 => AudioUpdate::Clear,
        4 => decode_projection(data).map_or(AudioUpdate::Ignore, AudioUpdate::Source),
        _ => AudioUpdate::Ignore,
    }
}

fn decode_radio(data: &[u8]) -> Option<AudioSource> {
    let muted = read_bits(data, 0, 7, 1)? != 0;
    let seeking = read_bits(data, 1, 0, 1)? != 0;
    let traffic_announcement = read_bits(data, 1, 4, 1)? != 0;
    let band = RadioBand::from_code(read_bits(data, 1, 5, 3)? as u8);
    let preset_raw = read_bits(data, 2, 0, 4)? as u8;
    let preset = (1..=15).contains(&preset_raw).then_some(preset_raw);
    let freq_raw = read_bits(data, 2, 5, 11)? as u16;

    let (frequency_khz, dab_channel) = if freq_raw == INVALID_RADIO_FREQ {
        (None, None)
    } else {
        match band {
            RadioBand::Fm => (Some(FM_BASE_KHZ + u32::from(freq_raw) * FM_STEP_KHZ), None),
            RadioBand::Am => (Some(u32::from(freq_raw)), None),
            RadioBand::Dab => (None, Some(freq_raw)),
            RadioBand::Unknown(_) => (None, None),
        }
    };

    let station = decode_text(data.get(4..).unwrap_or(&[]), MAX_AUDIO_TEXT_BYTES);
    Some(AudioSource::Radio(RadioInfo {
        band,
        frequency_khz,
        dab_channel,
        preset,
        station,
        seeking,
        traffic_announcement,
        muted,
    }))
}

fn decode_phone(data: &[u8]) -> Option<AudioSource> {
    let call_count = read_bits(data, 1, 4, 2)? as u8;
    let active_call = read_bits(data, 1, 6, 2)? as u8;
    let caller = decode_text(data.get(2..).unwrap_or(&[]), MAX_AUDIO_TEXT_BYTES);
    Some(AudioSource::Phone(PhoneCall { call_count, active_call, caller }))
}

fn decode_media(data: &[u8]) -> Option<AudioSource> {
    let kind = MediaKind::from_code(read_bits(data, 0, 4, 3)? as u8);
    let muted = read_bits(data, 0, 7, 1)? != 0;
    let track_raw = read_bits(data, 2, 0, 16)? as u16;
    let total_raw = read_bits(data, 4, 0, 16)? as u16;
    // Inferred: track 0 is treated as unavailable alongside the 0xffff sentinel.
    let track = (track_raw != INVALID_TRACK && track_raw != 0).then_some(track_raw);
    let total_tracks = (total_raw != INVALID_TRACK && total_raw != 0).then_some(total_raw);
    let title = decode_text(data.get(6..).unwrap_or(&[]), MAX_AUDIO_TEXT_BYTES);
    Some(AudioSource::Media(MediaInfo { kind, track, total_tracks, title, muted }))
}

fn decode_projection(data: &[u8]) -> Option<AudioSource> {
    let tail = data.get(7..)?;
    let kind = ProjectionKind::from_code(read_bits(data, 0, 4, 3)? as u8);
    let muted = read_bits(data, 0, 7, 1)? != 0;
    let title = decode_text(tail, MAX_AUDIO_TEXT_BYTES);
    Some(AudioSource::Projection(ProjectionInfo { kind, title, muted }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_fm_radio_export() {
        // FM 101.7 MHz => raw = (101700 - 50000) / 50 = 1034 = 0x40a.
        let mut frame = vec![0x00, 0x09, 0x24, 0x0a];
        frame.extend_from_slice(b"hr3\0\0");
        let AudioUpdate::Source(AudioSource::Radio(radio)) = decode_export(&frame) else {
            panic!("expected radio source");
        };
        assert_eq!(radio.band, RadioBand::Fm);
        assert_eq!(radio.frequency_khz, Some(101_700));
        assert_eq!(radio.preset, Some(2));
        assert!(radio.traffic_announcement);
        assert!(!radio.muted);
        assert_eq!(radio.station, "hr3");
    }

    #[test]
    fn decodes_fm_am_dab_and_invalid_frequency() {
        let fm = [0x01, 0x01, 0x03, 0xcf];
        let AudioUpdate::Source(AudioSource::Radio(radio)) = decode_export(&fm) else {
            panic!();
        };
        assert_eq!(radio.frequency_khz, Some(98_750));
        assert!(radio.muted);

        let am = [0x00, 0x05, 0x02, 0x1c];
        let AudioUpdate::Source(AudioSource::Radio(radio)) = decode_export(&am) else {
            panic!();
        };
        assert_eq!(radio.band, RadioBand::Am);
        assert_eq!(radio.frequency_khz, Some(540));

        let mut dab = vec![0x00, 0x03, 0x00, 0x0c];
        dab.extend_from_slice(b"DLF");
        let AudioUpdate::Source(AudioSource::Radio(radio)) = decode_export(&dab) else {
            panic!();
        };
        assert_eq!(radio.band, RadioBand::Dab);
        assert_eq!(radio.dab_channel, Some(12));
        assert_eq!(radio.frequency_khz, None);
        assert_eq!(radio.station, "DLF");

        let invalid_freq = [0x00, 0x01, 0x07, 0xff];
        let AudioUpdate::Source(AudioSource::Radio(radio)) = decode_export(&invalid_freq) else {
            panic!();
        };
        assert_eq!(radio.frequency_khz, None);
        assert_eq!(radio.dab_channel, None);
    }

    #[test]
    fn decodes_phone_media_projection_and_clear() {
        let mut phone = vec![0x10, 0b0000_0101];
        phone.extend_from_slice(b"Anna");
        let AudioUpdate::Source(AudioSource::Phone(call)) = decode_export(&phone) else {
            panic!();
        };
        assert_eq!(call.call_count, 1);
        assert_eq!(call.active_call, 1);
        assert_eq!(call.caller, "Anna");

        let mut media = vec![0x26, 0x00, 0x00, 0x04, 0x00, 0x0c];
        media.extend_from_slice(b"Track Four");
        let AudioUpdate::Source(AudioSource::Media(info)) = decode_export(&media) else {
            panic!();
        };
        assert_eq!(info.kind, MediaKind::Usb);
        assert_eq!(info.track, Some(4));
        assert_eq!(info.total_tracks, Some(12));
        assert_eq!(info.title, "Track Four");

        let no_tracks = [0x2a, 0x00, 0x00, 0x00, 0xff, 0xff];
        let AudioUpdate::Source(AudioSource::Media(info)) = decode_export(&no_tracks) else {
            panic!();
        };
        assert_eq!(info.kind, MediaKind::Bluetooth);
        assert_eq!(info.track, None);
        assert_eq!(info.total_tracks, None);

        assert_eq!(decode_export(&[0x30]), AudioUpdate::Clear);

        let mut aa = vec![0x4e, 0, 0, 0, 0, 0, 0];
        aa.extend_from_slice(b"Podcast");
        let AudioUpdate::Source(AudioSource::Projection(proj)) = decode_export(&aa) else {
            panic!();
        };
        assert_eq!(proj.kind, ProjectionKind::AndroidAuto);
        assert_eq!(proj.title, "Podcast");
    }

    #[test]
    fn ignores_truncated_and_unknown_export_frames() {
        assert_eq!(decode_export(&[]), AudioUpdate::Ignore);
        assert_eq!(decode_export(&[0x00, 0x01, 0x02]), AudioUpdate::Ignore);
        assert_eq!(decode_export(&[0x10]), AudioUpdate::Ignore);
        assert_eq!(decode_export(&[0x26, 0, 0, 1, 0]), AudioUpdate::Ignore);
        assert_eq!(decode_export(&[0x40]), AudioUpdate::Ignore);
        assert_eq!(decode_export(&[0x4c, 0, 0, 0, 0, 0]), AudioUpdate::Ignore);
        assert_eq!(decode_export(&[0x50, 0, 0, 0, 0, 0, 0]), AudioUpdate::Ignore);
    }

    #[test]
    fn decodes_live_captured_fm_radio_exports() {
        let fm = |frequency_khz, station: &str, seeking, muted| RadioInfo {
            band: RadioBand::Fm,
            frequency_khz,
            dab_channel: None,
            preset: None,
            station: station.into(),
            seeking,
            traffic_announcement: false,
            muted,
        };
        let cases: [(&[u8], RadioInfo); 6] = [
            (&[0x00, 0x01, 0x02, 0xee, 0x00], fm(Some(87_500), "", false, false)),
            (&[0x00, 0x81, 0x07, 0xff, 0x00], fm(None, "", true, false)),
            (
                &[0x00, 0x01, 0x02, 0xf0, 0x4e, 0x44, 0x52, 0x20, 0x32, 0x00],
                fm(Some(87_600), "NDR 2", false, false),
            ),
            (
                &[0x00, 0x01, 0x02, 0xf6, 0x4e, 0x44, 0x52, 0x20, 0x49, 0x6e, 0x66, 0x6f, 0x00],
                fm(Some(87_900), "NDR Info", false, false),
            ),
            (
                &[0x00, 0x01, 0x02, 0xfa, 0x38, 0x30, 0x39, 0x30, 0x4f, 0x41, 0x48, 0x48, 0x00],
                fm(Some(88_100), "8090OAHH", false, false),
            ),
            (
                &[0x01, 0x01, 0x02, 0xfa, 0x38, 0x30, 0x39, 0x30, 0x4f, 0x41, 0x48, 0x48, 0x00],
                fm(Some(88_100), "8090OAHH", false, true),
            ),
        ];

        for (frame, expected) in cases {
            assert_eq!(decode_export(frame), AudioUpdate::Source(AudioSource::Radio(expected)));
        }
    }
}
