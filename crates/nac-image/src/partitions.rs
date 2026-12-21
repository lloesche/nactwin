//! The NAC's writable partitions and their initial contents.
//!
//! On the head unit the read-only root filesystem is accompanied by two writable UBI volumes on
//! the raw NAND. Both are factory-initialised and grow state over the unit's life; for emulation
//! their initial contents are generated here from what the firmware expects to find, and the
//! emulator's NAND carries them under the same volume ids.
//!
//! Sources: `usr/bin/early-init.sh`, `usr/bin/early-init-sub1.sh`, `usr/bin/iptables_load.sh`,
//! `pers_admin_svc` and `usr/lib/tmpfiles.d/*` of firmware 21.08.90.52.

use crate::accounts::Accounts;
use crate::firewall;
use crate::layout::{Attr, Layout};
use crate::materialize::{MaterializeError, Policy, Report, Tree};

/// A writable partition of the head unit.
#[derive(Debug, Clone, Copy)]
pub struct Partition {
    /// Short name, used as the UBI volume name.
    pub name: &'static str,
    /// The UBI volume id: the firmware mounts `/dev/ubi0_<id>`.
    pub volume_id: u32,
    /// Where the firmware mounts it.
    pub mount_point: &'static str,
    /// Entries seeded only where missing (`Policy::CreateMissing`). Disjoint from `enforced`.
    initial: fn() -> Layout,
    /// Emulator-owned entries enforced at every boot (`Policy::Enforce`). Disjoint from `initial`.
    enforced: Option<fn() -> Layout>,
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
        enforced: None,
    };

    /// System state: `early-init-sub1.sh` bind-mounts its `var` and `opt` over the root
    /// filesystem's, and points `/var/volatile` at `/tmp/volatile` (tmpfs).
    ///
    /// Runtime state lives under `/var/volatile`, matching `usr/lib/tmpfiles.d/volatile.conf`:
    /// `var/cache`, `var/lock`, `var/log`, `var/run` and `var/tmp` are relative symlinks into
    /// `volatile/*` (D-Bus uses `/run/dbus/system_bus_socket` directly). Lifecycle scripts write
    /// `/var/lib/systemd/system_status.txt` without creating its parent directory first.
    ///
    /// The firewall's static rules live under `var/oip` (see [`firewall`]) and are enforced at
    /// every boot via [`Self::materialize`] so existing NAND images upgrade automatically while
    /// leaving any user-added rule files beside them untouched.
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
                .dir("empty", Attr::root(0o755))
                .dir("lib", Attr::root(0o755))
                .dir("lib/ssh", Attr::root(0o700))
                .dir("lib/systemd", Attr::root(0o755))
                .dir("local", Attr::root(0o755))
                .dir("spool", Attr::root(0o755));
            Layout::new().nest("var", var).dir("opt", Attr::root(0o755))
        },
        enforced: Some(|| Layout::new().nest("var/oip", firewall::layout())),
    };

    pub const ALL: [Partition; 2] = [Partition::PERSIST, Partition::RW_DATA];

    /// The full tree of a freshly provisioned unit (initial and enforced entries combined).
    pub fn layout(&self) -> Layout {
        let mut combined = (self.initial)();
        if let Some(enforced) = self.enforced {
            combined = combined.merge(enforced());
        }
        combined
    }

    /// Emulator-owned entries within the partition that [`Self::materialize`] enforces at every
    /// boot ([`Policy::Enforce`]), keeping them current on existing NAND images without touching
    /// firmware- or user-owned files beside them.
    pub fn enforced_layout(&self) -> Option<Layout> {
        self.enforced.map(|build| build())
    }

    /// Seeds missing initial entries ([`Policy::CreateMissing`]) and enforces emulator-owned
    /// entries ([`Policy::Enforce`]) onto `tree`. Because the two layouts are disjoint, each path
    /// is checked once and reported at most once.
    pub fn materialize(
        &self,
        accounts: &Accounts,
        tree: &mut impl Tree,
    ) -> Result<Report, MaterializeError> {
        let mut report = (self.initial)().materialize(accounts, tree, Policy::CreateMissing)?;
        if let Some(enforced) = self.enforced {
            let updated = enforced().materialize(accounts, tree, Policy::Enforce)?;
            report.changes.extend(updated.changes);
        }
        Ok(report)
    }
}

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
        assert_eq!(node(Partition::RW_DATA, "var/empty"), Some(Node::Dir));
        assert_eq!(node(Partition::RW_DATA, "var/lib/ssh"), Some(Node::Dir));
        assert_eq!(node(Partition::RW_DATA, "var/lib/systemd"), Some(Node::Dir));
        assert_eq!(node(Partition::RW_DATA, "opt"), Some(Node::Dir));
    }

    #[test]
    fn the_firewall_has_static_rules_for_both_tables() {
        for table in ["iptables", "ip6tables"] {
            let path = format!("var/oip/{table}/{}", firewall::RULES_FILE);
            let Some(Node::File(rules)) = node(Partition::RW_DATA, &path) else {
                panic!("no {path}");
            };
            let rules = String::from_utf8(rules).unwrap();
            let lines: Vec<_> = rules.lines().filter(|line| !line.starts_with('#')).collect();
            assert!(lines.contains(&"*filter"), "{path}");
            assert_eq!(lines.last(), Some(&"COMMIT"), "{path}");
            for chain in ["INPUT", "FORWARD", "OUTPUT"] {
                assert!(
                    lines.contains(&format!(":{chain} DROP [0:0]").as_str()),
                    "{path}: {chain}"
                );
            }
            assert!(lines.contains(&":syn_flood - [0:0]"), "{path}");
        }
    }

    #[test]
    fn rw_data_enforces_only_the_emulator_firewall_rules() {
        let enforced = Partition::RW_DATA.enforced_layout().expect("rwdata enforces firewall");
        let paths: Vec<_> = enforced.iter().map(|(path, ..)| path.to_path_buf()).collect();
        assert_eq!(
            paths,
            [
                Path::new("var/oip/ip6tables").join(firewall::RULES_FILE),
                Path::new("var/oip/iptables").join(firewall::RULES_FILE),
            ]
        );
        assert!(Partition::PERSIST.enforced_layout().is_none());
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
