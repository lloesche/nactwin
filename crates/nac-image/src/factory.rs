//! What the factory gives a new unit before its first start: the i.MX6 NAND boot control blocks
//! (FCB and DBBT), the hardware info, and the secured persistence container (vehicle brand and
//! display luminance coding), written on the NAND's raw partition in the firmware's formats (see
//! docs/imageio.md).
//!
//! [`provision`] fills in only what is missing, so running it at every machine prepare brings
//! both newly created and pre-existing NAND images up to date idempotently without overwriting
//! state the firmware or user already wrote.

#[cfg(feature = "language")]
mod language;
#[cfg(feature = "language")]
pub use language::vehicle_calibration;

use std::io::{self, Read, Seek, Write};

use nac_iio::fcb;
use nac_iio::hwinfo::{HwInfo, key};
use nac_iio::image::{ImageId, Writes};
use nac_iio::nba;
use nac_iio::secured::{Secured, key as secured_key};

use crate::nand::{Chip, ImageFlash};

/// The hardware info of the emulated unit: a production Wave 2 board, as `csr_chip_power`
/// tells boards apart, with addresses of its own.
pub fn hwinfo() -> HwInfo {
    // The connectivity board's configuration, as csr_chip_power reads it:
    let mut conn_config = [0u8; 32];
    // byte 0 is not read; it is 1, as the other keys start with their format version 1;
    conn_config[0] = 1;
    // byte 1 is the board type: 3 is Wave 2;
    conn_config[1] = 3;
    // byte 2 is the sub-variant: 0 is the board with a CSR 9300 chip;
    // byte 3 is the Wi-Fi crystal trim: 0 selects the board's default (70);
    // the remaining bytes are reserved and stay 0.
    HwInfo::new()
        // The machine id is the serial's ASCII in hex, so it is the unit's for good.
        .with(key::SERIAL_NUMBER_DEVICE, b"NACTWIN000000001")
        // Unicast addresses, valid in either byte order the firmware may read them in: the
        // Bluetooth address locally administered (0x02 at both ends); the Wi-Fi address a
        // universal one, as CSR's Wi-Fi SME refuses a locally administered one: from the block
        // for documentation (RFC 7042, 00:00:5E:00:53:xx), least significant byte first.
        .with(key::BT_MACADDR, &[0x02, 0x4e, 0x41, 0x43, 0x01, 0x02])
        .with(key::WIFI_MACADDR, &[0x10, 0x53, 0x00, 0x5e, 0x00, 0x00])
        .with(key::CONN_CONFIG, &conn_config)
        .with(key::DIRANA_HERO_CONFIG, &dirana_hero_config())
        // Format version 1, no DAB module: the emulator has none.
        .with(key::DAB, &[1, 0, 0])
}

/// The secured persistence keys of the emulated Citroën NAC Wave 2 unit:
///
/// - brand coding `1` selects Citroën (whose HMI universe is `Essentiel`);
/// - single-display coding `0` matches the firmware update's factory default;
/// - daylight luminance `8` matches the display manager's compiled nominal default and the
///   firmware update's default for the local luminosity key;
/// - darkness and daylight offsets `4` encode a zero offset under the display manager's
///   4-biased signed encoding (`value - 4`).
pub fn secured() -> Secured {
    Secured::new()
        .with(secured_key::BRAND_CFG, &[1])
        .with(secured_key::SECOND_DISPLAY, &[0])
        .with(secured_key::LUMINOSITY_DAYLIGHT, &[8])
        .with(secured_key::LUM_OFFSET_DARKNESS, &[4])
        .with(secured_key::LUM_OFFSET_DAYLIGHT, &[4])
}

/// The radio's tuner, as `brsCore` reads it: format version 2 (33 bytes), two antennas for phase
/// diversity, the gain/control fields 0, and its GPIOs and tuner interrupts unused (`0xFF`: the
/// tuner is polled). The chip type (byte 1) is only logged; the chip identifies itself.
fn dirana_hero_config() -> [u8; 33] {
    const UNUSED: u8 = 0xff;
    let mut config = [0u8; 33];
    config[0] = 2; // format version
    config[6] = 2; // antennas
    config[10] = UNUSED; // agpio1, agpio2
    config[11] = UNUSED;
    config[13..15].copy_from_slice(&[UNUSED; 2]); // first interrupt: bank, pin
    config[16..18].copy_from_slice(&[UNUSED; 2]); // second interrupt: bank, pin
    config
}

/// The hardware info's image, as the image I/O library leaves it after writing it once.
fn hwinfo_image() -> Vec<u8> {
    hwinfo().image([0, 0, 0, 1], Writes::FIRST)
}

/// The secured container's image, as the image I/O library leaves it after writing it once.
fn secured_image() -> Vec<u8> {
    secured().image(Writes::FIRST)
}

/// Ensures `image` (an image of `chip`, with at least the raw partition's eraseblocks) carries
/// what the factory puts on a new unit's raw partition, filling in only what is missing:
///
/// - the i.MX6 FCB copies in PEBs `0..4`, only if all four PEBs are erased;
/// - the empty DBBT copies in PEBs `4..8`, only if all four PEBs are erased;
/// - the hardware info (`0x0606`) and secured container (`0x0636`) in NBA's volume, each only if
///   neither its standard nor its alternative LEB is already mapped.
///
/// Returns `Ok(true)` if any bytes were written, or `Ok(false)` when everything was already
/// present (so running this again on an already-provisioned image writes nothing).
pub fn provision(image: &mut (impl Read + Write + Seek), chip: Chip) -> io::Result<bool> {
    let volume = nba::Volume::UNIT;
    let layout = chip.nba_layout();
    if layout != nba::Layout::UNIT || chip.blocks < volume.usable().end {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a chip like the unit's"));
    }
    let mut flash = ImageFlash::new(chip, image);
    let mut wrote = false;

    if all_erased(&mut flash, layout, fcb::FCB_PEBS)? {
        let page = fcb::encode_fcb_page(layout);
        fcb::write_copies(&mut flash, layout, fcb::FCB_PEBS, &page)?;
        wrote = true;
    }
    if all_erased(&mut flash, layout, fcb::DBBT_PEBS)? {
        let page = fcb::encode_empty_dbbt_page(layout.page);
        fcb::write_copies(&mut flash, layout, fcb::DBBT_PEBS, &page)?;
        wrote = true;
    }

    let map = nba::Map::scan(&mut flash, layout, volume)?;
    let mut alloc = BlockAllocator::new(layout, volume, &map);
    wrote |= alloc.ensure_image(&mut flash, ImageId::HWINFO, &hwinfo_image())?;
    wrote |= alloc.ensure_image(&mut flash, ImageId::SECURED, &secured_image())?;
    Ok(wrote)
}

struct BlockAllocator<'a> {
    layout: nba::Layout,
    map: &'a nba::Map,
    pebs: core::ops::Range<u32>,
    max_sequence: u32,
}

impl<'a> BlockAllocator<'a> {
    fn new(layout: nba::Layout, volume: nba::Volume, map: &'a nba::Map) -> Self {
        Self { layout, map, pebs: volume.usable(), max_sequence: map.max_sequence() }
    }

    fn ensure_image(
        &mut self,
        flash: &mut impl nba::FlashWrite<Error = io::Error>,
        id: ImageId,
        bytes: &[u8],
    ) -> io::Result<bool> {
        let (leb, _) = nba::place(id).expect("factory image has a place in the flash table");
        let alt_mapped =
            id.pair().and_then(nba::place).is_some_and(|(alt, _)| self.map.peb(alt).is_some());
        if self.map.peb(leb).is_some() || alt_mapped {
            return Ok(false);
        }
        let peb = self.next_erased_peb(flash)?;
        let sequence = self.max_sequence.checked_add(1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "NBA sequence counter exhausted")
        })?;
        let header =
            nba::BlockHeader { peb, leb, sequence, state_page: nba::HEADER_PAGES, update: 1 };
        nba::write_leb(flash, self.layout, header, bytes)?;
        self.max_sequence = sequence;
        Ok(true)
    }

    fn next_erased_peb(
        &mut self,
        flash: &mut impl nba::Flash<Error = io::Error>,
    ) -> io::Result<u32> {
        for peb in &mut self.pebs {
            if nba::is_peb_erased(flash, self.layout, peb)? {
                return Ok(peb);
            }
        }
        Err(io::Error::new(io::ErrorKind::StorageFull, "no erased PEB in NBA volume"))
    }
}

fn all_erased(
    flash: &mut impl nba::Flash<Error = io::Error>,
    layout: nba::Layout,
    pebs: core::ops::Range<u32>,
) -> io::Result<bool> {
    for peb in pebs {
        if !nba::is_peb_erased(flash, layout, peb)? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use nac_iio::exchange;
    use nac_iio::image::{Header, Kind};
    use nac_iio::nba::{Flash, Layout, Map, Volume};

    use super::*;

    fn erased_raw_partition(chip: Chip) -> Cursor<Vec<u8>> {
        let mut image = Vec::new();
        chip.write_erased_image(|piece| {
            image.extend_from_slice(piece);
            Ok(())
        })
        .unwrap();
        Cursor::new(image)
    }

    #[test]
    fn the_unit_is_a_production_wave2_board() {
        let info = hwinfo();
        let conn = info.get(key::CONN_CONFIG).unwrap();
        // csr_chip_power: board type 3 (byte 1) is Wave 2, sub-variant (byte 2) 1 would be a
        // board without the 9300.
        assert_eq!((conn.len(), conn[1], conn[2]), (32, 3, 0));
        let local: fn(&[u8]) -> bool = |mac| mac[0] & 0x02 != 0 && mac[5] & 0x02 != 0;
        let universal: fn(&[u8]) -> bool = |mac| mac[0] & 0x02 == 0 && mac[5] & 0x02 == 0;
        for (key, administered) in [(key::BT_MACADDR, local), (key::WIFI_MACADDR, universal)] {
            let mac = info.get(key).unwrap();
            assert_eq!(mac.len(), 6);
            assert!(administered(mac), "{key:#06x}");
            assert!(mac[0] & 0x01 == 0 && mac[5] & 0x01 == 0, "unicast");
        }
        let serial = info.get(key::SERIAL_NUMBER_DEVICE).unwrap();
        assert!(serial.len() <= 16 && serial.is_ascii());
    }

    #[test]
    fn the_unit_is_coded_as_a_citroen_with_valid_luminance_defaults() {
        let sec = secured();
        assert_eq!(sec.get(secured_key::BRAND_CFG), Some(&[1][..]));
        assert_eq!(sec.get(secured_key::SECOND_DISPLAY), Some(&[0][..]));
        assert_eq!(sec.get(secured_key::LUMINOSITY_DAYLIGHT), Some(&[8][..]));
        assert_eq!(sec.get(secured_key::LUM_OFFSET_DARKNESS), Some(&[4][..]));
        assert_eq!(sec.get(secured_key::LUM_OFFSET_DAYLIGHT), Some(&[4][..]));

        let image = secured_image();
        let header = Header::of(&image).unwrap();
        assert_eq!(
            (header.id, header.kind, header.writes),
            (ImageId::SECURED, Kind::Fli, Writes::FIRST)
        );
        assert_eq!(Secured::parse(&image[64..]), Some(sec));
    }

    #[test]
    fn the_factory_image_is_the_hardware_info() {
        let image = hwinfo_image();
        let header = Header::of(&image).unwrap();
        assert_eq!((header.id, header.kind), (ImageId::HWINFO, Kind::Fli));
        assert_eq!(HwInfo::parse(&image[64..]), Some(hwinfo()));
    }

    #[test]
    fn a_new_unit_has_boot_records_hwinfo_and_secured_data() {
        // The raw partition's eraseblocks of a chip like the unit's, but only as many as the
        // volume needs.
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let mut image = erased_raw_partition(chip);
        assert!(provision(&mut image, chip).unwrap());
        let after_first = image.get_ref().clone();

        // Provisioning again changes nothing.
        assert!(!provision(&mut image, chip).unwrap());
        assert_eq!(image.get_ref(), &after_first);

        let mut flash = ImageFlash::new(chip, &mut image);
        let mut page = vec![0u8; Layout::UNIT.page];
        for peb in fcb::FCB_PEBS {
            flash.read_page(Layout::UNIT.first_page(peb), &mut page).unwrap();
            assert_eq!(fcb::verify_fcb_page(&page, Layout::UNIT.pages_per_block), Some((8, 8)));
        }
        for peb in fcb::DBBT_PEBS {
            flash.read_page(Layout::UNIT.first_page(peb), &mut page).unwrap();
            assert!(fcb::verify_dbbt_page(&page));
        }

        let map = Map::scan(&mut flash, Layout::UNIT, Volume::UNIT).unwrap();
        let (hwi_hdr, hwi_bytes) =
            nba::read_image(&mut flash, Layout::UNIT, &map, ImageId::HWINFO).unwrap().unwrap();
        assert_eq!(
            (hwi_hdr.id, hwi_hdr.kind, hwi_hdr.writes),
            (ImageId::HWINFO, Kind::Fli, Writes::FIRST)
        );
        assert_eq!(HwInfo::parse(&hwi_bytes[64..]), Some(hwinfo()));

        let (sec_hdr, sec_bytes) =
            nba::read_image(&mut flash, Layout::UNIT, &map, ImageId::SECURED).unwrap().unwrap();
        assert_eq!(
            (sec_hdr.id, sec_hdr.kind, sec_hdr.writes),
            (ImageId::SECURED, Kind::Fli, Writes::FIRST)
        );
        assert_eq!(Secured::parse(&sec_bytes[64..]), Some(secured()));

        // The bootloader's exchange reader picks up both images automatically.
        let cached = exchange::read(&mut flash, Layout::UNIT, &map).unwrap();
        let names: Vec<_> = cached.iter().map(|(c, _)| c.name()).collect();
        assert_eq!(names, ["iio_0636", "iio_0606"]);

        let small = Chip { blocks: 95, ..chip };
        assert!(provision(&mut Cursor::new(Vec::new()), small).is_err(), "too small");
    }

    #[test]
    fn existing_unit_gets_missing_state_without_clobbering_existing_blocks() {
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let mut image = erased_raw_partition(chip);

        // Simulate a pre-existing NAND: only HWINFO in PEB 16 (seq 1) and another LEB in PEB 17
        // (seq 5), no FCB/DBBT, no SECURED container.
        {
            let mut flash = ImageFlash::new(chip, &mut image);
            let (hwi_leb, _) = nba::place(ImageId::HWINFO).unwrap();
            nba::write_leb(
                &mut flash,
                Layout::UNIT,
                nba::BlockHeader {
                    peb: 16,
                    leb: hwi_leb,
                    sequence: 1,
                    state_page: nba::HEADER_PAGES,
                    update: 1,
                },
                &hwinfo_image(),
            )
            .unwrap();
            nba::write_leb(
                &mut flash,
                Layout::UNIT,
                nba::BlockHeader {
                    peb: 17,
                    leb: 14, // e.g. emergency data
                    sequence: 5,
                    state_page: nba::HEADER_PAGES,
                    update: 1,
                },
                b"existing-vlow-block",
            )
            .unwrap();
        }

        provision(&mut image, chip).unwrap();
        let mut flash = ImageFlash::new(chip, &mut image);
        let map = Map::scan(&mut flash, Layout::UNIT, Volume::UNIT).unwrap();

        // Existing blocks stayed in place; SECURED landed in the next erased PEB (18) with seq 6.
        assert_eq!(map.peb(3), Some(16));
        assert_eq!(map.peb(14), Some(17));
        assert_eq!(map.peb(5), Some(18));
        assert_eq!(map.max_sequence(), 6);
        let vlow = nba::read_leb(&mut flash, Layout::UNIT, 17).unwrap();
        assert!(vlow.starts_with(b"existing-vlow-block"));
        let (_, sec_bytes) =
            nba::read_image(&mut flash, Layout::UNIT, &map, ImageId::SECURED).unwrap().unwrap();
        assert_eq!(Secured::parse(&sec_bytes[64..]), Some(secured()));

        // Existing custom SECURED (even under SECURED_ALT) and non-erased FCB blocks are untouched.
        let mut custom = erased_raw_partition(chip);
        let custom_sec = Secured::new().with(secured_key::BRAND_CFG, &[2]); // DS
        let custom_alt = nac_iio::image::fli(
            ImageId::SECURED_ALT,
            nac_iio::secured::FLI_VERSION,
            Writes::FIRST,
            &custom_sec.container(),
        );
        {
            let mut flash = ImageFlash::new(chip, &mut custom);
            let mut marker = vec![0xffu8; Layout::UNIT.page];
            marker[..4].copy_from_slice(b"KEEP");
            nac_iio::nba::FlashWrite::program_page(&mut flash, 0, &marker).unwrap();
            let (alt_leb, _) = nba::place(ImageId::SECURED_ALT).unwrap();
            nba::write_leb(
                &mut flash,
                Layout::UNIT,
                nba::BlockHeader {
                    peb: 16,
                    leb: alt_leb,
                    sequence: 3,
                    state_page: nba::HEADER_PAGES,
                    update: 1,
                },
                &custom_alt,
            )
            .unwrap();
        }
        provision(&mut custom, chip).unwrap();
        let mut flash = ImageFlash::new(chip, &mut custom);
        let mut page0 = vec![0u8; Layout::UNIT.page];
        flash.read_page(0, &mut page0).unwrap();
        assert_eq!(&page0[..4], b"KEEP", "non-erased FCB area was not overwritten");
        let map = Map::scan(&mut flash, Layout::UNIT, Volume::UNIT).unwrap();
        assert_eq!(map.peb(5), None, "existing SECURED_ALT prevented writing SECURED");
        let (_, read_alt) =
            nba::read_image(&mut flash, Layout::UNIT, &map, ImageId::SECURED_ALT).unwrap().unwrap();
        assert_eq!(Secured::parse(&read_alt[64..]), Some(custom_sec));

        // A mapped LEB with unparseable payload is owned by NBA and must not leak erased PEBs.
        let mut mapped = erased_raw_partition(chip);
        {
            let mut flash = ImageFlash::new(chip, &mut mapped);
            let (sec_leb, _) = nba::place(ImageId::SECURED).unwrap();
            nba::write_leb(
                &mut flash,
                Layout::UNIT,
                nba::BlockHeader {
                    peb: 16,
                    leb: sec_leb,
                    sequence: 1,
                    state_page: nba::HEADER_PAGES,
                    update: 2,
                },
                b"not-an-fli-image",
            )
            .unwrap();
        }
        assert!(provision(&mut mapped, chip).unwrap());
        let snapshot = mapped.get_ref().clone();
        assert!(!provision(&mut mapped, chip).unwrap());
        assert_eq!(mapped.get_ref(), &snapshot, "mapped LEB never leaks PEBs on repeat provision");
    }
}
