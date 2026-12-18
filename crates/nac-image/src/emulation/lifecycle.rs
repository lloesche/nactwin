//! The head unit's lifecycle in the emulator: the vehicle controller the lifecycle manager
//! talks to. The lifecycle's own settings, the node health monitor's among them, stay as the
//! firmware ships them: a failing service is recovered as on the unit, up to a node restart.

use super::{UNITS, daemon_unit};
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
    let order = format!("Before={NODE_STATE_MANAGER} {SYSINIT}\n");
    let unit = daemon_unit("nac-emu vehicle controller (VUC): /dev/vuc_*", &order, VUC_DAEMON_PATH);
    format!("{unit}[Install]\nWantedBy={NODE_STATE_MANAGER} {SYSINIT}\n")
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

/// Adds the lifecycle's changes to `layout`.
pub(super) fn overlay(layout: Layout) -> Layout {
    let file = Attr::root(0o644);
    layout
        .file(format!("{UNITS}/{VUC_UNIT}"), vuc_service(), file.clone())
        .symlink(
            format!("{UNITS}/{NODE_STATE_MANAGER}.wants/{VUC_UNIT}"),
            format!("/{UNITS}/{VUC_UNIT}"),
        )
        .symlink(format!("{UNITS}/{SYSINIT}.wants/{VUC_UNIT}"), format!("/{UNITS}/{VUC_UNIT}"))
        .file(VUC_UDEV_RULE, VUC_ACCESS, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vuc_starts_before_the_lifecycle_manager() {
        let unit = vuc_service();
        assert!(unit.contains("Before=node-state-manager.service sysinit.target\n"));
        assert!(unit.contains("Type=notify\nExecStart=/usr/lib/nac-emu/vucd\n"));
        assert!(unit.contains("DefaultDependencies=no\n"));
    }
}
