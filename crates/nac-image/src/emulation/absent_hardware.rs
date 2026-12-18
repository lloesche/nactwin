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
//! restart.
//!
//! This table is the one place the emulator masks firmware units for what it lacks: an emulated
//! component that provides a part (a VUC channel served by `nac-vucd`, the LVDS back-channel
//! served by `nac-lvdsd`, the sound cards) takes its services back by removing its [`Part`] from
//! [`ABSENT`].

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

/// What the emulated unit lacks: nothing now, every part the firmware drives is emulated; the
/// table stays the one place for a part the emulator lacks. The HMI's own processes (Qt
/// applications, the audio settings among them) are never listed: they start without these
/// services, as on a unit whose hardware failed.
const ABSENT: [Part; 0] = [];

/// Every unit masked.
#[cfg(test)]
pub(super) fn units() -> impl Iterator<Item = &'static str> {
    ABSENT.iter().flat_map(|part| part.units.iter().copied())
}

/// Masks every unit that drives absent hardware; `rootfs` is the pristine tree, which must hold
/// each unit (masking a unit that no longer exists would go unnoticed).
pub(super) fn overlay(layout: Layout, rootfs: &Path) -> Result<Layout, EmulationError> {
    mask(layout, rootfs, &ABSENT)
}

/// Masks the units of `parts`.
fn mask(mut layout: Layout, rootfs: &Path, parts: &[Part]) -> Result<Layout, EmulationError> {
    for part in parts {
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

    /// A unit the firmware has is masked; one it no longer has is reported, not masked to no
    /// effect.
    #[test]
    fn the_firmwares_units_are_masked_and_missing_ones_reported() {
        let rootfs = std::env::temp_dir().join(format!("nac-absent-{}", std::process::id()));
        let units = rootfs.join("lib/systemd/system");
        std::fs::create_dir_all(&units).unwrap();
        std::fs::write(units.join("radio.service"), "[Unit]\n").unwrap();
        let part = |unit| Part { what: "radio", devices: &["/dev/radio"], units: unit };
        let masked = mask(Layout::new(), &rootfs, &[part(&["radio.service"])]);
        let missing = mask(Layout::new(), &rootfs, &[part(&["tuner.service"])]);
        std::fs::remove_dir_all(&rootfs).unwrap();
        let link = format!("{UNITS}/radio.service");
        assert!(masked.unwrap().iter().any(|(path, ..)| path == std::path::Path::new(&link)));
        assert!(matches!(missing, Err(EmulationError::AbsentUnit { unit: "tuner.service", .. })));
    }

    #[test]
    fn parts_are_named_with_their_devices() {
        let part = Part { what: "sound card", devices: &["/proc/asound/imxesai"], units: &[] };
        assert_eq!(part.to_string(), "sound card (/proc/asound/imxesai)");
    }

    /// The machine has a USB host controller (see `nac-emu`): the USB manager runs. Machines
    /// that had it masked lose the mask through the overlay's record (`crate::manifest`).
    #[test]
    fn the_usb_manager_runs() {
        assert!(units().all(|unit| unit != "usbmgr.service"));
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
