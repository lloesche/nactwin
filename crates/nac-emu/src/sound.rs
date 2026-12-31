//! The unit's sound output: virtio sound devices, played by QEMU's audio system.
//!
//! The guest's sound card driver (`nac-audio.patch` in `emu/kernel`) presents the unit's ALSA
//! cards and hands what the firmware plays on them to these devices, one device stream per
//! playback interface of the unit (see `docs/sound.md`). QEMU completes the transfers as it plays
//! them, so the devices clock the guest's streams like the unit's audio DMA, whether the sound
//! reaches the host's speakers or not; and it mixes the streams, as the unit's DSP does.

use std::fmt;

use crate::os;

/// Where the unit's sound goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sound {
    /// Nowhere: played at its real pace and dropped.
    #[default]
    Silent,
    /// To the host's default output device.
    Host,
}

/// QEMU's audio driver that plays the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioDriver {
    /// Plays at the real pace into nothing.
    None,
    /// Windows' DirectSound.
    DirectSound,
    /// PulseAudio (on Linux).
    PulseAudio,
    /// macOS' Core Audio.
    CoreAudio,
}

impl AudioDriver {
    /// The driver's name on QEMU's command line.
    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DirectSound => "dsound",
            Self::PulseAudio => "pa",
            Self::CoreAudio => "coreaudio",
        }
    }
}

impl AudioDriver {
    /// Whether QEMU's log says that the driver failed to start: QEMU ends when an `-audiodev`
    /// it was given fails, e.g. DirectSound on a PC without an output device.
    pub(crate) fn failed_in(self, qemu_log: &str) -> bool {
        let markers: &[&str] = match self {
            Self::None => &[],
            Self::DirectSound => &["DirectSound", "Could not initialize COM"],
            Self::PulseAudio => &["PulseAudio", "pa_context"],
            Self::CoreAudio => &["coreaudio", "Core Audio"],
        };
        markers.iter().any(|marker| qemu_log.contains(marker))
    }
}

impl fmt::Display for AudioDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The primary virtio sound device's streams. QEMU makes the first half of them, rounded up,
/// playback streams and the rest capture streams, and caps a single device at 10 streams (at most
/// 5 playback). The primary device carries playback streams 0 to 4 (`imxesai`, `soundbluetooth`,
/// `soundtexttospee`, `soundsoundgener`) and capture stream 5 for the microphone
/// (`hw:soundsoundgener,1` capture, opened only while enabled and actively recorded by the guest).
pub const SOUND_STREAMS: u32 = 9;

/// The secondary virtio sound device's streams: 1 playback stream (`hw:imxspdif,0`, CarPlay
/// alternate audio, stream 5 in the Dirana3 gain table). A second device sharing the same
/// audiodev avoids QEMU's 10-stream per-device limit and gives S/PDIF its own virtqueue.
pub const EXTRA_SOUND_STREAMS: u32 = 1;

/// QEMU's id of the machine's audio backend.
const AUDIODEV_ID: &str = "nac-sound";

impl Sound {
    /// The audio driver for this choice: none for silence, else the platform's own sound system.
    pub fn audio_driver(self) -> AudioDriver {
        match self {
            Self::Silent => AudioDriver::None,
            Self::Host => os::NATIVE_AUDIO_DRIVER,
        }
    }
}

/// The QEMU arguments adding the sound devices, played through `driver`.
pub(crate) fn qemu_args(driver: AudioDriver) -> [String; 6] {
    [
        "-audiodev".into(),
        format!("{driver},id={AUDIODEV_ID}"),
        "-device".into(),
        format!("virtio-sound-pci,audiodev={AUDIODEV_ID},streams={SOUND_STREAMS}"),
        "-device".into(),
        format!("virtio-sound-pci,audiodev={AUDIODEV_ID},streams={EXTRA_SOUND_STREAMS}"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_needs_no_sound_system() {
        assert_eq!(Sound::Silent.audio_driver(), AudioDriver::None);
        assert_eq!(Sound::Host.audio_driver(), os::NATIVE_AUDIO_DRIVER);
    }

    #[test]
    fn the_device_has_six_playback_streams_and_matches_driver_and_dsp() {
        // QEMU caps each virtio-sound-pci at 10 streams; stream i plays if i < ceil(streams / 2).
        const { assert!(SOUND_STREAMS <= 10 && EXTRA_SOUND_STREAMS <= 10) };
        let primary_playback = SOUND_STREAMS / 2 + SOUND_STREAMS % 2;
        let extra_playback = EXTRA_SOUND_STREAMS / 2 + EXTRA_SOUND_STREAMS % 2;
        let total_playback = primary_playback + extra_playback;
        assert_eq!(primary_playback, 5);
        assert_eq!(extra_playback, 1);
        assert_eq!(total_playback, 6);
        assert_eq!(total_playback as usize, nac_dirana::dsp::STREAMS.len());
        let args = qemu_args(AudioDriver::None);
        assert_eq!(args[1], "none,id=nac-sound");
        assert_eq!(args[3], "virtio-sound-pci,audiodev=nac-sound,streams=9");
        assert_eq!(args[5], "virtio-sound-pci,audiodev=nac-sound,streams=1");

        // Verify the guest kernel driver patch agrees on playback, extra, mic, and total counts.
        let patch = include_str!("../../../emu/kernel/nac-audio.patch");
        let define = |name: &str| -> u32 {
            patch
                .lines()
                .find_map(|line| {
                    let rest = line.strip_prefix("+")?.trim().strip_prefix("#define")?;
                    let mut parts = rest.split_whitespace();
                    (parts.next()? == name).then(|| parts.next()?.parse().ok())?
                })
                .unwrap_or_else(|| panic!("missing #define {name} in emu/kernel/nac-audio.patch"))
        };
        assert_eq!(define("NAC_HOST_PLAYBACK_STREAMS"), primary_playback);
        assert_eq!(define("NAC_EXTRA_PLAYBACK_STREAMS"), extra_playback);
        assert_eq!(define("NAC_HOST_MIC_STREAM"), primary_playback);
        assert_eq!(define("NAC_HOST_STREAMS"), primary_playback + 1);
        assert!(define("NAC_HOST_MIC_STREAM") < SOUND_STREAMS);
    }

    #[test]
    fn a_failed_driver_is_told_by_qemus_log() {
        let log =
            "qemu-system-x86_64: Could not initialize DirectSound: No sound driver available\n";
        assert!(AudioDriver::DirectSound.failed_in(log));
        assert!(!AudioDriver::PulseAudio.failed_in(log));
        assert!(!AudioDriver::None.failed_in(log));
    }
}
