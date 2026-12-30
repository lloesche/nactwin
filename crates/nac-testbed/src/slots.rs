//! Concurrency limiter and slot-owned working directories beside the prepared base machine.
//!
//! Each running unit consumes multiple vCPUs and ~1 GiB of RAM; running too many concurrently
//! starves QEMU and triggers guest watchdogs. Slots live beside the base machine so the cap holds
//! across repositories and test binaries sharing that base. Each `slot-N.lock` exclusively guards
//! its matching `slot-N/` folder: the next owner ends any left-over QEMU via `slot-N/run/qemu.pid`
//! and clears the folder before staging fresh overlays, and a normal drop deletes the overlays.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::Error;

/// Environment variable overriding the default concurrency limit ([`DEFAULT_MAX_UNITS`]).
pub const MAX_UNITS_ENV: &str = "NACTWIN_TEST_MAX_UNITS";
/// Default number of emulated units allowed to run at once.
pub const DEFAULT_MAX_UNITS: usize = 3;
/// Polling cadence while waiting for a free unit slot.
const SLOT_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Exclusive lease on one emulator slot and its working directory `slot-N/`.
#[derive(Debug)]
pub(crate) struct UnitSlot {
    file: File,
    dir: PathBuf,
    index: usize,
}

impl UnitSlot {
    /// Acquires one of `1..=max_units` exclusive slot locks under `slot_root`, ends any stale QEMU
    /// left behind in `slot-N/run/`, and resets `slot-N/` to an empty directory.
    pub(crate) fn acquire(
        slot_root: &Path,
        max_units: usize,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let cap = max_units.max(1);
        fs::create_dir_all(slot_root).map_err(|source| Error::Io {
            what: format!("creating slot directory {}", slot_root.display()),
            source,
        })?;
        let deadline = Instant::now() + timeout;
        loop {
            for index in 1..=cap {
                let lock_path = slot_root.join(format!("slot-{index}.lock"));
                let file = File::options()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&lock_path)
                    .map_err(|source| Error::Io {
                        what: format!("opening slot lock {}", lock_path.display()),
                        source,
                    })?;
                match file.try_lock() {
                    Ok(()) => {
                        let dir = slot_root.join(format!("slot-{index}"));
                        let slot = Self { file, dir, index };
                        slot.prepare_clean_dir()?;
                        log::debug!(
                            "acquired nac-testbed unit slot {index}/{cap} ({})",
                            slot.dir.display()
                        );
                        return Ok(slot);
                    }
                    Err(TryLockError::WouldBlock) => continue,
                    Err(TryLockError::Error(source)) => {
                        return Err(Error::Io {
                            what: format!("locking slot {}", lock_path.display()),
                            source,
                        });
                    }
                }
            }
            if Instant::now() >= deadline {
                return Err(Error::SlotTimeout { max_units: cap, waited: timeout });
            }
            thread::sleep(SLOT_POLL_INTERVAL);
        }
    }

    /// Path to this slot's exclusive working directory (`slot-N/`).
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Ends any stale QEMU from a killed previous test in `slot-N/run/` and recreates `slot-N/`
    /// empty.
    fn prepare_clean_dir(&self) -> Result<(), Error> {
        let run_dir = self.dir.join("run");
        if run_dir.is_dir() {
            let _ = nac_emu::end_stale_qemu_in_run_dir(&run_dir);
        }
        remove_dir_with_retries(&self.dir)?;
        fs::create_dir_all(&self.dir).map_err(|source| Error::Io {
            what: format!("creating slot working dir {}", self.dir.display()),
            source,
        })
    }

    /// Deletes the throwaway overlays and run files inside `slot-N/` after QEMU has exited.
    pub(crate) fn cleanup_dir(&self) {
        if let Err(err) = remove_dir_with_retries(&self.dir) {
            log::warn!("could not clean slot working dir {}: {err}", self.dir.display());
        }
    }

    #[cfg(test)]
    pub(crate) fn index(&self) -> usize {
        self.index
    }
}

impl Drop for UnitSlot {
    fn drop(&mut self) {
        let _ = self.file.unlock();
        log::debug!("released nac-testbed unit slot {}", self.index);
    }
}

fn remove_dir_with_retries(path: &Path) -> Result<(), Error> {
    for attempt in 0..10 {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(source) if attempt == 9 => {
                return Err(Error::Io {
                    what: format!("removing slot directory {}", path.display()),
                    source,
                });
            }
            Err(_) => thread::sleep(Duration::from_millis(150)),
        }
    }
    Ok(())
}

/// Resolves the concurrency limit from [`MAX_UNITS_ENV`], defaulting to [`DEFAULT_MAX_UNITS`].
pub(crate) fn configured_max_units() -> Result<usize, Error> {
    let Some(raw) = std::env::var_os(MAX_UNITS_ENV) else {
        return Ok(DEFAULT_MAX_UNITS);
    };
    let text = raw.to_string_lossy();
    let parsed: usize = text.trim().parse().map_err(|_| {
        Error::Config(format!("{MAX_UNITS_ENV}={text:?} must be a positive integer"))
    })?;
    if parsed == 0 {
        return Err(Error::Config(format!("{MAX_UNITS_ENV} must be at least 1")));
    }
    Ok(parsed)
}

/// Places the slot lock and working directory root beside `base_dir` (so the concurrency limit
/// holds across all repositories sharing the base machine, even when `base_dir` itself is
/// read-only).
pub(crate) fn slot_root_beside(base_dir: &Path) -> PathBuf {
    let name = base_dir.file_name().and_then(|n| n.to_str()).unwrap_or("machine");
    match base_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => parent.join(format!(".nac-testbed-slots-{name}")),
        None => base_dir.join(".nac-testbed-slots"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquires_up_to_cap_clears_slot_dir_and_releases_on_drop() {
        let dir =
            std::env::temp_dir().join(format!("nac-testbed-slots-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let s1 = UnitSlot::acquire(&dir, 2, Duration::from_secs(1)).unwrap();
        let leftover = s1.dir().join("leftover.qcow2");
        fs::write(&leftover, b"stale").unwrap();
        let s2 = UnitSlot::acquire(&dir, 2, Duration::from_secs(1)).unwrap();
        assert_ne!(s1.index(), s2.index());

        let err = UnitSlot::acquire(&dir, 2, Duration::from_millis(100)).unwrap_err();
        assert!(matches!(err, Error::SlotTimeout { max_units: 2, .. }), "got {err:?}");

        // Dropping without cleanup simulates a killed process; the next owner clears `slot-1/`.
        drop(s1);
        let s3 = UnitSlot::acquire(&dir, 2, Duration::from_secs(1)).unwrap();
        assert_eq!(s3.index(), 1);
        assert!(!leftover.exists(), "next owner must clear stale slot files");
        s3.cleanup_dir();
        drop((s2, s3));
        let _ = fs::remove_dir_all(&dir);
    }
}
