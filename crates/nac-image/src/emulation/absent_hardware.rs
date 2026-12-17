//! Hardware the emulated unit doesn't have, presented as absent: the services that drive it are
//! masked, so they don't start, instead of failing and being restarted in a loop.
//!
//! A service that finds its hardware missing fails, its `OnFailure=` recovery restarts it a few
//! times, `Restart=` restarts it again, and every abort runs the firmware's crash handler
//! (`exceptionh.sh`: a compressed core dump plus a report of the whole system). In the emulator
//! that state is permanent, and the churn saturates the emulated CPU: the HMI is starved and the
//! root shell stops answering. The firmware's crash handler stays as it is.
//!
//! Masking rather than a `ConditionPathExists=` on the hardware's device: most of these services
//! are started on demand by D-Bus. Activating a masked unit fails at once, and the caller gets
//! an error; a unit skipped by its condition counts as started, and every caller waits for the
//! bus's activation timeout (25 s) instead, long enough for an HMI process's watchdog to fire.
//! A masked unit that others require fails their start (`Dependency failed`), once, without a
//! restart: only users of the sound card do (sound generation, phone projection).
//!
//! This table is the one place the emulator masks firmware units for what it lacks: an emulated
//! component that provides a part (a VUC channel served by `nac-vucd`, a sound card) takes its
//! services back by removing its [`Part`] from [`ABSENT`].

use std::fmt;
use std::path::Path;

use super::{EmulationError, UNITS};
use crate::layout::Layout;

/// A part of the unit the emulator lacks.
struct Part {
    /// What the part is.
    what: &'static str,
    /// What the unit has where the part is present: its devices, or the kernel's files for it.
    devices: &'static [&'static str],
    /// The units that drive the part, masked.
    units: &'static [&'static str],
}

/// The part as messages name it: what it is, and how the unit shows it.
impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.what, self.devices.join(", "))
    }
}

/// What the emulated unit lacks. The HMI's own processes (Qt applications, the audio settings
/// among them) are not listed: they start without these services, as on a unit whose hardware
/// failed.
const ABSENT: [Part; 11] = [
    // The firmware's EFS is an eCryptfs mount whose key is sealed by the CAAM: the emulator
    // has no EFS, and `public/efs` on the persistence volume is a plain directory instead (see
    // [`crate::Partition::PERSIST`]).
    Part {
        what: "i.MX CAAM (the EFS key's sealing)",
        devices: &["/sys/module/caam_blob"],
        units: &[
            r"Data-mnt\x2dwt-public-efs.mount",
            r"Data-mnt\x2dwt-public-efs.service",
            "keyprovider.service",
        ],
    },
    // The i.MX ESAI carries audio to the DSP and amplifier: PulseAudio's sink is `hw:imxesai`,
    // and the AudioManager routes through PulseAudio and the DSP.
    Part {
        what: "sound card",
        devices: &["/proc/asound/imxesai"],
        units: &["pulseaudio.service", "media-audiomanager.service"],
    },
    // Audio keys and amplifier control; the emulated VUC doesn't serve these channels yet, nor
    // the ones below.
    Part {
        what: "VUC audio channels",
        devices: &["/dev/vuc_aud", "/dev/vuc_key2"],
        units: &["ovip-core-audio-system-adapter.service"],
    },
    Part {
        what: "VUC diagnosis channel",
        devices: &["/dev/vuc_dia"],
        units: &["ovip-core-ssw-diagnosis.service"],
    },
    Part {
        what: "VUC software loading channel",
        devices: &["/dev/vuc_swl"],
        units: &["ovip-core-ssw-swloading.service"],
    },
    // CAN trace and transport.
    Part {
        what: "VUC error memory channels",
        devices: &["/dev/vuc_canspy", "/dev/vuc_tra"],
        units: &["ovip-core-ssw-semdaemon.service"],
    },
    // On SPI, with a pipe to the audio DSP.
    Part {
        what: "AM/FM radio front end",
        devices: &["/dev/spidev2.1"],
        units: &["brs-amfmcore.service"],
    },
    // A CSR chip, on the unit's second UART.
    Part {
        what: "Bluetooth and Wi-Fi chip",
        devices: &["/dev/ttymxc1"],
        units: &["csr_powerup.service", "bluetooth.service", "wifi.service"],
    },
    // The display manager drives it (backlight and display state), its tracer reads it.
    Part {
        what: "LVDS back-channel",
        devices: &["/dev/lvds_ts"],
        units: &["ovip-core-ssw-display-manager.service", "ovip-core-ssw-lvds-tracer.service"],
    },
    // The NAND's raw partition 0 (`/dev/mtd0` on the unit), outside UBI. The firmware's block
    // manager for it (NBA) reads the partition's volumes from the device tree and keeps its
    // blocks' states in out-of-band data; the emulated NAND (block2mtd) has neither. Its images
    // hold the persistence's emergency data: the VLow container keeps it there through the
    // low-voltage detector (`/dev/vlow`, which the emulator has: the kernel's nac-vlow driver),
    // and stops its start without NBA, its recovery restarting it.
    Part {
        what: "NAND raw partition (NBA)",
        devices: &["/proc/device-tree/soc/gpmi-nand@00112000/partition@0"],
        units: &[
            "ssw-persistence-nba.service",
            "vlow-container-svc-daemon.service",
            "vlow-check-flush-issues.service",
        ],
    },
    // Without a root hub the USB manager fails and restarts every second.
    Part { what: "USB host controller", devices: &["/dev/bus/usb"], units: &["usbmgr.service"] },
];

/// Every unit masked.
#[cfg(test)]
pub(super) fn units() -> impl Iterator<Item = &'static str> {
    ABSENT.iter().flat_map(|part| part.units.iter().copied())
}

/// Masks every unit that drives absent hardware; `rootfs` is the pristine tree, which must hold
/// each unit (masking a unit that no longer exists would go unnoticed).
pub(super) fn overlay(mut layout: Layout, rootfs: &Path) -> Result<Layout, EmulationError> {
    for part in &ABSENT {
        for &unit in part.units {
            let provided = ["etc/systemd/system", "lib/systemd/system"]
                .iter()
                .any(|dir| rootfs.join(dir).join(unit).is_file());
            if !provided {
                return Err(EmulationError::AbsentUnit { part: part.to_string(), unit });
            }
            layout = layout.symlink(format!("{UNITS}/{unit}"), "/dev/null");
        }
    }
    Ok(layout)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn each_unit_is_listed_once_under_a_described_part() {
        let mut seen = HashSet::new();
        for part in &ABSENT {
            assert!(!part.devices.is_empty() && !part.units.is_empty(), "{part}");
            assert!(part.devices.iter().all(|device| device.starts_with('/')), "{part}");
            for unit in part.units {
                assert!(seen.insert(unit), "{unit} listed twice");
                let kind = unit.rsplit_once('.').map(|(_, kind)| kind);
                assert!(matches!(kind, Some("service" | "mount" | "automount")), "{unit}");
            }
        }
    }

    #[test]
    fn parts_are_named_with_their_devices() {
        assert_eq!(ABSENT[1].to_string(), "sound card (/proc/asound/imxesai)");
        assert_eq!(
            ABSENT[5].to_string(),
            "VUC error memory channels (/dev/vuc_canspy, /dev/vuc_tra)"
        );
    }

    /// Guards against future additions: a service that looks like hardware support but is one
    /// of the HMI's processes must keep running, or the HMI loses its screens.
    #[test]
    fn hmi_processes_are_never_masked() {
        const HMI: [&str; 6] = [
            "ovip-sys-hmi-uifwkmasterprocess.service",
            "ovip-sys-hmi-uifwkappprocess.service",
            "ovip-sys-hmi-systemapp.service",
            "ovip-sys-hmi-uifwksurfacemanager.service",
            "ovip-sys-audio-app.service",
            "ovip-core-ssw-application-framework.service",
        ];
        assert!(units().all(|unit| !HMI.contains(&unit)));
    }
}
