//! The production car's language calibration, including units installed before the car had
//! one. The firmware's persistence administrator applies it before the UI reads its defaults.
//! An unchanged archive costs a checksum, without rewriting the persistence at every start.

use super::UNITS;
use crate::layout::{Attr, Layout};

/// The host supplies the public resource archive as a guest payload.
pub const LANGUAGE_ARCHIVE: &str = "/usr/lib/nac-emu/language.tar.gz";

/// The firmware's UI master reads the calibrated language list at startup.
const MASTER: &str = "ovip-sys-hmi-uifwkmasterprocess.service";
/// The window manager checks the secondary display hardware & coding keys at startup.
const WINDOW_MANAGER: &str = "ovip-core-ssw-window-manager.service";
// The emulator's oneshot service and installer.
const SERVICE: &str = "nac-emu-language.service";
const PROGRAM: &str = "/usr/lib/nac-emu/language";

fn service() -> String {
    format!(
        "\
[Unit]
Description=Install the car's display language and cluster calibration
DefaultDependencies=no
ConditionPathExists={LANGUAGE_ARCHIVE}
Wants=pas-daemon.service
After=pas-daemon.service
Before={MASTER} {WINDOW_MANAGER}

[Service]
Type=oneshot
# Leave time for the first install but let the UI start if the administrator stalls.
TimeoutStartSec=180
ExecStart={PROGRAM}
RemainAfterExit=yes
"
    )
}

fn install() -> String {
    format!(
        r#"#!/bin/sh
set -e
archive={LANGUAGE_ARCHIVE}
marker=/Data/mnt-wt/nac-emu-language.sha256
checksum=$(sha256sum "$archive")
if [ -f "$marker" ] && [ "$(cat "$marker")" = "$checksum" ]; then
    exit 0
fi
# The service can own its bus name before its client semaphore exists.
# Give it half a minute, leaving the longer service timeout for the install.
remaining=30
until [ -e /dev/shm/sem.PersadminAccessLibSync ]; do
    [ "$remaining" -gt 0 ] && systemctl is-active --quiet pas-daemon.service || exit 1
    sleep 1
    remaining=$((remaining - 1))
done
persadmin_tool -c install -p "$archive"
echo "$checksum" > "$marker.tmp"
mv "$marker.tmp" "$marker"
"#
    )
}

/// Make the UI master and window manager wait for the installation attempt, without requiring it
/// to succeed.
pub(super) fn overlay(layout: Layout) -> Layout {
    layout
        .file(format!("{UNITS}/{SERVICE}"), service(), Attr::root(0o644))
        .file(PROGRAM.trim_start_matches('/'), install(), Attr::root(0o755))
        .symlink(format!("{UNITS}/{MASTER}.wants/{SERVICE}"), format!("/{UNITS}/{SERVICE}"))
        .symlink(format!("{UNITS}/{WINDOW_MANAGER}.wants/{SERVICE}"), format!("/{UNITS}/{SERVICE}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ui_waits_for_calibration_and_only_a_successful_install_is_stamped() {
        let unit = service();
        assert!(unit.contains("After=pas-daemon.service\n"));
        assert!(unit.contains(&format!("Before={MASTER} {WINDOW_MANAGER}\n")));
        assert!(unit.contains("TimeoutStartSec=180\n"));
        let script = install();
        assert!(script.starts_with("#!/bin/sh\nset -e\n"));
        let (_, after_check) = script.split_once("exit 0").unwrap();
        let (_, ready) = after_check.split_once("/dev/shm/sem.PersadminAccessLibSync").unwrap();
        assert!(after_check.contains("remaining=30"));
        assert!(ready.contains("systemctl is-active --quiet pas-daemon.service || exit 1"));
        let (_, after_install) = ready.split_once("persadmin_tool -c install").unwrap();
        assert!(after_install.contains("mv \"$marker.tmp\" \"$marker\""));
    }
}
