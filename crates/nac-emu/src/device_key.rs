//! The SoC's master key: the one-time-programmable key fused into each i.MX at manufacture, from
//! which its CAAM derives the keys that seal blobs (the encrypted file store's key among them).
//!
//! Each machine has its own, created at random at its first start and kept in a file next to
//! its disks. Like the chip, it outlives the NAND: a machine whose NAND is deleted is a
//! factory-fresh unit with the same SoC, which seals a new file store key at its first boot.
//! QEMU hands the key to the guest as the fw_cfg item [`DEVICE_KEY_FW_CFG_NAME`]. The guest
//! kernel's emulated CAAM reads it at boot; the firmware never does, as it never reads the fuses
//! on the unit (root could, through `/dev/mem`).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use nac_image::boot::{DEVICE_KEY_FW_CFG_NAME, DEVICE_KEY_SIZE};

/// Creates the master key at `path` unless one exists: [`DEVICE_KEY_SIZE`] random bytes,
/// readable by the owner only where the platform has such permissions.
///
/// An existing key is the machine's for good and is never replaced, even by starts racing to
/// create it: the key is written in full under a name of this call's own, then linked into
/// place, which fails where a key already is.
pub(crate) fn create(path: &Path) -> io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut key = [0; DEVICE_KEY_SIZE];
    getrandom::fill(&mut key).map_err(io::Error::other)?;
    let partial = partial_path(path)?;
    let created =
        write_private(&partial, &key).and_then(|()| match fs::hard_link(&partial, path) {
            // Another start created it first: that key is the machine's.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            linked => linked,
        });
    let removed = fs::remove_file(&partial);
    created.and(removed.or_else(|err| match err.kind() {
        io::ErrorKind::NotFound => Ok(()),
        _ => Err(err),
    }))
}

/// A temporary name next to `path` that no other call uses.
fn partial_path(path: &Path) -> io::Result<PathBuf> {
    let mut tag = [0; 8];
    getrandom::fill(&mut tag).map_err(io::Error::other)?;
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".partial-{:016x}", u64::from_ne_bytes(tag)));
    Ok(name.into())
}

/// Writes `bytes` to a new file at `path` that only its owner may read, where the platform
/// has file permissions of that kind.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// The QEMU arguments giving the guest the master key, given its path as QEMU sees it (option
/// value escaped).
pub(crate) fn qemu_args(path: &str) -> [String; 2] {
    ["-fw_cfg".into(), format!("name={DEVICE_KEY_FW_CFG_NAME},file={path}")]
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nac-emu-device-key-{name}-{}", std::process::id()))
    }

    #[test]
    fn creates_a_random_key_once() {
        let dir = test_dir("once");
        let (first, second) = (dir.join("a/device-key.bin"), dir.join("b/device-key.bin"));
        create(&first).unwrap();
        create(&second).unwrap();
        let key = fs::read(&first).unwrap();
        assert_eq!(key.len(), DEVICE_KEY_SIZE);
        assert_ne!(key, fs::read(&second).unwrap(), "each machine has its own key");

        create(&first).unwrap();
        assert_eq!(fs::read(&first).unwrap(), key, "a machine's key is never replaced");
        assert_eq!(fs::read_dir(dir.join("a")).unwrap().count(), 1, "no partial file is left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn racing_starts_agree_on_one_key() {
        let dir = test_dir("race");
        let path = dir.join("device-key.bin");
        let keys: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                thread::spawn(move || {
                    create(&path).unwrap();
                    fs::read(&path).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|racer| racer.join().unwrap())
            .collect();
        assert!(keys.iter().all(|key| *key == keys[0]), "every start sees the same key");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no partial file is left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_may_read_the_key() {
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("mode");
        let path = dir.join("device-key.bin");
        create(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hands_the_key_to_the_guest_as_a_fw_cfg_item() {
        assert_eq!(
            qemu_args("/m/device-key.bin"),
            ["-fw_cfg", "name=opt/nactwin/caam-otpmk,file=/m/device-key.bin"]
        );
    }
}
