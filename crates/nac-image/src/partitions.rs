//! The NAC's writable partitions and their initial contents.
//!
//! On the head unit the read-only root filesystem is accompanied by two writable UBI volumes on
//! the raw NAND. Both are factory-initialised and grow state over the unit's life; for emulation
//! their initial contents are generated here from what the firmware expects to find, and the
//! emulator's NAND carries them under the same volume ids.
//!
//! Sources: `usr/bin/early-init.sh`, `usr/bin/early-init-sub1.sh`, `usr/bin/iptables_load.sh`,
//! `pers_admin_svc` and `usr/lib/tmpfiles.d/*` of firmware 21.08.90.52.

use crate::layout::{Attr, Layout};

/// A writable partition of the head unit.
#[derive(Debug, Clone, Copy)]
pub struct Partition {
    /// Short name, used as the UBI volume name.
    pub name: &'static str,
    /// The UBI volume id: the firmware mounts `/dev/ubi0_<id>`.
    pub volume_id: u32,
    /// Where the firmware mounts it.
    pub mount_point: &'static str,
    initial: fn() -> Layout,
}

impl Partition {
    /// GENIVI persistence key/value stores and the encrypted file store (EFS).
    ///
    /// `pers_admin_svc` creates its stores below `shared/{group,public}` and one folder per
    /// application on demand. The EFS is an eCryptfs mount (`public/.efs` → `public/efs`) whose
    /// key is sealed by the i.MX CAAM; the firmware's key provider makes that key at the first
    /// boot (see `docs/caam.md`).
    pub const PERSIST: Partition = Partition {
        name: "persist",
        volume_id: 17,
        mount_point: "/Data/mnt-wt",
        initial: || {
            Layout::new()
                .dir("shared/group", Attr::root(0o755))
                .dir("shared/public", Attr::root(0o755))
                .dir("public/efs", Attr::root(0o755))
                .dir("public/.efs", Attr::root(0o700))
        },
    };

    /// System state: `early-init-sub1.sh` bind-mounts its `var` and `opt` over the root
    /// filesystem's, and points `/var/volatile` at `/tmp/volatile` (tmpfs).
    ///
    /// Runtime state lives under `/var/volatile`, matching `usr/lib/tmpfiles.d/volatile.conf`:
    /// `var/cache`, `var/lock`, `var/log`, `var/run` and `var/tmp` are relative symlinks into
    /// `volatile/*` (D-Bus uses `/run/dbus/system_bus_socket` directly). Lifecycle scripts write
    /// `/var/lib/systemd/system_status.txt` without creating its parent directory first.
    ///
    /// The firewall's static rules are factory content too: `var/oip`.
    pub const RW_DATA: Partition = Partition {
        name: "rwdata",
        volume_id: 60,
        mount_point: "/mnt/oip_rw_data",
        initial: || {
            let var = Layout::new()
                .symlink("cache", "volatile/cache")
                .symlink("lock", "volatile/lock")
                .symlink("log", "volatile/log")
                .symlink("run", "volatile/run")
                .symlink("tmp", "volatile/tmp")
                .dir("lib", Attr::root(0o755))
                .dir("lib/systemd", Attr::root(0o755))
                .dir("local", Attr::root(0o755))
                .dir("spool", Attr::root(0o755));
            Layout::new().nest("var", var).nest("var/oip", firewall()).dir("opt", Attr::root(0o755))
        },
    };

    pub const ALL: [Partition; 2] = [Partition::PERSIST, Partition::RW_DATA];

    /// The tree of a freshly provisioned unit.
    pub fn layout(&self) -> Layout {
        (self.initial)()
    }
}

/// The firewall's static rules, as `var/oip` holds them: `iptables.service`
/// (`usr/bin/iptables_load.sh`) loads every `iptables/*.rules` with `iptables-restore` and every
/// `ip6tables/*.rules` with `ip6tables-restore`, and fails when a folder has none. Nothing in the
/// firmware or its update writes them; the unit's own aren't known, so the emulated unit's
/// factory gives each table a file of its own that leaves every chain open (see
/// `docs/emulator.md`, "Factory content of `/var`").
fn firewall() -> Layout {
    ["iptables", "ip6tables"].into_iter().fold(Layout::new(), |oip, table| {
        oip.file(format!("{table}/nac-emu.rules"), OPEN_FILTER, Attr::root(0o644))
    })
}

/// A filter table whose chains accept everything, in `iptables-restore`'s format (the same
/// for IPv4 and IPv6).
const OPEN_FILTER: &str = "\
# nac-emu: the emulated unit's static firewall rules: every chain open
*filter
:INPUT ACCEPT [0:0]
:FORWARD ACCEPT [0:0]
:OUTPUT ACCEPT [0:0]
COMMIT
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Node;
    use std::collections::HashSet;
    use std::path::Path;

    fn node(partition: Partition, path: &str) -> Option<Node> {
        partition
            .layout()
            .iter()
            .find(|(p, ..)| *p == Path::new(path))
            .map(|(_, node, _)| node.clone())
    }

    #[test]
    fn var_volatile_symlinks_and_systemd_dir_match_firmware() {
        for name in ["cache", "lock", "log", "run", "tmp"] {
            assert_eq!(
                node(Partition::RW_DATA, &format!("var/{name}")),
                Some(Node::Symlink(format!("volatile/{name}").into()))
            );
        }
        assert_eq!(node(Partition::RW_DATA, "var/lib/systemd"), Some(Node::Dir));
        assert_eq!(node(Partition::RW_DATA, "opt"), Some(Node::Dir));
    }

    #[test]
    fn the_firewall_has_static_rules_for_both_tables() {
        for table in ["iptables", "ip6tables"] {
            let path = format!("var/oip/{table}/nac-emu.rules");
            let Some(Node::File(rules)) = node(Partition::RW_DATA, &path) else {
                panic!("no {path}");
            };
            let rules = String::from_utf8(rules).unwrap();
            // iptables-restore: a table, its chains' policies, and the commit.
            let lines: Vec<_> = rules.lines().filter(|line| !line.starts_with('#')).collect();
            assert_eq!(lines.first(), Some(&"*filter"));
            assert_eq!(lines.last(), Some(&"COMMIT"));
            for chain in ["INPUT", "FORWARD", "OUTPUT"] {
                assert!(lines.contains(&format!(":{chain} ACCEPT [0:0]").as_str()), "{chain}");
            }
        }
    }

    #[test]
    fn persist_provides_the_efs_directory() {
        assert_eq!(node(Partition::PERSIST, "public/efs"), Some(Node::Dir));
    }

    #[test]
    fn names_and_volume_ids_are_unique() {
        let names: HashSet<_> = Partition::ALL.iter().map(|p| p.name).collect();
        let ids: HashSet<_> = Partition::ALL.iter().map(|p| p.volume_id).collect();
        assert_eq!(names.len(), Partition::ALL.len());
        assert_eq!(ids.len(), Partition::ALL.len());
    }
}
