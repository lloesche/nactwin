//! The image I/O service's images that the unit gets from outside its running firmware: the
//! hardware info the factory writes, and the exchange data the bootloader leaves in RAM.
//!
//! Both run in the guest through the firmware's own image I/O library, by `nac-imageio` (from
//! the payload), once the library reaches the flash (after `iio-starter.service`) and before
//! the persistence's services, the images' first readers:
//!
//! - the factory: writes the unit's hardware info ([`hwinfo`]) where the unit has none;
//! - the bootloader: reads the images of its cache table and hands them to the kernel's
//!   `nac-shm-access`, which presents them in `/proc/oip/ssw/shm_access`.
//!
//! See docs/imageio.md.

use nac_iio::hwinfo::{HwInfo, key};

use super::UNITS;
use crate::boot::IMAGEIO_PATH;
use crate::layout::{Attr, Layout};

const FACTORY_UNIT: &str = "nac-emu-factory-images.service";
const BOOTLOADER_UNIT: &str = "nac-emu-exchange-data.service";
/// Where the overlay keeps the hardware info's image for the factory.
const HWINFO_IMAGE: &str = "usr/lib/nac-emu/hwinfo.fli";
/// The persistence's services, the exchange data's first readers; the readers of the hardware
/// info (the connectivity chip's power-up among them) start after them.
const READERS: &str =
    "ssw-persistence-early.service ssw-persistence-secured.service ssw-persistence-hwi.service";
/// The target that pulls in the persistence's services.
const TARGET: &str = "oip-cpi-mandatory.target";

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
        // Locally administered unicast addresses (0x02 in the first octet), with 0x02 at both
        // ends: so in either byte order the firmware may read them.
        .with(key::BT_MACADDR, &[0x02, 0x4e, 0x41, 0x43, 0x01, 0x02])
        .with(key::WIFI_MACADDR, &[0x02, 0x4e, 0x41, 0x43, 0x02, 0x02])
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

fn factory_service() -> String {
    format!(
        "\
[Unit]
Description=nac-emu factory: the unit's hardware info on flash
DefaultDependencies=no
Wants=iio-starter.service
After=iio-starter.service
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={IMAGEIO_PATH} factory /{HWINFO_IMAGE}
"
    )
}

fn bootloader_service() -> String {
    format!(
        "\
[Unit]
Description=nac-emu bootloader: the exchange data in /proc/oip/ssw/shm_access
DefaultDependencies=no
Wants=iio-starter.service {FACTORY_UNIT}
After=iio-starter.service {FACTORY_UNIT}
Before={READERS}
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={IMAGEIO_PATH} preload /run/nac-emu-exchange-data
[Install]
WantedBy={TARGET}
"
    )
}

/// Adds the units and the hardware info's image to `layout`.
pub(super) fn overlay(layout: Layout) -> Layout {
    let file = Attr::root(0o644);
    layout
        .file(HWINFO_IMAGE, hwinfo().image([0, 0, 0, 1]), file.clone())
        .file(format!("{UNITS}/{FACTORY_UNIT}"), factory_service(), file.clone())
        .file(format!("{UNITS}/{BOOTLOADER_UNIT}"), bootloader_service(), file)
        .symlink(
            format!("{UNITS}/{TARGET}.wants/{BOOTLOADER_UNIT}"),
            format!("/{UNITS}/{BOOTLOADER_UNIT}"),
        )
}

#[cfg(test)]
mod tests {
    use nac_iio::ImageId;
    use nac_iio::image::{Header, Kind};

    use super::*;

    #[test]
    fn the_unit_is_a_production_wave2_board() {
        let info = hwinfo();
        let conn = info.get(key::CONN_CONFIG).unwrap();
        // csr_chip_power: board type 3 (byte 1) is Wave 2, sub-variant (byte 2) 1 would be a
        // board without the 9300.
        assert_eq!((conn.len(), conn[1], conn[2]), (32, 3, 0));
        for mac in [key::BT_MACADDR, key::WIFI_MACADDR].map(|k| info.get(k).unwrap()) {
            assert_eq!(mac.len(), 6);
            assert!(mac[0] & 0x02 != 0 && mac[5] & 0x02 != 0, "locally administered");
            assert!(mac[0] & 0x01 == 0 && mac[5] & 0x01 == 0, "unicast");
        }
        let serial = info.get(key::SERIAL_NUMBER_DEVICE).unwrap();
        assert!(serial.len() <= 16 && serial.is_ascii());
    }

    #[test]
    fn the_factory_image_is_the_hardware_info() {
        let image = hwinfo().image([0, 0, 0, 1]);
        let header = Header::of(&image).unwrap();
        assert_eq!((header.id, header.kind), (ImageId::HWINFO, Kind::Fli));
        assert_eq!(HwInfo::parse(&image[64..]), Some(hwinfo()));
    }

    #[test]
    fn the_bootloader_runs_before_the_persistence() {
        let unit = bootloader_service();
        assert!(unit.contains("After=iio-starter.service nac-emu-factory-images.service\n"));
        assert!(unit.contains("Before=ssw-persistence-early.service"));
        assert!(unit.contains("ExecStart=/usr/lib/nac-emu/imageio preload "));
    }
}
