//! The head unit's folder in the data folder, `machines/<name>`: its NAND and eMMC images and the
//! record of what is installed on it.
//!
//! Earlier versions of the app gave each firmware version a machine folder of its own
//! (`machines/21.08.90.52_NAC_r0`). Where the head unit's folder doesn't exist yet, the most
//! recently used of those becomes it, so the unit keeps its state (its root filesystem is
//! checked at the next boot and written again where it doesn't match the firmware). The others
//! are left alone, with a note of their size: they are the user's to delete.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The head unit's folder, and what opening it did that the user should know about.
#[derive(Debug)]
pub struct MachineFolder {
    pub dir: PathBuf,
    pub notices: Vec<String>,
}

/// Opens the folder `name` in `machines`, adopting the most recently used other folder there
/// when it doesn't exist yet.
pub fn open(machines: &Path, name: &str) -> MachineFolder {
    let dir = machines.join(name);
    let mut notices = Vec::new();
    let mut others = other_folders(machines, name);
    if !dir.exists() && !others.is_empty() {
        others.sort_by_key(|folder| last_used(folder));
        let latest = others.pop().expect("not empty");
        match fs::rename(&latest, &dir) {
            Ok(()) => {
                log::info!("adopted {} as {}", latest.display(), dir.display());
                notices.push(format!(
                    "The head unit of {} is now {}: it keeps its state. Drop its firmware \
                     update once so the unit knows what is installed.",
                    display_name(&latest),
                    display_name(&dir)
                ));
            }
            Err(error) => {
                log::warn!("adopting {}: {error}", latest.display());
                notices.push(format!(
                    "Could not take over the head unit of {} ({error}): a new one is set up.",
                    display_name(&latest)
                ));
                others.push(latest);
            }
        }
    }
    for folder in others {
        let size = folder_size(&folder).unwrap_or(0);
        notices.push(format!(
            "{} ({}) was made by an earlier version of nactwin and is no longer used: delete \
             the folder ({}) to free the space.",
            display_name(&folder),
            gibibytes(size),
            folder.display()
        ));
    }
    MachineFolder { dir, notices }
}

/// The folders in `machines` other than `name`.
fn other_folders(machines: &Path, name: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(machines) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| entry.file_name() != name)
        .map(|entry| entry.path())
        .collect()
}

/// When the machine in `folder` last ran: its NAND image's last change.
fn last_used(folder: &Path) -> SystemTime {
    let modified = |path: &Path| fs::metadata(path).and_then(|meta| meta.modified()).ok();
    modified(&folder.join("nand.img"))
        .or_else(|| modified(folder))
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

fn folder_size(folder: &Path) -> io::Result<u64> {
    let mut size = 0;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        size += if kind.is_dir() { folder_size(&entry.path())? } else { entry.metadata()?.len() };
    }
    Ok(size)
}

/// `machines/<name>`, as the user sees it in the data folder.
fn display_name(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    format!("machines/{name}")
}

fn gibibytes(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nactwin-folder-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A machine folder whose NAND image was last changed `age` ago.
    fn machine(machines: &Path, name: &str, age: u64) -> PathBuf {
        let dir = machines.join(name);
        fs::create_dir_all(&dir).unwrap();
        let nand = fs::File::create(dir.join("nand.img")).unwrap();
        nand.set_len(1 << 20).unwrap();
        nand.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        dir
    }

    #[test]
    fn the_most_recently_used_machine_is_adopted_the_others_are_reported() {
        let machines = temp_dir("adopt");
        machine(&machines, "21.07", 100);
        machine(&machines, "21.08", 10);
        let folder = open(&machines, "default");
        assert_eq!(folder.dir, machines.join("default"));
        assert!(folder.dir.join("nand.img").exists() && !machines.join("21.08").exists());
        assert!(machines.join("21.07").exists(), "user data isn't deleted");
        assert_eq!(folder.notices.len(), 2, "{:?}", folder.notices);
        assert!(folder.notices[0].contains("machines/21.08 is now machines/default"));
        assert!(folder.notices[1].starts_with("machines/21.07 (0.0 GiB)"));

        // Once there, the folder is used as it is.
        let again = open(&machines, "default");
        assert_eq!(again.notices.len(), 1, "only the unused folder: {:?}", again.notices);
        fs::remove_dir_all(machines).unwrap();
    }

    #[test]
    fn a_first_machine_starts_empty() {
        let machines = temp_dir("first");
        let folder = open(&machines.join("machines"), "default");
        assert_eq!(folder.dir, machines.join("machines/default"));
        assert!(folder.notices.is_empty());
        fs::remove_dir_all(machines).unwrap();
    }
}
