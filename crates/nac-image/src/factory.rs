//! What the factory gives a new unit before its first start: the i.MX6 NAND boot control blocks
//! (FCB and DBBT), the hardware info, and the secured persistence container (vehicle brand and
//! display luminance coding), written on the NAND's raw partition in the firmware's formats (see
//! docs/imageio.md).
//!
//! [`provision`] fills in missing boot records, hardware info keys and secured coding
//! idempotently on both newly created and pre-existing NAND images, and synchronises
//! `MMS_VIDEO_ENABLED` in hardware info to [`ProvisionOptions::usb_video`] without overwriting any
//! other state the firmware or user already wrote.

#[cfg(feature = "calibration")]
mod calibration;
#[cfg(feature = "calibration")]
pub mod catalog;
#[cfg(feature = "calibration")]
mod coding;
#[cfg(feature = "calibration")]
pub use calibration::vehicle_calibration;
#[cfg(feature = "calibration")]
pub use catalog::{CodingGroup, CodingKeyInfo, EvidenceSource, KeyScope, ValueKind};
#[cfg(feature = "calibration")]
pub use coding::{Catalogue, Coding, CodingEntry, CodingReport};

use std::io::{self, Read, Seek, Write};

use nac_iio::fcb;
use nac_iio::hwinfo::{HwInfo, key};
use nac_iio::image::{ImageId, Writes};
use nac_iio::nba;
use nac_iio::secured::{Secured, key as secured_key};

use crate::nand::{Chip, ImageFlash};

/// Host-configurable hardware-info options applied when provisioning a NAND image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProvisionOptions {
    /// Whether `ERG_OIP_HWI_MMS_VIDEO_ENABLED` (`0x8118`) enables USB video indexing and playback
    /// (`0x01`) rather than the unit's factory value (`0x00`, off in the car).
    pub usb_video: bool,
}

/// The hardware info of the emulated unit: a production Wave 2 board, as `csr_chip_power`
/// tells boards apart, with addresses of its own and factory defaults matching the reference car.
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
        // Synthetic 20-character uppercase ASCII-hex UIN (`0D01` Wave 2 prefix + ASCII "NACTWIN"
        // + 0x01) so firmware consumers read a valid non-zero unit identifier instead of falling
        // back to the all-zero factory default (see docs/imageio.md).
        .with(key::SSW_UIN, b"0D014E41435457494E01")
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
        // Factory value is 0x00 (USB video disabled); `provision` updates this key to 0x01 when
        // `ProvisionOptions::usb_video` is enabled.
        .with(key::MMS_VIDEO_ENABLED, &[0])
        // Format version 1, no DAB module: the emulator has none.
        .with(key::DAB, &[1, 0, 0])
}

/// The secured persistence keys of the emulated Citroën NAC Wave 2 unit, matching the reference
/// car's secured container (`0x0636`/`0x0637`):
///
/// - brand coding `1` selects Citroën (whose HMI universe is `Essentiel`);
/// - secondary display coding `1` selects the fitted 12" panoramic instrument cluster;
/// - daylight luminance `0x0F` (index 15) matches the car's daylight luminance;
/// - darkness offset `4` (`0`) and daylight offset `2` (`-2`) under the display manager's
///   4-biased signed encoding (`value - 4`).
pub fn secured() -> Secured {
    Secured::new()
        .with(secured_key::BRAND_CFG, &[1])
        .with(secured_key::SECOND_DISPLAY, &[1])
        .with(secured_key::LUMINOSITY_DAYLIGHT, &[0x0f])
        .with(secured_key::LUM_OFFSET_DARKNESS, &[4])
        .with(secured_key::LUM_OFFSET_DAYLIGHT, &[2])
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
#[cfg(test)]
fn hwinfo_image() -> Vec<u8> {
    hwinfo().image([0, 0, 0, 1], Writes::FIRST)
}

/// The secured container's image, as the image I/O library leaves it after writing it once.
fn secured_image() -> Vec<u8> {
    secured().image(Writes::FIRST)
}

/// Ensures `image` (an image of `chip`, with at least the raw partition's eraseblocks) carries
/// what the factory puts on a new unit's raw partition, filling in missing state and synchronising
/// [`ProvisionOptions`]:
///
/// - the i.MX6 FCB copies in PEBs `0..4`, only if all four PEBs are erased;
/// - the empty DBBT copies in PEBs `4..8`, only if all four PEBs are erased;
/// - the hardware info (`0x0606`) in NBA's volume: written fresh if neither `0x0606` nor `0x0635`
///   is mapped, or upgraded in place (writing a new LEB copy and discarding the old PEB) if the
///   newest mapped copy is missing any factory keys from [`hwinfo`] or its `MMS_VIDEO_ENABLED`
///   value differs from `options.usb_video`, leaving all other existing keys untouched;
/// - the secured container (`0x0636`) in NBA's volume, only if neither `0x0636` nor `0x0637` is
///   already mapped.
///
/// Returns `Ok(true)` if any bytes were written, or `Ok(false)` when everything was already
/// up to date (so running this again with unchanged options writes nothing).
pub fn provision(
    image: &mut (impl Read + Write + Seek),
    chip: Chip,
    options: ProvisionOptions,
) -> io::Result<bool> {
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
    wrote |= alloc.ensure_hwinfo(&mut flash, options)?;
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

    fn ensure_hwinfo(
        &mut self,
        flash: &mut impl nba::FlashWrite<Error = io::Error>,
        options: ProvisionOptions,
    ) -> io::Result<bool> {
        let (std_leb, _) = nba::place(ImageId::HWINFO).expect("HWINFO has a place in flash table");
        let (alt_leb, _) =
            nba::place(ImageId::HWINFO_ALT).expect("HWINFO_ALT has a place in flash table");
        let mapped = self.map.peb(std_leb).is_some() || self.map.peb(alt_leb).is_some();

        let (id, version, writes, old_block, mut info) = match nba::read_pair(
            flash,
            self.layout,
            self.map,
            ImageId::HWINFO,
            ImageId::HWINFO_ALT,
        )? {
            Some((header, bytes)) => {
                // An unparseable hardware info image is owned by NBA and left untouched.
                let Some(info) = header.data(&bytes).and_then(HwInfo::parse) else {
                    return Ok(false);
                };
                let (leb, _) = nba::place(header.id).expect("active HWINFO id in flash table");
                let old_block = self.map.block(leb).expect("active HWINFO LEB is mapped");
                // Keep the active copy's generation unchanged so updating it in place can never
                // wrap past its sibling's generation under `Writes::newer_than`.
                let writes = Writes { count: header.writes.count.wrapping_add(1), ..header.writes };
                (header.id, header.version, writes, Some(old_block), info)
            }
            // A mapped LEB with a non-FLI payload is owned by NBA and left untouched.
            None if mapped => return Ok(false),
            None => (ImageId::HWINFO, [0, 0, 0, 1], Writes::FIRST, None, HwInfo::new()),
        };

        let mut changed = info.merge_missing(&hwinfo());
        changed |= info.set(key::MMS_VIDEO_ENABLED, &[u8::from(options.usb_video)]);
        if !changed {
            return Ok(false);
        }

        let (leb, _) = nba::place(id).expect("HWINFO id has a place in flash table");
        let update = match old_block {
            Some(old) => old.update.checked_add(1).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "NBA LEB update counter exhausted")
            })?,
            None => 1,
        };
        let image = nac_iio::image::fli(id, version, writes, &info.container());
        if image.len() > self.layout.leb_size() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "hardware info exceeds one NBA LEB",
            ));
        }
        self.write_leb_data(flash, leb, update, &image)?;
        if let Some(old) = old_block {
            nba::discard_peb(flash, self.layout, old)?;
        }
        Ok(true)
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
        self.write_leb_data(flash, leb, 1, bytes)?;
        Ok(true)
    }

    fn write_leb_data(
        &mut self,
        flash: &mut impl nba::FlashWrite<Error = io::Error>,
        leb: u32,
        update: u32,
        bytes: &[u8],
    ) -> io::Result<()> {
        let peb = self.next_erased_peb(flash)?;
        let sequence = self.max_sequence.checked_add(1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "NBA sequence counter exhausted")
        })?;
        let header = nba::BlockHeader { peb, leb, sequence, state_page: nba::HEADER_PAGES, update };
        nba::write_leb(flash, self.layout, header, bytes)?;
        self.max_sequence = sequence;
        Ok(())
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
        let uin = info.get(key::SSW_UIN).unwrap();
        assert_eq!(uin.len(), 20);
        assert!(uin.starts_with(b"0D01"), "Wave 2 UIN prefix");
        assert!(uin.iter().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F')));
        assert_ne!(&uin[4..], b"0000000000000000", "non-zero SoC identifier suffix");
        assert_eq!(info.get(key::MMS_VIDEO_ENABLED), Some(&[0][..]));
    }

    #[test]
    fn the_unit_is_coded_as_a_citroen_with_valid_luminance_defaults() {
        let sec = secured();
        assert_eq!(sec.get(secured_key::BRAND_CFG), Some(&[1][..]));
        assert_eq!(sec.get(secured_key::SECOND_DISPLAY), Some(&[1][..]));
        assert_eq!(sec.get(secured_key::LUMINOSITY_DAYLIGHT), Some(&[0x0f][..]));
        assert_eq!(sec.get(secured_key::LUM_OFFSET_DARKNESS), Some(&[4][..]));
        assert_eq!(sec.get(secured_key::LUM_OFFSET_DAYLIGHT), Some(&[2][..]));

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
        assert!(provision(&mut image, chip, ProvisionOptions::default()).unwrap());
        let after_first = image.get_ref().clone();

        // Provisioning again changes nothing.
        assert!(!provision(&mut image, chip, ProvisionOptions::default()).unwrap());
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
        assert_eq!(hwi_bytes, hwinfo_image());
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
        assert!(
            provision(&mut Cursor::new(Vec::new()), small, ProvisionOptions::default()).is_err(),
            "too small"
        );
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

        provision(&mut image, chip, ProvisionOptions::default()).unwrap();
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
        provision(&mut custom, chip, ProvisionOptions::default()).unwrap();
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
        assert!(provision(&mut mapped, chip, ProvisionOptions::default()).unwrap());
        let snapshot = mapped.get_ref().clone();
        assert!(!provision(&mut mapped, chip, ProvisionOptions::default()).unwrap());
        assert_eq!(mapped.get_ref(), &snapshot, "mapped LEB never leaks PEBs on repeat provision");
    }

    fn write_test_leb(
        image: &mut Cursor<Vec<u8>>,
        chip: Chip,
        peb: u32,
        leb: u32,
        sequence: u32,
        update: u32,
        bytes: &[u8],
    ) {
        let mut flash = ImageFlash::new(chip, image);
        nba::write_leb(
            &mut flash,
            Layout::UNIT,
            nba::BlockHeader { peb, leb, sequence, state_page: nba::HEADER_PAGES, update },
            bytes,
        )
        .unwrap();
    }

    fn peb_state(image: &mut Cursor<Vec<u8>>, chip: Chip, peb: u32) -> nba::BlockState {
        let mut flash = ImageFlash::new(chip, image);
        let mut oob = vec![0u8; Layout::UNIT.oob];
        flash.read_oob(Layout::UNIT.first_page(peb) + nba::HEADER_PAGES, &mut oob).unwrap();
        nba::BlockState::of(oob[Layout::UNIT.oob - 8..].try_into().unwrap())
    }

    fn read_hwinfo(image: &mut Cursor<Vec<u8>>, chip: Chip) -> HwInfo {
        let mut flash = ImageFlash::new(chip, image);
        let map = Map::scan(&mut flash, Layout::UNIT, Volume::UNIT).unwrap();
        let (_, bytes) =
            nba::read_image(&mut flash, Layout::UNIT, &map, ImageId::HWINFO).unwrap().unwrap();
        HwInfo::parse(&bytes[nac_iio::image::HEADER_SIZE..]).unwrap()
    }

    fn legacy_hwinfo() -> HwInfo {
        HwInfo::new()
            .with(key::SERIAL_NUMBER_DEVICE, b"CUSTOM0000000001")
            .with(key::BT_MACADDR, &[0x02, 0x4e, 0x41, 0x43, 0x01, 0x02])
            .with(key::WIFI_MACADDR, &[0x10, 0x53, 0x00, 0x5e, 0x00, 0x00])
            .with(key::CONN_CONFIG, hwinfo().get(key::CONN_CONFIG).unwrap())
            .with(key::DIRANA_HERO_CONFIG, hwinfo().get(key::DIRANA_HERO_CONFIG).unwrap())
            .with(key::DAB, &[1, 0, 0])
    }

    #[test]
    fn existing_hwinfo_gains_missing_factory_keys_idempotently() {
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let (hwi_leb, _) = nba::place(ImageId::HWINFO).unwrap();

        let mut image = erased_raw_partition(chip);
        let legacy_bytes = legacy_hwinfo().image([0, 0, 0, 2], Writes::FIRST);
        write_test_leb(&mut image, chip, 16, hwi_leb, 1, 1, &legacy_bytes);

        assert!(provision(&mut image, chip, ProvisionOptions::default()).unwrap());
        let after_upgrade = image.get_ref().clone();
        assert!(!provision(&mut image, chip, ProvisionOptions::default()).unwrap());
        assert_eq!(image.get_ref(), &after_upgrade, "second provision is a no-op");

        assert_eq!(peb_state(&mut image, chip, 16), nba::BlockState::Discarded);
        assert_eq!(peb_state(&mut image, chip, 17), nba::BlockState::InUse);

        let mut flash = ImageFlash::new(chip, &mut image);
        let map = Map::scan(&mut flash, Layout::UNIT, Volume::UNIT).unwrap();
        assert_eq!(map.peb(hwi_leb), Some(17));
        assert_eq!(map.block(hwi_leb).unwrap().update, 2);
        let (hdr, bytes) =
            nba::read_image(&mut flash, Layout::UNIT, &map, ImageId::HWINFO).unwrap().unwrap();
        assert_eq!(hdr.version, [0, 0, 0, 2]);
        assert_eq!(hdr.writes, Writes { count: 2, generation: 1 });
        let parsed = HwInfo::parse(&bytes[nac_iio::image::HEADER_SIZE..]).unwrap();
        assert_eq!(parsed.get(key::SERIAL_NUMBER_DEVICE), Some(&b"CUSTOM0000000001"[..]));
        assert_eq!(parsed.get(key::SSW_UIN), hwinfo().get(key::SSW_UIN));
        assert_eq!(parsed.get(key::MMS_VIDEO_ENABLED), Some(&[0][..]));

        // Toggling usb_video updates MMS_VIDEO_ENABLED in place while keeping other keys intact.
        let enabled = ProvisionOptions { usb_video: true };
        assert!(provision(&mut image, chip, enabled).unwrap());
        assert!(!provision(&mut image, chip, enabled).unwrap(), "idempotent once enabled");
        assert_eq!(peb_state(&mut image, chip, 17), nba::BlockState::Discarded);
        assert_eq!(peb_state(&mut image, chip, 18), nba::BlockState::InUse);
        let parsed = read_hwinfo(&mut image, chip);
        assert_eq!(parsed.get(key::SERIAL_NUMBER_DEVICE), Some(&b"CUSTOM0000000001"[..]));
        assert_eq!(parsed.get(key::MMS_VIDEO_ENABLED), Some(&[1][..]));

        // Switching back to the default (usb_video = false) restores 0x00 idempotently.
        assert!(provision(&mut image, chip, ProvisionOptions::default()).unwrap());
        assert!(!provision(&mut image, chip, ProvisionOptions::default()).unwrap());
        assert_eq!(read_hwinfo(&mut image, chip).get(key::MMS_VIDEO_ENABLED), Some(&[0][..]));
    }

    #[test]
    fn existing_hwinfo_merges_missing_uin_and_preserves_custom_uin() {
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let (hwi_leb, _) = nba::place(ImageId::HWINFO).unwrap();

        // A pre-UIN NAND that already carries MMS_VIDEO_ENABLED = 0x00 upgrades solely via
        // merge_missing to add SSW_UIN while keeping existing keys untouched.
        let mut missing_uin = erased_raw_partition(chip);
        let pre_uin =
            legacy_hwinfo().with(key::MMS_VIDEO_ENABLED, &[0]).image([0, 0, 0, 1], Writes::FIRST);
        write_test_leb(&mut missing_uin, chip, 16, hwi_leb, 1, 1, &pre_uin);
        assert!(provision(&mut missing_uin, chip, ProvisionOptions::default()).unwrap());
        let snapshot = missing_uin.get_ref().clone();
        assert!(!provision(&mut missing_uin, chip, ProvisionOptions::default()).unwrap());
        assert_eq!(missing_uin.get_ref(), &snapshot, "repeat provision is a no-op");
        assert_eq!(peb_state(&mut missing_uin, chip, 16), nba::BlockState::Discarded);
        assert_eq!(peb_state(&mut missing_uin, chip, 17), nba::BlockState::InUse);
        let parsed = read_hwinfo(&mut missing_uin, chip);
        assert_eq!(parsed.get(key::SERIAL_NUMBER_DEVICE), Some(&b"CUSTOM0000000001"[..]));
        assert_eq!(parsed.get(key::SSW_UIN), hwinfo().get(key::SSW_UIN));
        assert_eq!(parsed.get(key::MMS_VIDEO_ENABLED), Some(&[0][..]));

        // An existing custom SSW_UIN is preserved while other missing keys are merged.
        let mut custom_img = erased_raw_partition(chip);
        let custom_uin = b"0D01ABCDEF0123456789";
        let custom_hwi =
            legacy_hwinfo().with(key::SSW_UIN, custom_uin).image([0, 0, 0, 1], Writes::FIRST);
        write_test_leb(&mut custom_img, chip, 16, hwi_leb, 1, 1, &custom_hwi);
        assert!(provision(&mut custom_img, chip, ProvisionOptions::default()).unwrap());
        let snapshot = custom_img.get_ref().clone();
        assert!(!provision(&mut custom_img, chip, ProvisionOptions::default()).unwrap());
        assert_eq!(custom_img.get_ref(), &snapshot, "repeat provision is a no-op");
        assert_eq!(peb_state(&mut custom_img, chip, 16), nba::BlockState::Discarded);
        assert_eq!(peb_state(&mut custom_img, chip, 17), nba::BlockState::InUse);
        let parsed = read_hwinfo(&mut custom_img, chip);
        assert_eq!(parsed.get(key::SSW_UIN), Some(&custom_uin[..]));
        assert_eq!(parsed.get(key::MMS_VIDEO_ENABLED), Some(&[0][..]));
    }

    #[test]
    fn paired_hwinfo_alt_upgrade_preserves_generation_ordering_and_is_idempotent() {
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let (std_leb, _) = nba::place(ImageId::HWINFO).unwrap();
        let (alt_leb, _) = nba::place(ImageId::HWINFO_ALT).unwrap();

        // Put HWINFO_ALT at the maximum positive distance (0x7FFF) ahead of HWINFO so bumping
        // generation on an in-place rewrite would invert `Writes::newer_than`.
        let mut paired = erased_raw_partition(chip);
        let legacy = legacy_hwinfo();
        let std_bytes = legacy.image([0, 0, 0, 1], Writes { count: 1, generation: 1 });
        let alt_bytes = nac_iio::image::fli(
            ImageId::HWINFO_ALT,
            [0, 0, 0, 1],
            Writes { count: 2, generation: 0x8000 },
            &legacy.container(),
        );
        write_test_leb(&mut paired, chip, 16, std_leb, 1, 1, &std_bytes);
        write_test_leb(&mut paired, chip, 17, alt_leb, 2, 1, &alt_bytes);

        assert!(provision(&mut paired, chip, ProvisionOptions::default()).unwrap());
        let snapshot = paired.get_ref().clone();
        assert!(!provision(&mut paired, chip, ProvisionOptions::default()).unwrap());
        assert_eq!(paired.get_ref(), &snapshot, "repeat provision on paired HWINFO is a no-op");
        assert_eq!(peb_state(&mut paired, chip, 17), nba::BlockState::Discarded);
        assert_eq!(peb_state(&mut paired, chip, 18), nba::BlockState::InUse);

        let mut flash = ImageFlash::new(chip, &mut paired);
        let map = Map::scan(&mut flash, Layout::UNIT, Volume::UNIT).unwrap();
        let cached = exchange::read(&mut flash, Layout::UNIT, &map).unwrap();
        let (_, hwi_cached) = cached.iter().find(|(c, _)| c.name() == "iio_0606").unwrap();
        let hdr = Header::of(hwi_cached).unwrap();
        assert_eq!(
            (hdr.id, hdr.writes),
            (ImageId::HWINFO_ALT, Writes { count: 3, generation: 0x8000 })
        );
        let parsed = HwInfo::parse(&hwi_cached[nac_iio::image::HEADER_SIZE..]).unwrap();
        assert_eq!(parsed.get(key::SERIAL_NUMBER_DEVICE), Some(&b"CUSTOM0000000001"[..]));
        assert_eq!(parsed.get(key::SSW_UIN), hwinfo().get(key::SSW_UIN));
        assert_eq!(parsed.get(key::MMS_VIDEO_ENABLED), Some(&[0][..]));
    }

    #[test]
    fn corrupt_or_full_flash_hwinfo_upgrade_fails_safely_without_discarding_active_peb() {
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let (hwi_leb, _) = nba::place(ImageId::HWINFO).unwrap();

        // Corrupt HwInfo CRC inside a valid FLI wrapper: left untouched without leaking PEBs.
        let mut corrupt = erased_raw_partition(chip);
        let mut bad_container = legacy_hwinfo().container();
        bad_container[8] ^= 1;
        let bad_fli =
            nac_iio::image::fli(ImageId::HWINFO, [0, 0, 0, 1], Writes::FIRST, &bad_container);
        write_test_leb(&mut corrupt, chip, 16, hwi_leb, 1, 1, &bad_fli);
        assert!(provision(&mut corrupt, chip, ProvisionOptions::default()).unwrap());
        let snapshot = corrupt.get_ref().clone();
        assert!(!provision(&mut corrupt, chip, ProvisionOptions::default()).unwrap());
        assert_eq!(corrupt.get_ref(), &snapshot);
        assert_eq!(peb_state(&mut corrupt, chip, 16), nba::BlockState::InUse);

        // Full NBA volume (0 erased PEBs left): upgrade fails with StorageFull and leaves PEB 16 InUse.
        let mut full = erased_raw_partition(chip);
        let legacy_bytes = legacy_hwinfo().image([0, 0, 0, 1], Writes::FIRST);
        write_test_leb(&mut full, chip, 16, hwi_leb, 1, 1, &legacy_bytes);
        for (i, peb) in (17..Volume::UNIT.usable().end).enumerate() {
            write_test_leb(&mut full, chip, peb, 20 + (i as u32 % 30), 2 + i as u32, 1, b"fill");
        }
        let err = provision(&mut full, chip, ProvisionOptions::default()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert_eq!(peb_state(&mut full, chip, 16), nba::BlockState::InUse);
    }
}
