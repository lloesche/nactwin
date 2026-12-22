//! The Apple authentication chip in the emulator: `nac-mfid` answers for it on I2C bus 3, and
//! `/etc/mms.conf` names that bus.
//!
//! The firmware's setting is the chip's SPI port, which the emulator doesn't have. Its library
//! takes the same chip on I2C, by the device's name alone (see `docs/carplay-chip.md`).

use super::{EmulationError, UNITS, daemon_unit};
use crate::boot::MFI_DAEMON_PATH;
use crate::layout::{Attr, Layout};

/// The multimedia service's settings.
pub(super) const MMS_CONF: &str = "etc/mms.conf";
const FIRMWARE_DEVICE: &str = "ipod_auth_device=/dev/spidev1.0";
const EMULATED_DEVICE: &str = "ipod_auth_device=/dev/i2c-3";

const MFI_UNIT: &str = "nac-emu-mfi.service";
/// The multimedia service, which reads the chip's certificate as it starts.
const USER: &str = "mms.service";

fn mfi_service() -> String {
    daemon_unit(
        "nac-emu Apple authentication chip on I2C bus 3",
        &format!("Before={USER}\n"),
        MFI_DAEMON_PATH,
    )
}

/// The multimedia service's settings with the chip on I2C.
pub(super) fn chip_on_i2c(conf: &str) -> Result<String, EmulationError> {
    if conf.lines().filter(|line| *line == FIRMWARE_DEVICE).count() != 1 {
        return Err(EmulationError::Unexpected {
            path: MMS_CONF,
            problem: "no line placing the authentication chip on its SPI port",
        });
    }
    Ok(conf.replace(FIRMWARE_DEVICE, EMULATED_DEVICE))
}

/// Adds the chip's changes to `layout`; `conf` is the firmware's [`MMS_CONF`].
pub(super) fn overlay(layout: Layout, conf: &str) -> Result<Layout, EmulationError> {
    let file = Attr::root(0o644);
    Ok(layout
        .file(MMS_CONF, chip_on_i2c(conf)?, file.clone())
        .file(format!("{UNITS}/{MFI_UNIT}"), mfi_service(), file)
        .symlink(
            format!("{UNITS}/sysinit.target.wants/{MFI_UNIT}"),
            format!("/{UNITS}/{MFI_UNIT}"),
        ))
}

#[cfg(test)]
pub(super) const SAMPLE_CONF: &str = "\
# a comment
ipod_auth=onboard
ipod_auth_device=/dev/spidev1.0
ipod_cp_gpio_reset=9
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_chips_device_changes() {
        assert_eq!(
            chip_on_i2c(SAMPLE_CONF).unwrap(),
            "# a comment\nipod_auth=onboard\nipod_auth_device=/dev/i2c-3\nipod_cp_gpio_reset=9\n"
        );
        for conf in ["", "ipod_auth_device=/dev/other\n"] {
            assert!(matches!(
                chip_on_i2c(conf),
                Err(EmulationError::Unexpected { path: MMS_CONF, .. })
            ));
        }
    }

    #[test]
    fn the_chip_is_on_its_bus_before_the_multimedia_service() {
        let unit = mfi_service();
        assert!(unit.contains("Before=mms.service\n"));
        assert!(unit.contains("Type=notify\nExecStart=/usr/lib/nac-emu/mfid\n"));
    }
}
