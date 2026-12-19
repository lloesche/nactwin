//! One production boot for a changed vehicle calibration. Persistence administration
//! locks out all its clients during installation. Keep the normal startup behind that work.

use std::fs;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::UNITS;
use crate::Partition;
use crate::layout::{Attr, Layout};

/// The host supplies the public resource archive as a guest payload.
pub const LANGUAGE_ARCHIVE: &str = "/usr/lib/nac-emu/language.tar.gz";

pub(super) const INSTALLER: &str = "nac-emu-language.service";
pub(super) const STARTER: &str = "nac-emu-focussed.service";
pub(super) const PROGRAM: &str = "usr/lib/nac-emu/language";

const MARKER: &str = "nac-emu-language.sha256";

/// Check the host payload while the persistence volume is mounted in the initramfs.
/// An unchanged archive leaves the firmware's startup graph entirely alone.
pub fn language_pending(payload: &Path, persist: &Path) -> io::Result<bool> {
    let archive = payload.join(LANGUAGE_ARCHIVE.trim_start_matches('/'));
    let bytes = match fs::read(archive) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    let marker = persist.join(MARKER);
    let metadata = match fs::symlink_metadata(&marker) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(err) => return Err(err),
    };
    // Never open a device, pipe or symlink from a writable volume in PID 1.
    if !metadata.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid language marker"));
    }
    let expected = format!("{:x}\n", Sha256::digest(bytes));
    Ok(metadata.len() != expected.len() as u64 || fs::read(marker)? != expected.as_bytes())
}

// The firmware normally boots focussed.target. sysinit brings up udev for the state
// manager's devices. basic.target would also start the clock restoration client.
fn calibration() -> String {
    format!(
        "\
[Unit]
Description=Prepare the car's display languages and cluster
DefaultDependencies=no
Wants=sysinit.target dbus.service node-state-manager.service
Wants=dlt.socket ssw-persistence-cache.service
Wants={STARTER}
"
    )
}

// Even before the normal startup D-Bus can activate the health monitor on demand.
// It must be able to register its persistence client on the first attempt.
fn installer() -> String {
    format!(
        "\
[Unit]
Description=Install the car's language and cluster calibration
DefaultDependencies=no
Wants=pas-daemon.service
After=pas-daemon.service node-state-manager.service
Before=node-health-monitor.service

[Service]
Type=oneshot
TimeoutStartSec=180
ExecStart=/{PROGRAM}
RemainAfterExit=yes
"
    )
}

// A failed or timed-out installation must still let the firmware boot.
fn starter() -> String {
    format!(
        "\
[Unit]
Description=Start the firmware after language calibration
DefaultDependencies=no
Wants={INSTALLER}
After={INSTALLER}

[Service]
Type=oneshot
ExecStart=/usr/bin/systemctl --no-block start focussed.target
"
    )
}

fn install() -> String {
    format!(
        r#"#!/bin/sh
set -e
archive={LANGUAGE_ARCHIVE}
marker={persist}/{MARKER}
# The service can own its bus name before its client semaphore exists.
# Give it half a minute, leaving the longer service timeout for the install.
remaining=30
until [ -e /dev/shm/sem.PersadminAccessLibSync ]; do
    [ "$remaining" -gt 0 ] && systemctl is-active --quiet pas-daemon.service || exit 1
    sleep 1
    remaining=$((remaining - 1))
done
persadmin_tool -c install -p "$archive"
stamp=$(mktemp "$marker.XXXXXX")
trap 'rm -f "$stamp"' EXIT
digest=$(sha256sum < "$archive")
printf '%s\n' "${{digest%% *}}" > "$stamp"
mv "$stamp" "$marker"
"#,
        persist = Partition::PERSIST.mount_point,
    )
}

/// Replacing default.target only in this overlay lets the next boot retract the
/// replacement and expose the firmware's own symlink again.
pub(super) fn overlay(layout: Layout) -> Layout {
    let file = Attr::root(0o644);
    layout
        .file(format!("{UNITS}/default.target"), calibration(), file.clone())
        .file(format!("{UNITS}/{STARTER}"), starter(), file.clone())
        .file(format!("{UNITS}/{INSTALLER}"), installer(), file)
        .file(PROGRAM, install(), Attr::root(0o755))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_changed_or_unstamped_payload_needs_the_extra_boot_phase() {
        let dir = std::env::temp_dir().join(format!("nac-calibration-{}", std::process::id()));
        let archive = dir.join(LANGUAGE_ARCHIVE.trim_start_matches('/'));
        let marker = dir.join(MARKER);
        fs::create_dir_all(archive.parent().unwrap()).unwrap();
        assert!(!language_pending(&dir, &dir).unwrap());
        fs::write(&archive, b"abc").unwrap();
        assert!(language_pending(&dir, &dir).unwrap());
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        fs::write(&marker, format!("{hash}\n")).unwrap();
        assert!(!language_pending(&dir, &dir).unwrap());
        fs::write(&archive, b"changed").unwrap();
        assert!(language_pending(&dir, &dir).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_non_file_marker_is_rejected_before_opening_it() {
        let dir = std::env::temp_dir().join(format!("nac-bad-marker-{}", std::process::id()));
        let archive = dir.join(LANGUAGE_ARCHIVE.trim_start_matches('/'));
        fs::create_dir_all(archive.parent().unwrap()).unwrap();
        fs::write(archive, b"abc").unwrap();
        fs::create_dir(dir.join(MARKER)).unwrap();
        let err = language_pending(&dir, &dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_firmware_waits_for_the_attempt_without_requiring_success() {
        assert!(calibration().contains(&format!("Wants={STARTER}\n")));
        assert!(starter().contains(&format!("Wants={INSTALLER}\n")));
        assert!(starter().contains(&format!("After={INSTALLER}\n")));
        assert!(starter().contains("--no-block start focussed.target"));
        assert!(installer().contains("Before=node-health-monitor.service\n"));
        assert!(installer().contains("TimeoutStartSec=180\n"));
    }

    #[test]
    fn only_a_successful_install_is_stamped() {
        let script = install();
        assert!(script.starts_with("#!/bin/sh\nset -e\n"));
        let (_, ready) = script.split_once("/dev/shm/sem.PersadminAccessLibSync").unwrap();
        assert!(ready.contains("systemctl is-active --quiet pas-daemon.service || exit 1"));
        let (_, installed) = ready.split_once("persadmin_tool -c install").unwrap();
        assert!(installed.contains(r#"stamp=$(mktemp "$marker.XXXXXX")"#));
        assert!(installed.contains(r#"digest=$(sha256sum < "$archive")"#));
        assert!(installed.contains(r#"printf '%s\n' "${digest%% *}" > "$stamp""#));
        assert!(installed.contains(r#"mv "$stamp" "$marker""#));
    }
}
