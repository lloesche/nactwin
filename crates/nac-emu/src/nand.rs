//! The emulated NAND's disk image.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;

use nac_image::factory;
use nac_image::nand::{Chip, ImageError};

/// Makes sure `path` holds an image of the unit's NAND: creates it as a new unit's NAND is,
/// unless one exists, and checks an existing one. A new NAND is erased flash with what the
/// factory writes into the raw partition (the hardware info, see [`nac_image::factory`]); the
/// guest formats the UBI partition at its first boot.
///
/// Erased flash reads as 0xFF, so the image is written in full rather than created sparse; a
/// host does that in about a second, the emulated machine would take minutes. An existing
/// image is the unit's state and is never changed here; one the guest can't use (the
/// emulator's earlier format among them, see [`unusable`]) is refused with the reason.
pub(crate) fn prepare(path: &Path) -> io::Result<()> {
    prepare_chip(path, Chip::UNIT, |image| factory::provision(image, Chip::UNIT))
}

/// [`prepare`] for `chip`, with `factory` writing into a new, erased image.
fn prepare_chip(
    path: &Path,
    chip: Chip,
    factory: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    crate::image::create(path, |file| {
        let mut image = BufWriter::new(&mut *file);
        chip.write_erased_image(|piece| image.write_all(piece))?;
        image.flush()?;
        drop(image);
        factory(file)
    })?;
    match unusable_for(path, chip)? {
        Some(err) => Err(io::Error::new(io::ErrorKind::InvalidData, err)),
        None => Ok(()),
    }
}

/// Why the NAND image at `path` isn't one of the unit's chip, if it isn't: of the emulator's
/// earlier format, of another chip or no NAND image at all. `None` for a usable image, and
/// where there is no image yet.
pub fn unusable(path: &Path) -> io::Result<Option<ImageError>> {
    unusable_for(path, Chip::UNIT)
}

fn unusable_for(path: &Path, chip: Chip) -> io::Result<Option<ImageError>> {
    let mut image = match File::open(path) {
        Ok(image) => image,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    Ok(match Chip::read_image(&mut image)? {
        Ok(found) if found == chip => None,
        Ok(found) => Some(ImageError::OtherChip(found)),
        Err(err) => Some(err),
    })
}

/// Deletes the image, so that the machine's next start gives it a factory-fresh NAND:
/// everything the unit kept on it (settings, persistence, system state) is lost.
pub fn reset(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_the_nand_once_and_refuses_other_images() {
        const SMALL: Chip = Chip { page: 512, oob: 16, pages_per_block: 4, blocks: 8 };
        let dir = std::env::temp_dir().join(format!("nac-emu-nand-{}", std::process::id()));
        let path = dir.join("machine/nand.img");
        assert_eq!(unusable(&path).unwrap(), None);
        prepare_chip(&path, SMALL, |_| Ok(())).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), SMALL.image_size());
        assert_eq!(unusable_for(&path, SMALL).unwrap(), None);
        assert!(!dir.join("machine/nand.img.partial").exists());

        // An existing image is the unit's state: it is never touched.
        let mut image = File::options().write(true).open(&path).unwrap();
        image.write_all(b"UBI#").unwrap();
        drop(image);
        prepare_chip(&path, SMALL, |_| Ok(())).unwrap();
        assert_eq!(&fs::read(&path).unwrap()[..4], b"UBI#");
        assert_eq!(unusable(&path).unwrap(), Some(ImageError::OtherChip(SMALL)));
        assert!(prepare(&path).unwrap_err().to_string().contains("another chip"));

        // The earlier format: 1 GiB of data, no OOB, no descriptor.
        let earlier = dir.join("earlier.img");
        File::create(&earlier).unwrap().set_len(1 << 30).unwrap();
        assert_eq!(unusable(&earlier).unwrap(), Some(ImageError::EarlierFormat));
        let err = prepare(&earlier).unwrap_err();
        assert!(err.to_string().contains("earlier format"), "{err}");
        reset(&earlier).unwrap();
        assert!(!earlier.exists());
        reset(&earlier).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_new_nand_has_the_factorys_hardware_info() {
        use nac_iio::ImageId;
        use nac_iio::nba::{self, Map, Volume};
        use nac_image::nand::ImageFlash;

        // The unit's geometry, the raw partition's eraseblocks only.
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let dir = std::env::temp_dir().join(format!("nac-emu-factory-{}", std::process::id()));
        let path = dir.join("nand.img");
        prepare_chip(&path, chip, |image| factory::provision(image, chip)).unwrap();

        let mut image = File::open(&path).unwrap();
        let mut flash = ImageFlash::new(chip, &mut image);
        let map = Map::scan(&mut flash, chip.nba_layout(), Volume::UNIT).unwrap();
        let read = nba::read_image(&mut flash, chip.nba_layout(), &map, ImageId::HWINFO).unwrap();
        assert_eq!(read.map(|(header, _)| header.id), Some(ImageId::HWINFO));
        drop(image);
        fs::remove_dir_all(dir).unwrap();
    }
}
