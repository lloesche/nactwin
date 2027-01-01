//! Prepared base-machine discovery, read-only safety checks, and QCOW2 overlay staging.
//!
//! A base machine is a dedicated, already-updated unit directory prepared by `make test-machine`
//! that nothing else writes to (never `nactwin-data/machines/default`). Every [`crate::TestUnit`]
//! holds a shared lock on `<base>/run/.lock` and stages thin QCOW2 v3 overlays (`emmc.qcow2`,
//! `nand.qcow2`) inside its slot-owned working directory.

use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};

use nac_emu::bootloader::{self, BootMode};
use nac_emu::{Emmc, Gpu, MachineConfig, QEMU_PROGRAM, QemuBackend, Sound, Update, Watchdog};

use crate::Error;

/// Environment variable pointing to the prepared read-only test machine directory.
pub const TEST_MACHINE_ENV: &str = "NACTWIN_TEST_MACHINE";

/// Shared lock held on `<base>/run/.lock` for the unit's lifetime so multiple testbed units can
/// share the base read-only while blocking any live writer (`nactwin`, `nac-boot`, `nac-check`).
#[derive(Debug)]
pub(crate) struct BaseLock(File);

impl Drop for BaseLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Validated paths of a prepared, read-only base machine and its fixed-layout firmware and runtime
/// inputs.
#[derive(Debug, Clone)]
pub(crate) struct PreparedBase {
    pub base_dir: PathBuf,
    pub nand: PathBuf,
    pub emmc: PathBuf,
    pub device_key: PathBuf,
    pub factory_loaded: PathBuf,
    pub installed_stamp: PathBuf,
    pub rootfs: PathBuf,
    pub update: Update,
    pub maps: Option<PathBuf>,
    pub kernel: PathBuf,
    pub init: PathBuf,
    pub qemu_arm: PathBuf,
    pub runtime_dir: PathBuf,
    pub backend: QemuBackend,
}

/// Resolves the base machine directory from `explicit` or [`TEST_MACHINE_ENV`], returning an
/// absolute path. Fails if neither is set (no relative default, as `cargo test` runs inside each
/// package directory).
pub(crate) fn resolve_base_dir(explicit: Option<&Path>) -> Result<PathBuf, Error> {
    let raw = match explicit {
        Some(path) => path.to_owned(),
        None => match std::env::var_os(TEST_MACHINE_ENV) {
            Some(val) if !val.is_empty() => PathBuf::from(val),
            _ => {
                return Err(Error::MissingBase {
                    path: PathBuf::from(TEST_MACHINE_ENV),
                    detail: format!(
                        "{TEST_MACHINE_ENV} is not set; prepare a dedicated read-only test \
                         machine (`make test-machine`) and set {TEST_MACHINE_ENV}=<dir>"
                    ),
                });
            }
        },
    };
    std::path::absolute(&raw).map_err(|source| Error::Io {
        what: format!("resolving base machine path {}", raw.display()),
        source,
    })
}

impl PreparedBase {
    /// Validates the fixed-layout base directory `base_dir` (plus optional `firmware_dir` /
    /// `runtime_dir` overrides), verifies backing paths are valid for QEMU, and acquires a shared
    /// read lock on `run/.lock` so no live emulator writes to the base while this unit runs.
    pub(crate) fn load(
        base_dir: &Path,
        firmware_override: Option<&Path>,
        runtime_override: Option<&Path>,
    ) -> Result<(Self, BaseLock), Error> {
        let base_dir = std::path::absolute(base_dir).map_err(|source| Error::Io {
            what: format!("resolving base machine path {}", base_dir.display()),
            source,
        })?;
        if !base_dir.is_dir() {
            return Err(Error::MissingBase {
                path: base_dir,
                detail: format!(
                    "directory does not exist; prepare a dedicated read-only test machine \
                     (`make test-machine`) and set {TEST_MACHINE_ENV}=<dir>"
                ),
            });
        }

        let nand = require_file(&base_dir, "nand.img")?;
        let emmc = require_file(&base_dir, "emmc.img")?;
        let device_key = require_file(&base_dir, "device-key.bin")?;
        let factory_loaded = require_file(&base_dir, "factory-loaded")?;
        let installed_stamp = require_file(&base_dir, "installed-firmware.stamp")?;
        let run_lock = require_file(&base_dir.join("run"), ".lock")?;

        for image in [&emmc, &nand] {
            nac_emu::qcow2::validate_backing_path(image)
                .map_err(|err| Error::Config(err.to_string()))?;
        }

        let lock = acquire_shared_base_lock(&base_dir, &run_lock, &emmc, &nand)?;

        let firmware_dir =
            firmware_override.map_or_else(|| base_dir.join("firmware"), Path::to_path_buf);
        let rootfs = require_file(&firmware_dir, "rootfs.fsn")?;
        let update = Update {
            test_software: require_file(&firmware_dir, "tsw.fsn")?,
            system: require_file(&firmware_dir, "update-system.tar")?,
            medium: require_file(&firmware_dir, "medium.img")?,
            resources: require_file(&firmware_dir, "ResourceInstallation.tar.gz")?,
        };

        let maps_path = base_dir.join("maps").join("maps.img");
        let maps = maps_path.is_file().then_some(maps_path);

        let runtime_dir =
            runtime_override.map_or_else(|| base_dir.join("runtime"), Path::to_path_buf);
        let kernel = require_file(&runtime_dir, "kernel")?;
        let init = require_file(&runtime_dir, "nac-init")?;
        let qemu_arm = require_file(&runtime_dir, "qemu-arm")?;
        let backend = locate_qemu(&runtime_dir)?;

        Ok((
            Self {
                base_dir,
                nand,
                emmc,
                device_key,
                factory_loaded,
                installed_stamp,
                rootfs,
                update,
                maps,
                kernel,
                init,
                qemu_arm,
                runtime_dir,
                backend,
            },
            lock,
        ))
    }

    /// Stages a throwaway copy inside `slot_dir` using explicit QCOW2 overlays for `nand.img` and
    /// `emmc.img`, copies tiny metadata files, and verifies via [`bootloader::choose`] that the
    /// unit will boot directly into [`BootMode::Normal`] (failing immediately if firmware or maps
    /// do not match `installed-firmware.stamp`).
    pub(crate) fn stage(
        &self,
        slot_dir: &Path,
        watchdog: Watchdog,
        gpu: Gpu,
    ) -> Result<MachineConfig, Error> {
        let nand_overlay = slot_dir.join("nand.qcow2");
        let emmc_overlay = slot_dir.join("emmc.qcow2");
        nac_emu::qcow2::create_overlay(&nand_overlay, &self.nand).map_err(|source| Error::Io {
            what: format!("creating NAND QCOW2 overlay {}", nand_overlay.display()),
            source,
        })?;
        nac_emu::qcow2::create_overlay(&emmc_overlay, &self.emmc).map_err(|source| Error::Io {
            what: format!("creating eMMC QCOW2 overlay {}", emmc_overlay.display()),
            source,
        })?;

        for (src, name) in [
            (&self.device_key, "device-key.bin"),
            (&self.factory_loaded, "factory-loaded"),
            (&self.installed_stamp, "installed-firmware.stamp"),
        ] {
            let dst = slot_dir.join(name);
            fs::copy(src, &dst).map_err(|source| Error::Io {
                what: format!("copying {} to {}", src.display(), dst.display()),
                source,
            })?;
        }

        let run_dir = slot_dir.join("run");
        let mut config = MachineConfig::new(
            &self.kernel,
            &self.init,
            &self.qemu_arm,
            &self.rootfs,
            &nand_overlay,
            self.update.clone(),
            &run_dir,
        );
        config.nand_base = Some(self.nand.clone());
        config.device_key = slot_dir.join("device-key.bin");
        config.emmc =
            Emmc { image: emmc_overlay, base: Some(self.emmc.clone()), maps: self.maps.clone() };
        config.sound = Sound::Silent;
        config.gpu = gpu;
        config.ports = None;
        config.share = None;
        config.paused = false;
        config.boot_mode = None;
        config.vuc.watchdog = watchdog;
        config.payload =
            nac_emu::initramfs::collect_runtime_payload(&self.runtime_dir).map_err(|source| {
                Error::Io {
                    what: format!("loading runtime payload from {}", self.runtime_dir.display()),
                    source,
                }
            })?;

        let choice = bootloader::choose(&config).map_err(|source| Error::Io {
            what: format!("checking installed firmware in {}", self.base_dir.display()),
            source,
        })?;
        if choice.mode != BootMode::Normal {
            return Err(Error::Config(format!(
                "these firmware or map files aren't the ones installed on {} (bootloader chose \
                 {:?} instead of normal production boot)",
                self.base_dir.display(),
                choice.mode
            )));
        }
        Ok(config)
    }
}

/// Acquires a shared lock on `<base>/run/.lock` and checks on Windows that neither `emmc.img` nor
/// `nand.img` is open for writing elsewhere.
fn acquire_shared_base_lock(
    base_dir: &Path,
    run_lock: &Path,
    emmc: &Path,
    nand: &Path,
) -> Result<BaseLock, Error> {
    let file = File::open(run_lock).map_err(|source| Error::Io {
        what: format!("opening run lock {}", run_lock.display()),
        source,
    })?;
    match file.try_lock_shared() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(Error::BaseInUse { path: base_dir.to_owned() });
        }
        Err(TryLockError::Error(source)) => {
            return Err(Error::Io {
                what: format!("taking shared lock on {}", run_lock.display()),
                source,
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ (1): allow concurrent readers (other test units), reject writers.
        const FILE_SHARE_READ: u32 = 1;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        for image in [emmc, nand] {
            match File::options().read(true).share_mode(FILE_SHARE_READ).open(image) {
                Ok(_) => {}
                Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
                    return Err(Error::BaseInUse { path: base_dir.to_owned() });
                }
                Err(source) => {
                    return Err(Error::Io {
                        what: format!("checking write-lock on {}", image.display()),
                        source,
                    });
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (emmc, nand);
    }

    Ok(BaseLock(file))
}

fn require_file(dir: &Path, name: &str) -> Result<PathBuf, Error> {
    let path = dir.join(name);
    if path.is_file() {
        Ok(path)
    } else {
        Err(Error::MissingBase {
            path: dir.to_owned(),
            detail: format!("missing required file {name} in {}", dir.display()),
        })
    }
}

fn locate_qemu(runtime_dir: &Path) -> Result<QemuBackend, Error> {
    let qemu_dir = runtime_dir.join("qemu");
    let exe = format!("{QEMU_PROGRAM}{}", std::env::consts::EXE_SUFFIX);
    let bundled = qemu_dir.join(&exe);
    if bundled.is_file() {
        return Ok(QemuBackend::new(bundled));
    }
    if qemu_dir.exists() {
        return Err(Error::MissingBase {
            path: qemu_dir,
            detail: format!("bundled qemu/ folder is missing {exe}"),
        });
    }
    Ok(QemuBackend::new(QEMU_PROGRAM))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn fake_base(dir: &Path) {
        fs::create_dir_all(dir.join("firmware")).unwrap();
        fs::create_dir_all(dir.join("runtime")).unwrap();
        fs::create_dir_all(dir.join("run")).unwrap();
        fs::write(dir.join("run").join(".lock"), b"").unwrap();
        fs::write(dir.join("nand.img"), b"nand-data").unwrap();
        // Give emmc.img a GPT signature at sector 1 so bootloader::choose recognizes it.
        let mut emmc = vec![0u8; 1024];
        emmc[512..520].copy_from_slice(b"EFI PART");
        fs::write(dir.join("emmc.img"), emmc).unwrap();
        fs::write(dir.join("device-key.bin"), [0u8; 32]).unwrap();
        fs::write(dir.join("factory-loaded"), b"").unwrap();
        for (name, byte) in [
            ("rootfs.fsn", 1u8),
            ("tsw.fsn", 2u8),
            ("update-system.tar", 3u8),
            ("medium.img", 4u8),
            ("ResourceInstallation.tar.gz", 5u8),
        ] {
            fs::write(dir.join("firmware").join(name), vec![byte; 64]).unwrap();
        }
        for f in ["kernel", "nac-init", "qemu-arm"] {
            fs::write(dir.join("runtime").join(f), b"rt").unwrap();
        }
        let update = Update {
            test_software: dir.join("firmware/tsw.fsn"),
            system: dir.join("firmware/update-system.tar"),
            medium: dir.join("firmware/medium.img"),
            resources: dir.join("firmware/ResourceInstallation.tar.gz"),
        };
        let cfg = MachineConfig::new(
            dir.join("runtime/kernel"),
            dir.join("runtime/nac-init"),
            dir.join("runtime/qemu-arm"),
            dir.join("firmware/rootfs.fsn"),
            dir.join("nand.img"),
            update,
            dir.join("run"),
        );
        let installed = bootloader::Installed::of(&cfg).unwrap();
        bootloader::record_installed(&cfg, &installed).unwrap();
    }

    #[test]
    fn refuses_missing_base_missing_lock_and_mismatched_firmware() {
        let dir = std::env::temp_dir().join(format!("nac-testbed-base-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(matches!(PreparedBase::load(&dir, None, None), Err(Error::MissingBase { .. })));

        fake_base(&dir);
        // Removing run/.lock must be refused.
        fs::remove_file(dir.join("run/.lock")).unwrap();
        assert!(matches!(PreparedBase::load(&dir, None, None), Err(Error::MissingBase { .. })));
        fs::write(dir.join("run/.lock"), b"").unwrap();

        let (base, lock) = PreparedBase::load(&dir, None, None).unwrap();
        let slot = dir.join("slot-1");
        fs::create_dir_all(&slot).unwrap();
        let cfg = base.stage(&slot, Watchdog::Log, Gpu::Software).unwrap();
        assert_eq!(cfg.nand_base.as_deref(), Some(base.nand.as_path()));
        assert_eq!(cfg.emmc.base.as_deref(), Some(base.emmc.as_path()));
        assert_eq!(cfg.sound, Sound::Silent);
        assert_eq!(cfg.gpu, Gpu::Software);

        // Mismatched firmware fails immediately in stage() instead of booting an update.
        let mut f = File::options().append(true).open(dir.join("firmware/rootfs.fsn")).unwrap();
        f.write_all(b"changed").unwrap();
        drop(f);
        let err = base.stage(&dir.join("slot-2"), Watchdog::Log, Gpu::Software).unwrap_err();
        assert!(matches!(err, Error::Config(_)), "expected mismatch error, got {err:?}");

        drop(lock);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_lock_allows_concurrent_readers_and_refuses_exclusive_writer() {
        let dir = std::env::temp_dir().join(format!("nac-testbed-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fake_base(&dir);
        let lock_file =
            File::options().read(true).write(true).open(dir.join("run").join(".lock")).unwrap();

        lock_file.try_lock().unwrap();
        let err = PreparedBase::load(&dir, None, None).unwrap_err();
        assert!(matches!(err, Error::BaseInUse { .. }), "got {err:?}");
        lock_file.unlock().unwrap();
        drop(lock_file);

        let (_b1, l1) = PreparedBase::load(&dir, None, None).unwrap();
        let (_b2, l2) = PreparedBase::load(&dir, None, None).unwrap();
        drop((l1, l2));
        let _ = fs::remove_dir_all(&dir);
    }
}
