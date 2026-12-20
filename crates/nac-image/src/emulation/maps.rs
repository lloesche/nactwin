//! The map image, which the emulated unit has where the host gives it one (see
//! [`crate::maps`]).
//!
//! A service mounts it over the datastore's navigation folder once the firmware has mounted
//! the eMMC, and before anything links or reads it (in the production system, the
//! navigation's units start after `media-datastore.service`; the update system links the map
//! in its package stage). Without a map image the service is skipped by its condition and the
//! navigation finds the datastore's own folder, empty as on a unit without maps.
//!
//! A service rather than a mount unit: a mount unit of a device that is missing would wait for
//! it (90 s), and everything ordered after it with it. `nac-init` names the image's disk before
//! the firmware starts, so the condition holds from the first moment; the udev rule keeps the
//! name.

use std::path::Path;

use super::UNITS;
use crate::boot::MAPS_DISK_SERIAL;
use crate::layout::{Attr, Layout};
use crate::maps;

/// The service mounting the image.
pub(super) const SERVICE: &str = "nac-emu-maps.service";

/// The udev rule naming the image's disk.
const UDEV_RULE: &str = "etc/udev/rules.d/60-nac-emu-maps.rules";

fn udev_rule() -> String {
    format!(
        "\
# nac-emu: the map image, mounted over the datastore's navigation folder
SUBSYSTEM==\"block\", ENV{{DEVTYPE}}==\"disk\", ATTRS{{serial}}==\"{MAPS_DISK_SERIAL}\", \
SYMLINK+=\"{}\"
",
        maps::DEVICE_NAME
    )
}

/// Where a system gets the map image, and when.
#[derive(Debug, Clone, Copy)]
pub(super) enum Placement {
    /// The production system: the image is the navigation folder, mounted once the eMMC is
    /// (`emmc-mount.service`) and before the navigation's units, which start after
    /// `media-datastore.service`.
    Production,
    /// The update system: the image's map folder bound over the datastore's, once the update
    /// system has mounted the eMMC; the navigation folder itself stays the datastore's, which
    /// the update writes into.
    UpdateSystem,
}

/// Where the update system mounts the whole image.
pub(super) const UPDATE_SYSTEM_IMAGE: &str = "/mnt/nac-emu-maps";

/// The service mounting the image.
fn service(placement: Placement) -> String {
    let (device, nav) = (maps::DEVICE_NAME, maps::mount_point());
    let mount = |target: &str| {
        format!("ExecStart=/bin/mount -t ext4 -o ro,noatime,nodiratime /dev/{device} {target}\n")
    };
    let (order, exec) = match placement {
        Placement::Production => (
            "Requires=emmc-mount.service\nAfter=emmc-mount.service\nBefore=media-datastore.service\n",
            mount(&nav),
        ),
        Placement::UpdateSystem => (
            "Requires=mnt-mmc_ovip.mount\nAfter=mnt-mmc_ovip.mount\n",
            format!(
                "ExecStart=/bin/mkdir -p {UPDATE_SYSTEM_IMAGE} {nav}/{map}\n{}\
                 ExecStart=/bin/mount --bind {UPDATE_SYSTEM_IMAGE}/{map} {nav}/{map}\n",
                mount(UPDATE_SYSTEM_IMAGE),
                map = maps::MAP_DIR,
            ),
        ),
    };
    format!(
        "\
[Unit]
Description=nac-emu map data: the navigation folder with the map update installed
DefaultDependencies=no
ConditionPathExists=/dev/{device}
{order}[Service]
Type=oneshot
RemainAfterExit=yes
{exec}[Install]
WantedBy=local-fs.target
"
    )
}

/// The map image's part of an overlay: the service, enabled, and the udev rule.
pub(super) fn overlay(layout: Layout, placement: Placement) -> Layout {
    let unit = Path::new(UNITS).join(SERVICE);
    let wants = Path::new(UNITS).join("local-fs.target.wants").join(SERVICE);
    let enabled = Path::new("/").join(&unit);
    let layout = layout.file(&unit, service(placement), Attr::root(0o644)).symlink(wants, enabled);
    layout.file(UDEV_RULE, udev_rule(), Attr::root(0o644))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_is_mounted_where_it_is_and_only_then() {
        let service = service(Placement::Production);
        assert!(service.contains("ConditionPathExists=/dev/nac-maps\n"), "{service}");
        assert!(service.contains("After=emmc-mount.service\n"), "{service}");
        assert!(service.contains("/dev/nac-maps /mnt/mmc_ovip/media/datastore/nav\n"), "{service}");
        assert!(service.contains("Before=media-datastore.service\n"));
        assert!(udev_rule().contains(r#"ATTRS{serial}=="nac-maps", SYMLINK+="nac-maps""#));
    }

    #[test]
    fn the_update_system_gets_the_map_folder_beside_the_datastores_own() {
        let service = service(Placement::UpdateSystem);
        assert!(service.contains("After=mnt-mmc_ovip.mount\n"), "{service}");
        assert!(service.contains("/dev/nac-maps /mnt/nac-emu-maps\n"), "{service}");
        assert!(
            service
                .contains("--bind /mnt/nac-emu-maps/map /mnt/mmc_ovip/media/datastore/nav/map\n")
        );
    }
}
