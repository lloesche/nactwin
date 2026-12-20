//! The emulation's changes to the update system (see [`crate::update`]), which `nac-init`
//! applies to its root, a tmpfs filled from the update system seed, at every update boot.
//!
//! The update system is built from the same parts as the production system, so it gets the
//! same name for the emulated board's debug console, the vehicle
//! controller its lifecycle manager talks to, the map image where the machine has one, and the
//! tool channel's shell. Its own services do the rest as on the unit: they partition and format
//! a blank eMMC (`oip-ssw-pers-mmc-part`), mount it and the persistence.
//!
//! In a factory loading start, the factory link is the one difference from the unit the
//! emulator can't avoid. The unit's link to the factory is its USB port in device mode with
//! the Ethernet gadget (`ups-loader.service` loads `g_ether` and switches the i.MX6's OTG port
//! to device mode before it brings `usb0` up), and QEMU has no USB device controller for the
//! emulated board. The host's factory station is reached through a network device instead,
//! which udev names `usb0`, and a drop-in leaves out the two gadget steps of `ups-loader`'s
//! unit; it brings `usb0` up and runs `ups-loader` as on the unit.
//!
//! And it runs the update's steps from the update medium (see [`crate::medium`]): the
//! datastore's tarballs unpacked, the package stage with the update system's opkg on the
//! update's package database, configured as `swl-manager` configures it. `swl-manager` itself
//! drives a whole update from a medium it has validated as a whole, installing the images
//! through the image I/O service and NBA; for the emulated unit the host installs the images,
//! and the update system runs the rest, the update's own steps. When every step has
//! succeeded, the update is complete: the update system says so on the console and restarts,
//! and the host's bootloader starts the production system.

use std::path::Path;

use super::maps::{self, Placement};
use super::{CONSOLE_ALIAS, CONSOLE_UDEV_RULE, EmulationError, SHELL_SERVICE, UNITS, lifecycle};
use crate::boot::{FACTORY_LINK_MAC, UPDATE_MEDIUM_DISK_SERIAL};
use crate::layout::{Attr, Layout};
use crate::medium::{FILES, MOUNT_POINT, PACKAGE_DB, STEPS};
use crate::update::{COMPLETE, FAILED};

/// A machine with the current firmware skips the datastore steps. The update removes its
/// own helper packages, so their absence cannot tell us to replay those steps.
pub const FIRMWARE_INSTALLED: &str = "/etc/nac-firmware-installed";

/// The service running the steps.
const SERVICE: &str = "nac-emu-update.service";
/// The program it runs.
const PROGRAM: &str = "usr/lib/nac-emu/update";
/// The link in opkg's configuration folder to `swl-manager`'s own part of the configuration:
/// opkg reads every file there (`opkg.conf`, `arch.conf` with the unit's architectures, and
/// this one, with the local repository).
const SWL_OPKG_LINK: &str = "etc/opkg/swl_opkg.conf";
/// Where `swl-manager` keeps its part of opkg's configuration.
const SWL_OPKG_CONF: &str = "/run/swl/opkg/swl_opkg.conf";
/// How the update system mounts the eMMC's datastores.
const EMMC_MOUNTS: &str = "mnt-mmc_ovip.mount mnt-mmc_ovip_rw.mount";
/// What `swl-manager` waits for besides: the lifecycle's focussed start, and the security
/// framework's installer, which it also wants.
const FOCUSSED_TARGET: &str = "focussed.target";
const SFI: &str = "ovip-core-ssw-security-sfi.service";
/// The target `swl-manager` starts with.
const SWL_TARGET: &str = "unfocussed.target";
/// The udev rule naming the factory link.
const FACTORY_LINK_RULE: &str = "etc/udev/rules.d/60-nac-emu-factory-link.rules";
/// The factory loader's unit, and the drop-in for the emulated link.
const FACTORY_LOADER: &str = "ups-loader.service";

fn factory_link_rule() -> String {
    format!(
        "\
# nac-emu: the factory link, named as the unit's USB Ethernet gadget
SUBSYSTEM==\"net\", ACTION==\"add\", ATTR{{address}}==\"{FACTORY_LINK_MAC}\", NAME=\"usb0\"
"
    )
}

/// The factory loader's preparation without its gadget steps (loading `g_ether`, switching the
/// OTG port to device mode): only bringing the link up, as its last step does.
const FACTORY_LOADER_DROP_IN: &str = "\
[Service]
ExecStartPre=
ExecStartPre=/sbin/ifconfig usb0 up ${UPS_LOCAL_IP}
";

/// The steps need the persistence's administration (the package stage installs through it),
/// the eMMC's datastores and the map folder. They start where `swl-manager` starts the unit's: once
/// the lifecycle's focussed start is through and the security framework's installer has run on
/// the file store. Order this oneshot before `swl-manager` because its startup opkg query
/// takes the same lock as the package steps, even after it has claimed its D-Bus name.
fn service() -> String {
    format!(
        "\
[Unit]
Description=nac-emu: the firmware update's steps
Requires=pas-daemon.service {EMMC_MOUNTS}
Wants={SFI}
After=pas-daemon.service {EMMC_MOUNTS} {maps} {FOCUSSED_TARGET} {SFI}
Before=swl-manager.service
[Service]
Type=oneshot
ExecStart=/{PROGRAM}
StandardOutput=journal+console
TimeoutSec=0
[Install]
WantedBy={SWL_TARGET}
",
        maps = maps::SERVICE,
    )
}

/// The steps, run as `swl-manager` runs them. A folder is deleted where `lstat` finds one, and a
/// part of it that can't be deleted fails the step; a path that is no folder, or that can't be
/// looked at, is left with a note (such as the file store behind its automount when the store
/// doesn't mount: systemd answers the lookup with `ENODEV` or `EHOSTDOWN`). A file's deletion
/// never fails the step: `swl-manager` notes what it couldn't remove and goes on. A tarball is
/// unpacked into its folder; a local repository is `swl-manager`'s part of opkg's configuration,
/// `src/gz local` with the repository's folder, refreshed with `update`; packages are installed
/// from it by name, on the package database `--opkglibdir` names. A package already installed
/// completely in its version is left alone, so an update cut short goes on where it stopped;
/// `configure` first finishes a package it left unpacked or half-configured. Postinst scripts run
/// in a scratch folder, where a script looking around its working folder finds nothing of the
/// unit's.
fn program() -> String {
    let image = maps::UPDATE_SYSTEM_IMAGE;
    let datastore = crate::emmc::DATASTORE;
    let device = crate::maps::DEVICE_NAME;
    let package = crate::maps::MARKER_PACKAGE;
    let version = crate::maps::MARKER_VERSION;
    format!(
        r#"#!/bin/sh
# nac-emu: the firmware update's steps for the update system, as swl-manager runs them.
medium={MOUNT_POINT}
conf={SWL_OPKG_CONF}
opkg() {{ opkg-cl --opkglibdir={PACKAGE_DB} "$@" </dev/null; }}
installed() {{
    opkg status "$1" | awk -v version="$2" '
        $1 == "Version:" && $2 == version {{ found = 1 }}
        $1 == "Status:" && $2 == "install" && $3 !~ /reinstreq/ && $4 == "installed" {{ ok = 1 }}
        END {{ exit !(found && ok) }}'
}}
fail() {{ echo "{FAILED}$*"; exit 1; }}
mkdir -p "$medium" {PACKAGE_DB} "${{conf%/*}}" /tmp/nac-emu-update || fail "preparing its folders"
grep -q " $medium " /proc/mounts ||
    mount -t ext4 -o ro /dev/disk/by-id/virtio-{UPDATE_MEDIUM_DISK_SERIAL} "$medium" ||
    fail "mounting the update medium"
cd /tmp/nac-emu-update || fail "entering its scratch folder"
: > "$conf"
opkg configure || fail "finishing what an earlier run left half-installed"
steps="$medium/{STEPS}"
[ ! -f {FIRMWARE_INSTALLED} ] || steps=/dev/null
while read -r step a b c d; do
    case $step in
    delete-folder)
        if [ -d "$a" ] && [ ! -L "$a" ]; then
            rm -rf "$a"
        else
            echo "$a: no folder to delete"
        fi ;;
    delete-file)
        {{ rm -f "$a" || rmdir "$a"; }} 2>/dev/null || echo "$a: not deleted" ;;
    unpack)
        echo "unpacking $b into $a" && tar -xzf "$medium/{FILES}/$b" -C "$a" ;;
    repository)
        echo "src/gz local file://$medium/$a" > "$conf" && opkg update ;;
    install)
        if installed "$b" "$c"; then
            echo "$b $c: installed"
        else
            echo "installing $b $c" && opkg install "$b"
        fi ;;
    drop-repository)
        : > "$conf" ;;
    remove)
        opkg remove "$a" ;;
    *)
        false ;;
    esac || fail "$step $a $b"
done < "$steps" || fail "reading firmware steps"

update_maps() {{
    name=
    if [ -b /dev/{device} ]; then
        read -r name version extra < {image}/{version} &&
            [ -n "$version" ] && [ -z "$extra" ] && [ -s {image}/{package} ] ||
            fail "reading the map package"
        case "$name" in map-?*) ;; *) fail "invalid map package name" ;; esac
        installed "$name" "$version" && return 0
    fi
    # The update root lacks the production system's link to the eMMC.
    [ -d /media/datastore ] || ln -s {datastore}/media/datastore /media/datastore ||
        fail "linking the datastore"
    previous=$(opkg list-installed 'map-*') || fail "listing installed maps"
    if [ -n "$previous" ]; then
        opkg remove 'map-*' || fail "removing the previous map"
        remaining=$(opkg list-installed 'map-*') || fail "checking installed maps"
        [ -z "$remaining" ] || fail "the previous map is still installed"
    fi
    if [ -n "$name" ]; then
        opkg install {image}/{package} && installed "$name" "$version" ||
            fail "installing $name $version"
    fi
}}
update_maps
# ApplicationInstaller would reuse the inventory from before the update, even after
# a retry where opkg already finished. Let it rebuild both files on the next boot.
rm -f /var/packages.lst /var/systeminfo.ini || fail "clearing the software inventory cache"
sync
echo "{COMPLETE}"
exec systemctl reboot
"#
    )
}

/// The update system's emulation overlay, for its root at `root`.
pub fn overlay(root: &Path) -> Result<Layout, EmulationError> {
    if root.join(SWL_OPKG_LINK).symlink_metadata().is_err() {
        return Err(EmulationError::Unexpected {
            path: SWL_OPKG_LINK,
            problem: "missing: the package stage's local repositories are configured through it",
        });
    }
    let file = Attr::root(0o644);
    let unit = Path::new(UNITS).join(SERVICE);
    let wants = Path::new(UNITS).join(format!("{SWL_TARGET}.wants")).join(SERVICE);
    let shell = format!("{UNITS}/nac-emu-shell.service");
    let layout = Layout::new()
        .file(CONSOLE_UDEV_RULE, CONSOLE_ALIAS, file.clone())
        .file(&shell, SHELL_SERVICE, file.clone())
        .symlink(
            format!("{UNITS}/local-fs.target.wants/nac-emu-shell.service"),
            format!("/{shell}"),
        )
        .file(&unit, service(), file.clone())
        .symlink(wants, Path::new("/").join(&unit))
        .file(PROGRAM, program(), Attr::root(0o755))
        .file(FACTORY_LINK_RULE, factory_link_rule(), file.clone())
        .file(
            format!("{UNITS}/{FACTORY_LOADER}.d/nac-emu.conf"),
            FACTORY_LOADER_DROP_IN,
            file.clone(),
        )
        .file("etc/nac-emu", "nac-emu\n", file);
    Ok(maps::overlay(lifecycle::overlay(layout), Placement::UpdateSystem))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steps_start_where_swl_manager_starts_the_units() {
        let service = service();
        let needs = "pas-daemon.service mnt-mmc_ovip.mount mnt-mmc_ovip_rw.mount";
        assert!(service.contains(&format!("Requires={needs}\n")), "{service}");
        let sfi = "ovip-core-ssw-security-sfi.service";
        assert!(service.contains(&format!("Wants={sfi}\n")));
        let after = format!("After={needs} nac-emu-maps.service focussed.target {sfi}\n");
        assert!(service.contains(&after));
        assert!(service.contains("Before=swl-manager.service\n"));
        assert!(service.contains("Type=oneshot\n"));
        assert!(service.contains("WantedBy=unfocussed.target\n"));
    }

    #[test]
    fn a_map_change_skips_firmware_steps_but_runs_opkg_before_completion() {
        let program = program();
        let mut lines = program.lines().map(str::trim);
        for step in [
            r#"[ ! -f /etc/nac-firmware-installed ] || steps=/dev/null"#,
            r#"done < "$steps""#,
            "update_maps() {",
            r#"[ -n "$version" ]"#,
            r#"fail "reading the map package""#,
            r#"installed "$name" "$version" && return 0"#,
            "opkg remove 'map-*' || fail",
            r#"[ -z "$remaining" ] || fail"#,
            "opkg install /mnt/nac-emu-maps/.map.ipk && installed",
            "update_maps",
            "rm -f /var/packages.lst /var/systeminfo.ini || fail",
            "sync",
            &format!("echo \"{COMPLETE}\""),
        ] {
            assert!(lines.any(|line| line.starts_with(step)), "missing or out of order: {step}");
        }
    }

    #[test]
    fn the_program_runs_the_mediums_steps_on_the_updates_database() {
        let program = program();
        assert!(program.contains("--opkglibdir=/Data/mnt-wt/opkg"), "{program}");
        assert!(program.contains("/dev/disk/by-id/virtio-nac-medium \"$medium\""));
        assert!(program.contains(r#"tar -xzf "$medium/files/$b" -C "$a""#));
        assert!(program.contains(r#"steps="$medium/steps""#));
        assert!(program.contains("opkg configure || fail "));
        // Only a folder lstat finds is deleted, and only it can fail; a file's deletion can't.
        assert!(program.contains(r#"if [ -d "$a" ] && [ ! -L "$a" ]; then"#));
        assert!(program.contains(r#"2>/dev/null || echo "$a: not deleted" ;;"#));
        assert!(program.contains(r#"fail() { echo "nac-emu: the update failed: $*"; exit 1; }"#));
        assert!(
            program.ends_with("echo \"nac-emu: the update is complete\"\nexec systemctl reboot\n")
        );
    }

    #[test]
    fn the_factory_link_is_usb0_brought_up_without_the_gadget() {
        assert!(factory_link_rule().contains(r#"ATTR{address}=="52:54:00:fa:c7:04", NAME="usb0""#));
        assert_eq!(FACTORY_LOADER_DROP_IN.matches("ExecStartPre=").count(), 2);
        assert!(
            FACTORY_LOADER_DROP_IN
                .ends_with("ExecStartPre=/sbin/ifconfig usb0 up ${UPS_LOCAL_IP}\n")
        );
    }

    #[test]
    fn needs_the_link_to_swl_managers_opkg_configuration() {
        let dir = std::env::temp_dir().join(format!("nac-update-system-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("etc/opkg")).unwrap();
        assert!(overlay(&dir).is_err());
        std::fs::write(dir.join(SWL_OPKG_LINK), "").unwrap();
        let layout = overlay(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let paths: Vec<_> = layout.iter().map(|(path, ..)| path.to_path_buf()).collect();
        assert!(paths.contains(&Path::new(UNITS).join(SERVICE)));
        assert!(paths.contains(&Path::new(UNITS).join("nac-emu-maps.service")));
        assert!(paths.contains(&Path::new(UNITS).join("nac-emu-vuc.service")));
    }
}
