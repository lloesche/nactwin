//! The navigation's map data, and how the emulated unit gets it.
//!
//! Maps come in an update of their own (`map-<region>`, from TomTom; see
//! `docs/firmware-update.md`). On the unit, its script hands the map packages to the navigation
//! (`LOAD_ECU_BLOCK com.tomtom.swl.IMapModuleLoader`): GenKit verifies them and unpacks them
//! into its map folder on the eMMC's read-only datastore, which it remounts writable for that,
//! and links `current` to the installed map; the update's small `.ipk` adds the map's version
//! markers next to the map folder. The navigation then reads everything below
//! `/media/datastore/nav` (GenKit's `map_base_path`, `poi_base_path`).
//!
//! The emulator gives the unit that navigation folder as its own read-only filesystem: the host
//! builds an ext2 image of the folder as the unit has it after the update (`nac-firmware`'s
//! `extract_maps`, image named by [`image_file_name`]), `nac-emu` attaches it as a read-only
//! disk ([`crate::boot::MAPS_DISK_SERIAL`]), and the emulation overlay mounts it over the
//! datastore's own, empty navigation folder ([`MOUNT_POINT`]) once the firmware has mounted
//! the datastore. Nothing is copied in the guest: a first boot with maps is as quick as any.
//!
//! The image's root is the navigation folder:
//!
//! ```text
//! map/<package dir>/                   the unpacked map package (`package.id`, its signature
//!                                      list, `<package>_data/<region>/…` with the databases)
//! map/current -> /media/datastore/nav/map/<package dir>/<package>_data/<region>
//! <region>-<version>, map_date_<date>  the version markers of the update's `.ipk`
//! .map.ipk, .map-version               the package and its identity for the update system
//! ```

use crate::emmc::DATASTORE;
use crate::stamp::versioned_file_name;

/// The navigation folder below the read-only datastore's mount point.
const NAV_FOLDER: &str = "media/datastore/nav";

/// Where the firmware's navigation finds its data (through the `/media/datastore` link).
pub const NAV_DIR: &str = "/media/datastore/nav";

/// Where the emulator mounts the map image: the navigation folder on the read-only datastore.
/// (On the unit, a map update installs the maps into that folder on the eMMC itself.)
pub fn mount_point() -> String {
    format!("{DATASTORE}/{NAV_FOLDER}")
}

/// The map folder in the image (GenKit's `map_base_path`, relative to [`NAV_DIR`]).
pub const MAP_DIR: &str = "map";

/// The original marker package, for the update system to register with opkg.
pub const MARKER_PACKAGE: &str = ".map.ipk";

/// The package name and version from its control file, one line for the update program.
pub const MARKER_VERSION: &str = ".map-version";

/// The link to the map in use, in the image.
pub const CURRENT_LINK: &str = "map/current";

/// The name udev gives the map image's disk in `/dev`.
pub const DEVICE_NAME: &str = "nac-maps";

/// How a map image's file name starts, and its extension.
const IMAGE_PREFIX: &str = "maps-";
const IMAGE_EXTENSION: &str = "img";

/// The version of how the image is made (layout, what is kept of each entry); with the map
/// update's media id it makes the [`image_file_name`].
const IMAGE_FORMAT: u32 = 3;

/// The image's file name, `maps-<media id>-<hash>.img`: the hash covers [`IMAGE_FORMAT`], so an
/// image made another way is never taken for this one.
pub fn image_file_name(media_id: &str) -> String {
    let readable: String =
        media_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let definition: [&[u8]; 2] = [&IMAGE_FORMAT.to_le_bytes(), media_id.as_bytes()];
    versioned_file_name(&format!("{IMAGE_PREFIX}{readable}"), &definition, IMAGE_EXTENSION)
}

/// Whether `name` is a map image's file name, of any map update and definition
/// (`maps-….img`), or that of the temporary file of an image's write cut short
/// (`maps-….partial`): what can be in the maps' cache besides the image in use.
pub fn is_image_file(name: &str) -> bool {
    name.starts_with(IMAGE_PREFIX)
        && (name.ends_with(&format!(".{IMAGE_EXTENSION}")) || name.ends_with(".partial"))
}

/// The folder the navigation unpacks a map package into: its id (the package's `package.id`)
/// with only the letters and digits, as GenKit names it.
pub fn package_dir(package_id: &str) -> String {
    package_id.chars().filter(char::is_ascii_alphanumeric).collect()
}

/// Where `current` points for a map whose databases are at `map_path`, relative to
/// [`MAP_DIR`]: the absolute path the navigation sees.
pub fn current_target(map_path: &str) -> String {
    format!("{NAV_DIR}/{MAP_DIR}/{map_path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_covers_the_datastores_navigation_folder() {
        assert_eq!(mount_point(), "/mnt/mmc_ovip/media/datastore/nav");
    }

    #[test]
    fn package_folders_are_named_as_the_navigation_names_them() {
        assert_eq!(
            package_dir("01580a3f-0ba2-4bf6-b13e-ba5fa038d702"),
            "01580a3f0ba24bf6b13eba5fa038d702"
        );
        assert_eq!(
            current_target("0158/0158_1_arm_data/Europe"),
            "/media/datastore/nav/map/0158/0158_1_arm_data/Europe"
        );
    }

    #[test]
    fn image_names_follow_media_and_format() {
        let name = image_file_name("002315011730118165");
        assert!(name.starts_with("maps-002315011730118165-") && name.ends_with(".img"), "{name}");
        assert_ne!(name, image_file_name("002315011730118166"));
        assert_eq!(image_file_name("a/b").split('-').nth(1), Some("a_b"));
    }

    #[test]
    fn image_files_are_told_by_their_names() {
        let name = image_file_name("0023");
        assert!(is_image_file(&name));
        assert!(is_image_file(&format!("{name}.1234-0.partial")));
        assert!(is_image_file("maps-0024-0000000a.img"));
        assert!(!is_image_file("medium-0000000a.img"));
        assert!(!is_image_file("maps-notes.txt"));
    }
}
