//! The NAC's writable partitions and their initial contents.
//!
//! On the head unit the read-only root filesystem is accompanied by two writable UBI volumes on
//! the raw NAND. Both are factory-initialised and grow state over the unit's life; for emulation
//! their initial contents are generated here from what the firmware expects to find, and the
//! emulator's NAND carries them under the same volume ids.
//!
//! Sources: `usr/bin/early-init.sh`, `usr/bin/early-init-sub1.sh`, `pers_admin_svc` and
//! `usr/lib/tmpfiles.d/*` of firmware 21.08.90.52.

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
    /// filesystem's.
    ///
    /// Runtime state lives on tmpfs: `var/run` and `var/lock` in `/run`, where libdbus looks for
    /// the system bus socket; `var/log` and `var/tmp` in `/var/volatile` → `/tmp/volatile`, which
    /// is recreated at every boot.
    pub const RW_DATA: Partition = Partition {
        name: "rwdata",
        volume_id: 60,
        mount_point: "/mnt/oip_rw_data",
        initial: || {
            let var = Layout::new()
                .symlink("run", "/run")
                .symlink("lock", "/run/lock")
                .symlink("log", "volatile/log")
                .symlink("tmp", "volatile/tmp")
                .dir("lib", Attr::root(0o755))
                .dir("local", Attr::root(0o755))
                .dir("cache", Attr::root(0o755))
                .dir("spool", Attr::root(0o755));
            Layout::new().nest("var", var).dir("opt", Attr::root(0o755))
        },
    };

    pub const ALL: [Partition; 2] = [Partition::PERSIST, Partition::RW_DATA];

    /// The tree of a freshly provisioned unit.
    pub fn layout(&self) -> Layout {
        (self.initial)()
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
    fn var_run_points_at_the_dbus_socket_directory() {
        assert_eq!(node(Partition::RW_DATA, "var/run"), Some(Node::Symlink("/run".into())));
        assert_eq!(node(Partition::RW_DATA, "opt"), Some(Node::Dir));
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
