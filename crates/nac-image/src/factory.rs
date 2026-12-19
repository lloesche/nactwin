//! What the factory gives a new unit before its first start: the hardware info, written as an
//! image of the image I/O service into NBA's volume on the NAND's raw partition (the factory's
//! `ssw-imageio-update` writes it through the firmware's image I/O library; see
//! docs/imageio.md). The emulator writes the same blocks when it makes a new NAND image, so the
//! unit has its hardware info from the bootloader's first read on.

#[cfg(feature = "language")]
mod language;
#[cfg(feature = "language")]
pub use language::language;

use std::io::{self, Read, Seek, Write};

use nac_iio::hwinfo::{HwInfo, key};
use nac_iio::image::{ImageId, Writes};
use nac_iio::nba;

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

/// The radio's tuner, as `brsCore` reads it (`CRfeDirana3FrontEnd::readHwInfo`): format version
/// 2 (33 bytes), two antennas for phase diversity, the fields its log calls `agc1`, `agc2`, `ab`
/// and `co` 0, its GPIOs (`agpio1`, `agpio2`, the two interrupts) unused (`0xFF`: the tuner is
/// polled). The chip type (byte 1) is only logged; the chip identifies itself.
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

/// Writes what the factory gives a new unit's raw partition into `image`, an erased image of
/// `chip` (in the unit's geometry, and with at least the raw partition's eraseblocks): the
/// hardware info, in NBA's format, as the library writes it into the LEB its flash table gives
/// it, in the first PEB the daemon puts LEBs into. The raw partition is the chip's first, so its
/// pages are the chip's.
pub fn provision(image: &mut (impl Read + Write + Seek), chip: Chip) -> io::Result<()> {
    let volume = nba::Volume::UNIT;
    let layout = chip.nba_layout();
    if layout != nba::Layout::UNIT || chip.blocks < volume.usable().end {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a chip like the unit's"));
    }
    let (leb, _) = nba::place(ImageId::HWINFO).expect("the hardware info has its place");
    let header = nba::BlockHeader {
        peb: volume.usable().start,
        leb,
        // The first block written.
        sequence: 1,
        state_page: nba::HEADER_PAGES,
        update: 1,
    };
    nba::write_leb(&mut ImageFlash::new(chip, image), layout, header, &hwinfo_image())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use nac_iio::image::{Header, Kind};
    use nac_iio::nba::{Layout, Map, Volume};

    use super::*;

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
    fn the_factory_image_is_the_hardware_info() {
        let image = hwinfo_image();
        let header = Header::of(&image).unwrap();
        assert_eq!((header.id, header.kind), (ImageId::HWINFO, Kind::Fli));
        assert_eq!(HwInfo::parse(&image[64..]), Some(hwinfo()));
    }

    #[test]
    fn a_new_unit_has_its_hardware_info_where_the_bootloader_reads_it() {
        // The raw partition's eraseblocks of a chip like the unit's, but only as many as the
        // volume needs.
        let chip = Chip { blocks: 96, ..Chip::UNIT };
        let mut image = Vec::new();
        chip.write_erased_image(|piece| {
            image.extend_from_slice(piece);
            Ok(())
        })
        .unwrap();
        let mut image = Cursor::new(image);
        provision(&mut image, chip).unwrap();
        let mut flash = ImageFlash::new(chip, &mut image);

        let map = Map::scan(&mut flash, Layout::UNIT, Volume::UNIT).unwrap();
        let read = nba::read_image(&mut flash, Layout::UNIT, &map, ImageId::HWINFO).unwrap();
        let (header, read) = read.expect("the hardware info");
        assert_eq!(
            (header.id, header.kind, header.writes),
            (ImageId::HWINFO, Kind::Fli, Writes::FIRST)
        );
        assert_eq!(HwInfo::parse(&read[64..]), Some(hwinfo()));

        let small = Chip { blocks: 95, ..chip };
        assert!(provision(&mut Cursor::new(Vec::new()), small).is_err(), "too small");
    }
}
