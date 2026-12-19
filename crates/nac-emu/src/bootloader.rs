//! The host as the unit's bootloader: the system each start of a machine boots.
//!
//! On the unit the bootloader picks the system from its strapping inputs and the operating mode
//! the early persistence holds, which `swl-manager` sets to software loading when it has found
//! an update (see [`nac_image::bootloader`]). The emulated unit's host has the update in hand,
//! so it decides from the machine itself: it starts the update system where the unit needs an
//! update, and the production system otherwise. Before its first update, a new unit is loaded in
//! the factory: the bootloader's factory loading, which starts the update system into the
//! factory's initial loading (see `nac-factory`), until the factory has succeeded. The unit
//! needs an update
//!
//! - when its eMMC is blank, as on a new unit: only the update partitions and fills it;
//! - when the production image the host gives it isn't the one the last completed update
//!   installed: a new firmware, or an update that didn't complete.
//!
//! The machine's [`record`](installed_record) of the installed image is written when the update
//! system announces that the update's steps completed (see [`nac_image::update::COMPLETE`]), its
//! [record](factory_record) of the factory loading when `ups-loader` reports its success; both are
//! forgotten with the NAND they describe. A start can also be forced into a system
//! ([`MachineConfig::boot_mode`]).
//!
//! Every start goes through here: the machine runs QEMU without rebooting, so a restart of the
//! guest returns to the host, which starts QEMU again with this start's choice and kernel
//! parameters. Next: the early persistence's operating mode (key `0x1200`), read from the NAND
//! image once the emulator reads NBA's raw partition, so an update the firmware itself asks for
//! is honoured as on the unit.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use nac_image::bootloader::BootMode;
use nac_image::emmc::SECTOR;
use nac_image::stamp::Stamp;

use crate::machine::MachineConfig;

/// The signature of a GPT header, in the disk's second sector.
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";

/// The file recording what the last completed update installed (its [`Installed`]), next to
/// the machine's NAND image. It is the authoritative record of the unit's firmware: the app's
/// record of installed media follows from it (it is written when the production system starts
/// after the update, which the host only starts once this record matches).
pub fn installed_record(config: &MachineConfig) -> PathBuf {
    config.nand.with_file_name("installed-firmware.stamp")
}

/// The file recording that the unit was loaded in the factory, next to the machine's NAND
/// image.
pub fn factory_record(config: &MachineConfig) -> PathBuf {
    config.nand.with_file_name("factory-loaded")
}

/// What an update installs on the unit, identified by a [`Stamp`] of each file it consumes:
/// the production and test software root filesystem images, the update system seed and the
/// update medium. Any of them changed, and the installed firmware is another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed(String);

impl Installed {
    /// The identity of the firmware `config` gives the machine.
    pub fn of(config: &MachineConfig) -> io::Result<Self> {
        let update = &config.update;
        let mut identity = String::new();
        for (name, path) in [
            ("rootfs", &config.rootfs),
            ("tsw", &update.test_software),
            ("update-system", &update.system),
            ("medium", &update.medium),
        ] {
            let stamp = Stamp::of(&mut File::open(path)?)?;
            identity.push_str(&format!("{name} {stamp}\n"));
        }
        Ok(Self(identity))
    }
}

/// The next start's system, and the firmware it was chosen for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub mode: BootMode,
    pub firmware: Installed,
}

/// The system the next start of the machine boots.
pub fn choose(config: &MachineConfig) -> io::Result<Choice> {
    let firmware = Installed::of(config)?;
    let mode = match config.boot_mode {
        Some(mode) => mode,
        None if !factory_record(config).exists() => BootMode::FactoryLoad,
        None => {
            let installed = fs::read_to_string(installed_record(config)).unwrap_or_default();
            if !holds_gpt(&config.emmc.image)? || installed != firmware.0 {
                BootMode::Update
            } else {
                BootMode::Normal
            }
        }
    };
    Ok(Choice { mode, firmware })
}

/// Records that the update installed `firmware`.
pub fn record_installed(config: &MachineConfig, firmware: &Installed) -> io::Result<()> {
    fs::write(installed_record(config), &firmware.0)
}

/// Records that the factory loaded the unit.
pub fn record_factory_loaded(config: &MachineConfig) -> io::Result<()> {
    fs::write(factory_record(config), "")
}

/// Forgets what was installed and that the unit was loaded, with the NAND that held it.
pub fn forget_installed(config: &MachineConfig) -> io::Result<()> {
    for record in [installed_record(config), factory_record(config)] {
        match fs::remove_file(record) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    Ok(())
}

/// Whether the disk image at `path` has a GPT; a missing image has none.
fn holds_gpt(path: &Path) -> io::Result<bool> {
    let mut image = match File::open(path) {
        Ok(image) => image,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    let mut signature = [0; 8];
    image.seek(SeekFrom::Start(SECTOR))?;
    match image.read_exact(&mut signature) {
        Ok(()) => Ok(&signature == GPT_SIGNATURE),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Update;

    fn machine(dir: &Path) -> MachineConfig {
        fs::create_dir_all(dir).unwrap();
        for (name, byte) in
            [("rootfs.fsn", 7), ("tsw.fsn", 6), ("update.tar", 5), ("medium.img", 4)]
        {
            fs::write(dir.join(name), vec![byte; 4096]).unwrap();
        }
        let update = Update {
            test_software: dir.join("tsw.fsn"),
            system: dir.join("update.tar"),
            medium: dir.join("medium.img"),
            resources: dir.join("resources.tar.gz"),
        };
        MachineConfig::new(
            "k",
            "i",
            "q",
            dir.join("rootfs.fsn"),
            dir.join("nand.img"),
            update,
            "run",
        )
    }

    fn partition(emmc: &Path) {
        let mut image = vec![0; 4 * SECTOR as usize];
        image[SECTOR as usize..SECTOR as usize + 8].copy_from_slice(GPT_SIGNATURE);
        fs::write(emmc, image).unwrap();
    }

    /// Records that the chosen update completed.
    fn complete(config: &MachineConfig) {
        record_installed(config, &choose(config).unwrap().firmware).unwrap();
    }

    #[test]
    fn a_new_unit_is_loaded_in_the_factory_then_updated() {
        let dir = std::env::temp_dir().join(format!("nac-emu-bootloader-{}", std::process::id()));
        let config = machine(&dir);
        let mode = |config: &MachineConfig| choose(config).unwrap().mode;
        assert_eq!(mode(&config), BootMode::FactoryLoad, "a new unit");
        record_factory_loaded(&config).unwrap();
        assert_eq!(mode(&config), BootMode::Update, "a loaded unit");

        partition(&config.emmc.image);
        assert_eq!(mode(&config), BootMode::Update, "nothing installed yet");
        complete(&config);
        assert_eq!(mode(&config), BootMode::Normal);

        for file in [&config.rootfs, &config.update.medium] {
            fs::write(file, vec![8; 4096]).unwrap();
            assert_eq!(mode(&config), BootMode::Update, "a new {}", file.display());
            complete(&config);
            assert_eq!(mode(&config), BootMode::Normal);
        }
        forget_installed(&config).unwrap();
        assert_eq!(mode(&config), BootMode::FactoryLoad, "a new NAND");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_forced_start() {
        let dir = std::env::temp_dir().join(format!("nac-emu-bootloader-f-{}", std::process::id()));
        let mut config = machine(&dir);
        config.boot_mode = Some(BootMode::Normal);
        assert_eq!(choose(&config).unwrap().mode, BootMode::Normal);
        fs::remove_dir_all(dir).unwrap();
    }
}
