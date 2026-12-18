//! The unit's sound output: a virtio sound device, played by QEMU's audio system.
//!
//! The guest's sound card driver (`nac-audio.patch` in `emu/kernel`) presents the unit's ALSA
//! cards and hands what the firmware plays on them to this device, one device stream per
//! playback interface of the unit (see `docs/sound.md`). QEMU completes the transfers as it plays
//! them, so the device clocks the guest's streams like the unit's audio DMA, whether the sound
//! reaches the host's speakers or not; and it mixes the streams, as the unit's DSP does.

use std::fmt;

use crate::QemuBackend;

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
    /// PulseAudio (on Linux, and in WSL through WSLg's server).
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

/// The device's streams. QEMU makes the first half of them, rounded up, playback streams and
/// the rest capture streams; the guest driver plays the unit's five playback interfaces on
/// streams 0 to 4 and never opens a capture stream (nothing of the host is recorded).
pub const SOUND_STREAMS: u32 = 9;

/// QEMU's id of the machine's audio backend.
const AUDIODEV_ID: &str = "nac-sound";

impl Sound {
    /// The audio driver for this choice where QEMU runs as `backend`: none for silence, else the
    /// platform's own sound system.
    pub fn audio_driver(self, backend: &QemuBackend) -> AudioDriver {
        match (self, backend) {
            (Self::Silent, _) => AudioDriver::None,
            (Self::Host, QemuBackend::Wsl { .. }) => AudioDriver::PulseAudio,
            (Self::Host, QemuBackend::Native { .. }) if cfg!(windows) => AudioDriver::DirectSound,
            (Self::Host, QemuBackend::Native { .. }) if cfg!(target_os = "macos") => {
                AudioDriver::CoreAudio
            }
            (Self::Host, QemuBackend::Native { .. }) => AudioDriver::PulseAudio,
        }
    }
}

/// The QEMU arguments adding the sound device, played through `driver`.
pub(crate) fn qemu_args(driver: AudioDriver) -> [String; 4] {
    [
        "-audiodev".into(),
        format!("{driver},id={AUDIODEV_ID}"),
        "-device".into(),
        format!("virtio-sound-pci,audiodev={AUDIODEV_ID},streams={SOUND_STREAMS}"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_needs_no_sound_system() {
        let native = QemuBackend::Native { qemu_path: "qemu".into() };
        let wsl = QemuBackend::Wsl { distro: "Fedora".into() };
        assert_eq!(Sound::Silent.audio_driver(&native), AudioDriver::None);
        assert_eq!(Sound::Silent.audio_driver(&wsl), AudioDriver::None);
        assert_eq!(Sound::Host.audio_driver(&wsl), AudioDriver::PulseAudio);
        let expected = if cfg!(windows) {
            AudioDriver::DirectSound
        } else if cfg!(target_os = "macos") {
            AudioDriver::CoreAudio
        } else {
            AudioDriver::PulseAudio
        };
        assert_eq!(Sound::Host.audio_driver(&native), expected);
    }

    #[test]
    fn the_device_has_five_playback_streams() {
        // QEMU: stream i plays if i < streams / 2 + streams % 2.
        assert_eq!(SOUND_STREAMS / 2 + SOUND_STREAMS % 2, 5);
        let args = qemu_args(AudioDriver::None);
        assert_eq!(args[1], "none,id=nac-sound");
        assert_eq!(args[3], "virtio-sound-pci,audiodev=nac-sound,streams=9");
    }

    #[test]
    fn a_failed_driver_is_told_by_qemus_log() {
        let log = "qemu-system-arm: Could not initialize DirectSound: No sound driver available\n";
        assert!(AudioDriver::DirectSound.failed_in(log));
        assert!(!AudioDriver::PulseAudio.failed_in(log));
        assert!(!AudioDriver::None.failed_in(log));
    }
}
