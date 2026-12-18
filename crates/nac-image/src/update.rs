//! The firmware update, as the unit goes through it and as the emulated unit does.
//!
//! On the unit, the production system's `swl-manager` finds an update medium, sets the boot
//! mode to software loading and restarts. The bootloader then boots the update system: the
//! kernel image [`UPDATE_SYSTEM_IMAGE`] (`swl-kernel.nbx`), whose initramfs (`core-image-swl`)
//! is a complete system of its own, with systemd, the persistence, opkg and `swl-manager`. It
//! partitions a blank eMMC (see [`crate::emmc`]), installs the update's fragments (the root
//! filesystem images into their UBI volumes among them, see [`crate::volumes`]), the datastore
//! onto the eMMC and the packages (see [`crate::medium`]), the production root filesystem
//! unmounted; then it sets the boot mode back and restarts into the production system.
//!
//! The emulated unit goes through the same: the host plays the bootloader (see
//! [`crate::bootloader`]) and starts the update system where the unit would: on a new unit (its
//! eMMC blank), with a new firmware, and again after an update that didn't complete. In an
//! update start, `nac-init` installs the images the host gives it into their volumes, as the
//! update's image steps do, unpacks the update system from the *update system seed* (a tar
//! archive named by [`seed_file_name`], attached as
//! [`crate::boot::UPDATE_SYSTEM_DISK_SERIAL`]) into a tmpfs, adds the emulation's changes (see
//! [`crate::emulation::update_system`]) and starts its systemd. The update system partitions
//! the eMMC itself and runs the update's file steps from the update medium; when they complete,
//! it says so on the console ([`COMPLETE`]) and restarts, and the host starts the production
//! system. When one fails, it says so ([`FAILED`]) and stops: the host ends the machine.

use crate::stamp::versioned_file_name;

/// The bootloader's image id of the update system's kernel, `swl-kernel.nbx`.
pub const UPDATE_SYSTEM_IMAGE: u16 = 0x060B;

/// The line the update system prints on the console when the update's steps have completed,
/// before it restarts: the host's sign that the update is installed.
pub const COMPLETE: &str = "nac-emu: the update is complete";

/// The start of the line the update system prints on the console when the update failed,
/// followed by what failed.
pub const FAILED: &str = "nac-emu: the update failed: ";

/// The version of how the update system seed is made; part of its [`seed_file_name`].
const SEED_FORMAT: u32 = 1;

/// The update system seed's file name, `update-system-<hash>.tar`.
pub fn seed_file_name() -> String {
    let definition: [&[u8]; 3] =
        [b"update-system", &SEED_FORMAT.to_le_bytes(), &UPDATE_SYSTEM_IMAGE.to_le_bytes()];
    versioned_file_name("update-system", &definition, "tar")
}

/// The system a boot starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    Production,
    /// The update system, installing an update.
    Update,
    /// The update system, in the factory's initial loading.
    FactoryLoading,
}

/// How `nac-init` announces the system it starts on the console, followed by
/// [`System::name`]; the host reads it there.
pub const ANNOUNCEMENT: &str = "nac-init: booting ";

impl System {
    const ALL: [System; 3] = [System::Production, System::Update, System::FactoryLoading];

    pub fn name(self) -> &'static str {
        match self {
            System::Production => "the production system",
            System::Update => "the update system",
            System::FactoryLoading => "the update system for the factory's initial loading",
        }
    }

    /// Whether the system is the update kernel's: its initramfs is the system.
    pub fn is_update_system(self) -> bool {
        matches!(self, System::Update | System::FactoryLoading)
    }

    /// The system a console line announces, if it is `nac-init`'s announcement.
    pub fn announced(line: &str) -> Option<System> {
        let name = line.trim_end().split_once(ANNOUNCEMENT)?.1;
        System::ALL.into_iter().find(|system| system.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcements_name_the_system() {
        for system in System::ALL {
            let line = format!("{ANNOUNCEMENT}{}\r\n", system.name());
            assert_eq!(System::announced(&line), Some(system));
        }
        assert_eq!(System::announced("nac-init: booting the moon"), None);
        assert_eq!(System::announced("[   1.0] random text"), None);
    }

    #[test]
    fn the_seeds_name_follows_its_definition() {
        let name = seed_file_name();
        assert!(name.starts_with("update-system-") && name.ends_with(".tar"), "{name}");
    }
}
