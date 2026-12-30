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
//!   installed: a new firmware, or an update that didn't complete;
//! - when the map disk has been added, replaced or removed.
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

pub use nac_image::bootloader::BootMode;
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
/// update medium, followed by the optional map image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    firmware: [Stamp; 4],
    maps: Maps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Maps {
    None,
    Image(Stamp),
    Pending,
}

impl Installed {
    const COMPONENTS: [&'static str; 4] = ["rootfs", "tsw", "update-system", "medium"];

    /// The identity of the firmware and maps the machine is given.
    pub fn of(config: &MachineConfig) -> io::Result<Self> {
        let stamp = |path: &Path| Stamp::of(&mut File::open(path)?);
        let update = &config.update;
        let firmware = [
            stamp(&config.rootfs)?,
            stamp(&update.test_software)?,
            stamp(&update.system)?,
            stamp(&update.medium)?,
        ];
        let maps = match &config.emmc.maps {
            Some(path) => Maps::Image(stamp(path)?),
            None => Maps::None,
        };
        Ok(Self { firmware, maps })
    }

    fn parse(record: &str) -> Option<Self> {
        let mut lines = record.lines();
        let stamps = Self::COMPONENTS.map(|name| {
            let (component, stamp) = lines.next()?.split_once(' ')?;
            if component != name {
                return None;
            }
            Stamp::parse(stamp)
        });
        let [Some(rootfs), Some(tsw), Some(system), Some(medium)] = stamps else {
            return None;
        };
        let maps = match lines.next() {
            None => Maps::None,
            Some("maps pending") => Maps::Pending,
            Some(line) => Maps::Image(Stamp::parse(line.strip_prefix("maps ")?)?),
        };
        lines.next().is_none().then_some(Self { firmware: [rootfs, tsw, system, medium], maps })
    }

    fn record(&self) -> String {
        let mut text = String::new();
        for (name, stamp) in Self::COMPONENTS.into_iter().zip(self.firmware) {
            text.push_str(&format!("{name} {stamp}\n"));
        }
        match self.maps {
            Maps::None => {}
            Maps::Image(stamp) => text.push_str(&format!("maps {stamp}\n")),
            Maps::Pending => text.push_str("maps pending\n"),
        }
        text
    }

    /// The previous inventory only describes this machine if both disks and the
    /// firmware are still present. An unrecognised record cannot certify an install.
    fn installed_maps(&self, config: &MachineConfig) -> io::Result<Option<Maps>> {
        let emmc_raw = config.emmc.base.as_deref().unwrap_or(&config.emmc.image);
        if !config.nand.try_exists()? || !holds_gpt(emmc_raw)? {
            return Ok(None);
        }
        let text = match fs::read_to_string(installed_record(config)) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        Ok(Self::parse(&text).filter(|old| old.firmware == self.firmware).map(|old| old.maps))
    }
}

/// The next start's system, and the firmware it was chosen for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub mode: BootMode,
    pub firmware: Installed,
    /// Only the map inventory needs updating. Leave the firmware's datastore intact.
    pub firmware_installed: bool,
}

impl Choice {
    /// Invalidate the previous installation before a full update can touch the disk.
    pub(crate) fn prepare(&self, config: &MachineConfig) -> io::Result<()> {
        if self.mode == BootMode::Update && !self.firmware_installed {
            forget_firmware(config)?;
        }
        Ok(())
    }
}

/// The system the next start of the machine boots.
pub fn choose(config: &MachineConfig) -> io::Result<Choice> {
    let firmware = Installed::of(config)?;
    let (mode, firmware_installed) = match config.boot_mode {
        Some(mode) => (mode, false),
        None if !factory_record(config).try_exists()? => (BootMode::FactoryLoad, false),
        None => match firmware.installed_maps(config)? {
            None => (BootMode::Update, false),
            Some(maps) if maps == firmware.maps => (BootMode::Normal, false),
            Some(_) => (BootMode::Update, true),
        },
    };
    Ok(Choice { mode, firmware, firmware_installed })
}

/// Mark the map inventory as unsettled before opkg can remove the old map.
pub(crate) fn begin_map_update(config: &MachineConfig, firmware: &Installed) -> io::Result<()> {
    record_installed(config, &Installed { firmware: firmware.firmware, maps: Maps::Pending })
}

/// Record a complete installation or a pending change to the map inventory.
pub fn record_installed(config: &MachineConfig, firmware: &Installed) -> io::Result<()> {
    let path = installed_record(config);
    let temp = path.with_extension("tmp");
    fs::write(&temp, firmware.record())?;
    fs::rename(temp, path)
}

/// A full update can partition a blank disk and then fail. Its new GPT must never
/// make the old record valid again, even if the next boot requests the old maps.
fn forget_firmware(config: &MachineConfig) -> io::Result<()> {
    remove_record(installed_record(config))
}

fn remove_record(path: PathBuf) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Records that the factory loaded the unit.
pub fn record_factory_loaded(config: &MachineConfig) -> io::Result<()> {
    fs::write(factory_record(config), "")
}

/// Forgets what was installed and that the unit was loaded, with the NAND that held it.
pub fn forget_installed(config: &MachineConfig) -> io::Result<()> {
    forget_firmware(config)?;
    remove_record(factory_record(config))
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
        fs::write(dir.join("nand.img"), []).unwrap();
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
    fn the_record_round_trips_every_map_state_and_rejects_trailing_data() {
        let stamp = Stamp { size: 23, hash: 42 };
        for maps in [Maps::None, Maps::Image(stamp), Maps::Pending] {
            let installed = Installed { firmware: [stamp; 4], maps };
            let record = installed.record();
            assert_eq!(Installed::parse(&record), Some(installed));
            assert_eq!(Installed::parse(&(record + "maps broken\n")), None);
        }
    }

    #[test]
    fn partitioning_a_replacement_disk_does_not_restore_the_previous_install() {
        let dir = std::env::temp_dir().join(format!("nac-emu-replace-{}", std::process::id()));
        let mut config = machine(&dir);
        record_factory_loaded(&config).unwrap();
        partition(&config.emmc.image);
        complete(&config);
        fs::write(&config.emmc.image, []).unwrap();
        let blank = choose(&config).unwrap();
        assert_eq!(blank.mode, BootMode::Update);
        assert!(!blank.firmware_installed);
        blank.prepare(&config).unwrap();
        partition(&config.emmc.image);
        let maps = dir.join("maps.img");
        fs::write(&maps, [1]).unwrap();
        for image in [None, Some(maps)] {
            config.emmc.maps = image;
            let retry = choose(&config).unwrap();
            assert_eq!(retry.mode, BootMode::Update);
            assert!(!retry.firmware_installed);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changing_just_the_maps_updates_the_inventory_once() {
        let dir = std::env::temp_dir().join(format!("nac-emu-maps-{}", std::process::id()));
        let mut config = machine(&dir);
        record_factory_loaded(&config).unwrap();
        partition(&config.emmc.image);
        assert!(!choose(&config).unwrap().firmware_installed);
        complete(&config);
        let maps = dir.join("maps.img");
        config.emmc.maps = Some(maps.clone());
        for contents in [Some(1u8), Some(2), None] {
            if let Some(byte) = contents {
                fs::write(&maps, [byte]).unwrap();
            } else {
                config.emmc.maps = None;
            }
            assert_eq!(choose(&config).unwrap().mode, BootMode::Update);
            assert!(choose(&config).unwrap().firmware_installed);
            complete(&config);
            assert_eq!(choose(&config).unwrap().mode, BootMode::Normal);
        }
        fs::write(&config.emmc.image, []).unwrap();
        assert!(!choose(&config).unwrap().firmware_installed);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reverting_an_interrupted_map_update_still_checks_the_inventory() {
        let dir = std::env::temp_dir().join(format!("nac-emu-revert-{}", std::process::id()));
        let mut config = machine(&dir);
        record_factory_loaded(&config).unwrap();
        partition(&config.emmc.image);
        let maps = dir.join("maps.img");
        fs::write(&maps, [1]).unwrap();
        for original in [None, Some(maps.clone())] {
            config.emmc.maps = original.clone();
            complete(&config);
            config.emmc.maps = if original.is_none() { Some(maps.clone()) } else { None };
            let change = choose(&config).unwrap();
            assert!(change.firmware_installed);
            begin_map_update(&config, &change.firmware).unwrap();
            config.emmc.maps = original;
            let retry = choose(&config).unwrap();
            assert_eq!(retry.mode, BootMode::Update);
            assert!(retry.firmware_installed);
            complete(&config);
            assert_eq!(choose(&config).unwrap().mode, BootMode::Normal);
        }
        fs::write(installed_record(&config), [0xff]).unwrap();
        assert_eq!(choose(&config).unwrap_err().kind(), io::ErrorKind::InvalidData);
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
