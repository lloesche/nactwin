//! The emulated NAND's disk image.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;

use nac_image::factory;
use nac_image::nand::{Chip, ImageError};

/// Makes sure `path` holds an image of the unit's NAND: creates it as a new unit's NAND is,
/// unless one exists, checks an existing one, and idempotently fills in any missing factory state
/// on the raw partition (boot records, hardware info, secured container; see
/// [`nac_image::factory`]). The guest formats the UBI partition at its first boot.
///
/// Erased flash reads as 0xFF, so a new image is written in full rather than created sparse; a
/// host does that in about a second, the emulated machine would take minutes. An image the guest
/// can't use (the emulator's earlier format among them, see [`unusable`]) is refused before any
/// write.
pub(crate) fn prepare(path: &Path, options: factory::ProvisionOptions) -> io::Result<()> {
    prepare_chip(path, Chip::UNIT, |image| factory::provision(image, Chip::UNIT, options))
}

/// [`prepare`] for `chip`, with `factory` filling in missing factory state on both newly created
/// and existing usable images, returning `true` when it wrote to the image.
fn prepare_chip(
    path: &Path,
    chip: Chip,
    factory: impl FnOnce(&mut File) -> io::Result<bool>,
) -> io::Result<()> {
    let mut image = match File::options().read(true).write(true).open(path) {
        Ok(image) => image,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return crate::image::create(path, |file| {
                let mut writer = BufWriter::new(&mut *file);
                chip.write_erased_image(|piece| writer.write_all(piece))?;
                writer.flush()?;
                drop(writer);
                factory(file)?;
                Ok(())
            });
        }
        Err(err) => return Err(err),
    };
    if let Some(err) = unusable_for(&mut image, chip)? {
        return Err(io::Error::new(io::ErrorKind::InvalidData, err));
    }
    if factory(&mut image)? {
        image.sync_all()?;
    }
    Ok(())
}

/// Why the NAND image at `path` isn't one of the unit's chip, if it isn't: of the emulator's
/// earlier format, of another chip or no NAND image at all. `None` for a usable image, and
/// where there is no image yet.
pub fn unusable(path: &Path) -> io::Result<Option<ImageError>> {
    let mut image = match File::open(path) {
        Ok(image) => image,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    unusable_for(&mut image, Chip::UNIT)
}

fn unusable_for(image: &mut File, chip: Chip) -> io::Result<Option<ImageError>> {
    Ok(match Chip::read_image(image)? {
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
        prepare_chip(&path, SMALL, |_| Ok(false)).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), SMALL.image_size());
        assert_eq!(unusable_for(&mut File::open(&path).unwrap(), SMALL).unwrap(), None);
        assert!(!dir.join("machine/nand.img.partial").exists());

        // An existing image keeps its state when factory has nothing missing to fill in.
        let mut image = File::options().write(true).open(&path).unwrap();
        image.write_all(b"UBI#").unwrap();
        drop(image);
        prepare_chip(&path, SMALL, |_| Ok(false)).unwrap();
        assert_eq!(&fs::read(&path).unwrap()[..4], b"UBI#");
        assert_eq!(unusable(&path).unwrap(), Some(ImageError::OtherChip(SMALL)));
        assert!(
            prepare(&path, factory::ProvisionOptions::default())
                .unwrap_err()
                .to_string()
                .contains("another chip")
        );

        // The earlier format: 1 GiB of data, no OOB, no descriptor.
        let earlier = dir.join("earlier.img");
        File::create(&earlier).unwrap().set_len(1 << 30).unwrap();
        assert_eq!(unusable(&earlier).unwrap(), Some(ImageError::EarlierFormat));
        let err = prepare(&earlier, factory::ProvisionOptions::default()).unwrap_err();
        assert!(err.to_string().contains("earlier format"), "{err}");
        reset(&earlier).unwrap();
        assert!(!earlier.exists());
        reset(&earlier).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_new_nand_has_the_factorys_boot_records_hwinfo_and_secured_data() {
        use nac_iio::ImageId;
        use nac_iio::fcb;
        use nac_iio::nba::{self, Flash, Map, Volume};
        use nac_image::nand::ImageFlash;

        // The unit's geometry, the raw partition's eraseblocks only.
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let dir = std::env::temp_dir().join(format!("nac-emu-factory-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("nand.img");
        prepare_chip(&path, chip, |image| {
            factory::provision(image, chip, factory::ProvisionOptions::default())
        })
        .unwrap();

        let mut image = File::open(&path).unwrap();
        let mut flash = ImageFlash::new(chip, &mut image);
        let mut page = vec![0u8; chip.page as usize];
        flash.read_page(0, &mut page).unwrap();
        assert_eq!(fcb::verify_fcb_page(&page, chip.pages_per_block), Some((8, 8)));
        let map = Map::scan(&mut flash, chip.nba_layout(), Volume::UNIT).unwrap();
        let read_hwi =
            nba::read_image(&mut flash, chip.nba_layout(), &map, ImageId::HWINFO).unwrap();
        assert_eq!(read_hwi.map(|(header, _)| header.id), Some(ImageId::HWINFO));
        let read_sec =
            nba::read_image(&mut flash, chip.nba_layout(), &map, ImageId::SECURED).unwrap();
        assert_eq!(read_sec.map(|(header, _)| header.id), Some(ImageId::SECURED));
        drop(image);

        // Pre-existing NAND missing FCB/DBBT and SECURED gets them filled in idempotently.
        let legacy = dir.join("legacy.img");
        prepare_chip(&legacy, chip, |file| {
            let (leb, _) = nba::place(ImageId::HWINFO).unwrap();
            let header = nba::BlockHeader {
                peb: Volume::UNIT.usable().start,
                leb,
                sequence: 1,
                state_page: nba::HEADER_PAGES,
                update: 1,
            };
            let hwi = factory::hwinfo().image([0, 0, 0, 1], nac_iio::image::Writes::FIRST);
            nba::write_leb(&mut ImageFlash::new(chip, file), chip.nba_layout(), header, &hwi)?;
            Ok(true)
        })
        .unwrap();
        prepare_chip(&legacy, chip, |image| {
            factory::provision(image, chip, factory::ProvisionOptions::default())
        })
        .unwrap();
        let upgraded = fs::read(&legacy).unwrap();
        prepare_chip(&legacy, chip, |image| {
            factory::provision(image, chip, factory::ProvisionOptions::default())
        })
        .unwrap();
        assert_eq!(fs::read(&legacy).unwrap(), upgraded, "second prepare is a no-op");

        let mut image = File::open(&legacy).unwrap();
        let mut flash = ImageFlash::new(chip, &mut image);
        flash.read_page(0, &mut page).unwrap();
        assert_eq!(fcb::verify_fcb_page(&page, chip.pages_per_block), Some((8, 8)));
        let map = Map::scan(&mut flash, chip.nba_layout(), Volume::UNIT).unwrap();
        assert!(
            nba::read_image(&mut flash, chip.nba_layout(), &map, ImageId::HWINFO)
                .unwrap()
                .is_some()
        );
        assert!(
            nba::read_image(&mut flash, chip.nba_layout(), &map, ImageId::SECURED)
                .unwrap()
                .is_some()
        );
        drop(image);
        fs::remove_dir_all(dir).unwrap();
    }
}
