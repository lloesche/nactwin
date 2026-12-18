//! The head unit's lifecycle in the emulator: the vehicle controller the lifecycle manager
//! talks to, and no node restarts over hardware the emulator lacks.

use super::{EmulationError, UNITS};
use crate::boot::VUC_DAEMON_PATH;
use crate::layout::{Attr, Layout};

/// The firmware's lifecycle manager (NodeStateManager). It opens `/dev/vuc_sys` once, at its
/// start, and never again: without the device it never learns the application mode, and the
/// HMI's applications are told to stop.
const NODE_STATE_MANAGER: &str = "node-state-manager.service";
const VUC_UNIT: &str = "nac-emu-vuc.service";
/// The target after which the regular services start.
const SYSINIT: &str = "sysinit.target";

/// `nac-vucd` serves the VUC's devices and reports ready once they exist: before the lifecycle
/// manager starts, and before every regular service (`sysinit.target`), since some open their
/// device once, at their start (the SEM daemon). It needs nothing but devtmpfs, so it runs as
/// early as the lifecycle manager itself (which has no default dependencies either).
fn vuc_service() -> String {
    format!(
        "\
[Unit]
Description=nac-emu vehicle controller (VUC): /dev/vuc_*
DefaultDependencies=no
Before={NODE_STATE_MANAGER} {SYSINIT}
[Service]
Type=notify
ExecStart={VUC_DAEMON_PATH}
[Install]
WantedBy={NODE_STATE_MANAGER} {SYSINIT}
"
    )
}

/// The firmware's udev rules give the VUC driver's devices (its subsystem `vuc`) to the group
/// `stdOVIP`, as most of their users run as `stdOVIPuser`; `nac-vucd`'s devices are CUSE's, so
/// the same rights need a rule of their own.
const VUC_UDEV_RULE: &str = "etc/udev/rules.d/60-nac-emu-vuc.rules";
const VUC_ACCESS: &str = "\
# nac-emu: the emulated VUC's devices, with the rights of the driver's
SUBSYSTEM==\"cuse\", KERNEL==\"vuc_*\", GROUP=\"stdOVIP\", MODE=\"0660\"
SUBSYSTEM==\"cuse\", KERNEL==\"rtp_*\", GROUP=\"stdOVIP\", MODE=\"0660\"
";

/// The node health monitor's settings.
pub(super) const NODE_HEALTH_CONF: &str = "etc/node-health-monitor.conf";

/// Services that find their hardware missing fail, and their `OnFailure=` recovery
/// (`recovery.exe`) asks the node health monitor to restart the whole unit, after which the
/// lifecycle manager hangs in its shutdown delay. The emulator lacks that hardware for good:
/// recovery may restart services, but not the node.
const NO_RESTART_APP: &str = "recovery.exe";

/// Adds the lifecycle's changes to `layout`; `pristine` reads a firmware file.
pub(super) fn overlay(
    layout: Layout,
    pristine: impl Fn(&'static str) -> Result<String, EmulationError>,
) -> Result<Layout, EmulationError> {
    let file = Attr::root(0o644);
    Ok(layout
        .file(format!("{UNITS}/{VUC_UNIT}"), vuc_service(), file.clone())
        .symlink(
            format!("{UNITS}/{NODE_STATE_MANAGER}.wants/{VUC_UNIT}"),
            format!("/{UNITS}/{VUC_UNIT}"),
        )
        .symlink(format!("{UNITS}/{SYSINIT}.wants/{VUC_UNIT}"), format!("/{UNITS}/{VUC_UNIT}"))
        .file(VUC_UDEV_RULE, VUC_ACCESS, file.clone())
        .file(NODE_HEALTH_CONF, without_node_restarts(&pristine(NODE_HEALTH_CONF)?)?, file))
}

/// Adds [`NO_RESTART_APP`] to the apps whose node restart requests are rejected.
fn without_node_restarts(conf: &str) -> Result<String, EmulationError> {
    let mut found = false;
    let mut edited = String::new();
    for line in conf.lines() {
        match line.split_once('=') {
            Some((key, apps)) if key.trim() == "no_restart_apps" && !found => {
                found = true;
                let apps = apps.trim();
                edited.push_str("no_restart_apps = ");
                if !apps.is_empty() {
                    edited.push_str(apps);
                    edited.push(';');
                }
                edited.push_str(NO_RESTART_APP);
            }
            _ => edited.push_str(line),
        }
        edited.push('\n');
    }
    if found {
        Ok(edited)
    } else {
        Err(EmulationError::Unexpected {
            path: NODE_HEALTH_CONF,
            problem: "no no_restart_apps key",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_can_no_longer_restart_the_node() {
        let conf = "[node]\n# no_restart_apps = x\nno_restart_apps =\nmax_failed_apps = 0\n";
        assert_eq!(
            without_node_restarts(conf).unwrap(),
            "[node]\n# no_restart_apps = x\nno_restart_apps = recovery.exe\nmax_failed_apps = 0\n"
        );
        assert_eq!(
            without_node_restarts("no_restart_apps = a;b\n").unwrap(),
            "no_restart_apps = a;b;recovery.exe\n"
        );
        assert!(without_node_restarts("[node]\n").is_err());
    }

    #[test]
    fn the_vuc_starts_before_the_lifecycle_manager() {
        let unit = vuc_service();
        assert!(unit.contains("Before=node-state-manager.service sysinit.target\n"));
        assert!(unit.contains("Type=notify\nExecStart=/usr/lib/nac-emu/vucd\n"));
        assert!(unit.contains("DefaultDependencies=no\n"));
    }
}
