//! The datastore: what the update installs onto the eMMC's datastore partitions.
//!
//! Next to the root filesystem, the update carries tarballs that its script unpacks into the
//! eMMC's partitions (`INSTALL_TAR_FROM_FILE /mnt/mmc_ovip …` in `FirmwareList.ini`, paths in
//! the tarballs relative to the mount point). [`PAYLOADS`] are those the emulator installs, in
//! the order the update does.
//!
//! The host hands them to the guest as the *datastore seed*: one tar archive of every entry of
//! the payloads, by its path on the unit ([`Payload::install_path`]), e.g.
//! `mnt/mmc_ovip/media/datastore/ui/…`. `nac-init` unpacks each entry onto its partition
//! ([`partition_of`]); [`STAMP_FILE`] at a partition's root records which seed filled it. The
//! seed's file name ([`seed_file_name`]) follows from what goes into it, so a host's cached
//! seed is made anew whenever that changes.
//!
//! Left out: the other display universes (the brand coding that selects one isn't readable in
//! the emulator, so the HMI uses the default, Essentiel), the maps (a separate update) and the
//! EFS certificates (`efs-app-data-resource`, installed onto the NAND's persistence partition,
//! not the eMMC).

use crate::emmc::Partition;

/// A tarball of the update that is installed onto an eMMC partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Payload {
    /// The payload's file name in the update (its path ends in it).
    pub file_name: &'static str,
    /// The partition it is unpacked into, at the partition's root.
    pub partition: Partition,
}

/// The payloads the emulator installs, in the order of the update's script.
pub const PAYLOADS: [Payload; 10] = [
    // An empty folder for points of interest.
    Payload { file_name: "nav-app-data-resource.tar.gz", partition: Partition::DATASTORE },
    // Radio station logos.
    Payload { file_name: "radio-app-data-resource.tar.gz", partition: Partition::DATASTORE },
    // The speech data, 1.2 GB unpacked: Nuance's speech synthesis (Vocalizer) voices for every
    // language in `media/datastore/speech/tts`, the recogniser's (VoCon) models in
    // `media/datastore/speech/asr`, and the engines' own data in `opt/oip/speech`, which
    // `opt-oip-speech.automount` binds over the root filesystem's `/opt/oip/speech` on first
    // access. The update spreads it over five tarballs.
    Payload { file_name: "speech1-app-data-resource.tar.gz", partition: Partition::DATASTORE },
    Payload { file_name: "speech2-app-data-resource.tar.gz", partition: Partition::DATASTORE },
    Payload { file_name: "speech3-app-data-resource.tar.gz", partition: Partition::DATASTORE },
    Payload { file_name: "speech4-app-data-resource.tar.gz", partition: Partition::DATASTORE },
    Payload { file_name: "speech5-app-data-resource.tar.gz", partition: Partition::DATASTORE },
    // The read-write datastore's folders and its links into the navigation's data.
    Payload {
        file_name: "datastore_rw-app-data-resource.tar.gz",
        partition: Partition::DATASTORE_RW,
    },
    // The default display universe: images and layouts of every screen.
    Payload { file_name: "ui-essentiel-app-data.tar.gz", partition: Partition::DATASTORE },
    // The HMI's applications, languages (`default.qm`), sounds and file check list.
    Payload { file_name: "ui2-app-data-resource.tar.gz", partition: Partition::DATASTORE },
];

/// The file at the root of a datastore partition that records the seed it was filled from, as
/// a [`Stamp`](crate::stamp::Stamp) of the seed disk, written once all of that partition's
/// entries are on the disk.
pub const STAMP_FILE: &str = "nac-emu-datastore.stamp";

/// The version of how the seed is made (entry paths, what is kept of each entry); with
/// [`PAYLOADS`] it makes the [`seed_file_name`].
const SEED_FORMAT: u32 = 1;

/// The seed's file name, `datastore-<hash>.tar`: the hash covers [`SEED_FORMAT`] and
/// [`PAYLOADS`], so a seed made by another definition is never taken for this one.
pub fn seed_file_name() -> String {
    let mut hash = crate::stamp::Fnv1a::default();
    hash.update(&SEED_FORMAT.to_le_bytes());
    for payload in PAYLOADS {
        hash.update(payload.file_name.as_bytes());
        hash.update(&payload.partition.number.to_le_bytes());
    }
    format!("datastore-{:08x}.tar", hash.0 as u32)
}

/// A tarball entry whose path would leave the partition.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{file_name}: the entry {entry:?} is outside of its partition")]
pub struct OutsidePartition {
    pub file_name: &'static str,
    pub entry: String,
}

impl Payload {
    /// The path an entry of the tarball (as `tar` lists it, e.g. `./media/datastore/`) is
    /// installed at, relative to the unit's root and with `/` separators:
    /// `mnt/mmc_ovip/media/datastore`. `None` for the tarball's root (`./`), which is the
    /// partition's root itself.
    pub fn install_path(&self, entry: &str) -> Result<Option<String>, OutsidePartition> {
        let outside = || OutsidePartition { file_name: self.file_name, entry: entry.to_owned() };
        if entry.starts_with('/') {
            return Err(outside());
        }
        let root = self.partition.root().expect("payloads go onto filesystems");
        let mut path = root.to_owned();
        let mut below_root = false;
        for component in entry.split('/').filter(|c| !c.is_empty() && *c != ".") {
            if component == ".." {
                return Err(outside());
            }
            path.push('/');
            path.push_str(component);
            below_root = true;
        }
        Ok(below_root.then_some(path))
    }
}

/// The partition a seed entry (a path relative to the unit's root, `/`-separated) is
/// installed onto, and the entry's path relative to the partition's root (empty for the root
/// itself), if it is on one.
pub fn partition_of(path: &str) -> Option<(Partition, &str)> {
    Partition::ALL.into_iter().find_map(|partition| {
        let rest = path.strip_prefix(partition.root()?)?;
        if rest.is_empty() {
            Some((partition, rest))
        } else {
            rest.strip_prefix('/').map(|rest| (partition, rest.trim_start_matches('/')))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(file_name: &str) -> Payload {
        *PAYLOADS.iter().find(|p| p.file_name == file_name).expect("a listed payload")
    }

    fn ui() -> Payload {
        payload("ui2-app-data-resource.tar.gz")
    }

    fn rw() -> Payload {
        payload("datastore_rw-app-data-resource.tar.gz")
    }

    #[test]
    fn entries_go_below_the_partitions_mount_point() {
        assert_eq!(
            ui().install_path("./media/datastore/ui/HMILanguages/default.qm").unwrap().as_deref(),
            Some("mnt/mmc_ovip/media/datastore/ui/HMILanguages/default.qm")
        );
        assert_eq!(
            rw().install_path("media/datastore_rw//nav/").unwrap().as_deref(),
            Some("mnt/mmc_ovip_rw/media/datastore_rw/nav")
        );
    }

    #[test]
    fn the_tarballs_root_is_the_partitions_root() {
        assert_eq!(ui().install_path("./"), Ok(None));
        assert_eq!(ui().install_path("."), Ok(None));
    }

    #[test]
    fn entries_cannot_leave_the_partition() {
        for entry in ["../etc/passwd", "./media/../../x", "/etc/passwd"] {
            assert_eq!(
                ui().install_path(entry),
                Err(OutsidePartition { file_name: ui().file_name, entry: entry.into() })
            );
        }
    }

    #[test]
    fn seed_entries_belong_to_the_partition_they_are_below() {
        assert_eq!(
            partition_of("mnt/mmc_ovip/media/datastore"),
            Some((Partition::DATASTORE, "media/datastore"))
        );
        assert_eq!(partition_of("mnt/mmc_ovip"), Some((Partition::DATASTORE, "")));
        assert_eq!(partition_of("mnt/mmc_ovip_rw/media"), Some((Partition::DATASTORE_RW, "media")));
        assert_eq!(partition_of("mnt/mmc_ovip_other"), None);
        assert_eq!(partition_of("etc/passwd"), None);
    }

    #[test]
    fn the_seeds_name_follows_its_definition() {
        let name = seed_file_name();
        assert!(name.starts_with("datastore-") && name.ends_with(".tar"), "{name}");
        assert_eq!(name.len(), "datastore-12345678.tar".len());
        assert_eq!(name, seed_file_name());
    }

    #[test]
    fn payloads_are_listed_once() {
        for (i, payload) in PAYLOADS.iter().enumerate() {
            assert!(PAYLOADS[i + 1..].iter().all(|other| other.file_name != payload.file_name));
            assert!(payload.partition.mount_point().is_some());
        }
    }
}
