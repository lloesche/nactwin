//! Where the chip sits on the board: I2C bus 3 at 0x10, with a reset line on the SoC's GPIOs.

use nac_gpio::Line;

/// The I2C bus the chip is on (`/dev/i2c-3`).
pub const BUS: u8 = 3;
/// The chip's 7-bit I2C address.
pub const ADDRESS: u16 = 0x10;

/// The chip's reset, the board's `mfi-reset` (the firmware's 9, `ipod_cp_gpio_reset` in
/// `/etc/mms.conf`), an output of the SoC: the chip is held in reset while it is low.
pub fn reset_line() -> Line {
    nac_gpio::named_line("mfi-reset").expect("a line of the board").line
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_reset_line_is_the_firmwares() {
        assert_eq!(super::reset_line().number(), 9);
    }
}
