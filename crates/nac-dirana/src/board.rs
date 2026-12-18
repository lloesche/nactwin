//! Where the Dirana3 sits on the board: on I2C bus 2 at 0x1c (the board's node `dirana3@1c`,
//! which the firmware finds in the device tree's `i2c-config`, see `docs/i2c.md`), with a reset
//! line and a handshake line on the SoC's GPIOs.

use nac_gpio::Line;

/// The I2C bus the Dirana3 is on (`/dev/i2c-2`).
pub const BUS: u8 = 2;
/// The Dirana3's 7-bit I2C address.
pub const ADDRESS: u16 = 0x1c;

/// The Dirana's GPIO4, the board's `dirana-ready` (GPIO7_11, the firmware's 203): high while
/// the Dirana can take an I2C message, low while it is busy, and low for good with an error
/// code to read when it has failed. The firmware waits for it before each message.
pub fn ready_line() -> Line {
    board_line("dirana-ready")
}

/// The Dirana's reset, the board's `dirana-reset` (GPIO3_10, the firmware's 74), an output of
/// the SoC: the chip is held in reset while it is low.
pub fn reset_line() -> Line {
    board_line("dirana-reset")
}

fn board_line(name: &str) -> Line {
    nac_gpio::named_line(name).map(|named| named.line).expect("a line of the board")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_are_the_firmwares() {
        assert_eq!(ready_line().number(), 203);
        assert_eq!(reset_line().number(), 74);
    }
}
