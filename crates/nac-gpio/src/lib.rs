//! The emulated SoC's GPIOs, as the emulated peripherals see them.
//!
//! The unit's i.MX6 has seven GPIO banks of 32 lines; its kernel, and with it the firmware,
//! numbers GPIOn_m as (n − 1) × 32 + m ([`Line`]). The emulator's kernel driver (`nac-gpio`,
//! see `docs/gpio.md`) gives the guest the same lines, and the peripherals' end of them as the
//! device `/dev/nac-gpio`, which carries [`Record`]s both ways: reading tells what the SoC does
//! with its lines, writing sets the levels the peripherals drive. [`UNIT_LINES`] names the lines
//! the unit's board wires to something.
//!
//! Pure logic, used by the guest's daemons (`guest-daemon`'s `GpioWire` does the I/O).

use std::fmt;
use std::str::FromStr;

/// Banks and lines per bank.
pub const BANKS: u8 = 7;
pub const BANK_LINES: u8 = 32;
/// All lines.
pub const LINES: u16 = BANKS as u16 * BANK_LINES as u16;

/// The path of the peripherals' end of the lines in the guest.
pub const WIRE_DEVICE: &str = "/dev/nac-gpio";

/// A GPIO line: GPIO`bank`_`index` in the SoC's terms, [`number`](Line::number) in the
/// firmware's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Line {
    /// 1 to [`BANKS`], as the SoC's reference manual counts.
    bank: u8,
    /// 0 to 31.
    index: u8,
}

impl Line {
    /// GPIO`bank`_`index`; `None` for a line the SoC doesn't have.
    pub const fn new(bank: u8, index: u8) -> Option<Self> {
        if bank >= 1 && bank <= BANKS && index < BANK_LINES {
            Some(Self { bank, index })
        } else {
            None
        }
    }

    /// The line the firmware calls `number`.
    pub const fn from_number(number: u16) -> Option<Self> {
        if number < LINES {
            Some(Self {
                bank: (number / BANK_LINES as u16) as u8 + 1,
                index: (number % BANK_LINES as u16) as u8,
            })
        } else {
            None
        }
    }

    /// The firmware's number: what `/sys/class/gpio/gpio<number>` is.
    pub const fn number(self) -> u16 {
        (self.bank as u16 - 1) * BANK_LINES as u16 + self.index as u16
    }

    pub const fn bank(self) -> u8 {
        self.bank
    }

    pub const fn index(self) -> u8 {
        self.index
    }
}

/// `GPIO3_10`.
impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GPIO{}_{}", self.bank, self.index)
    }
}

/// `GPIO3_10` or a number (`74`).
impl FromStr for Line {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let line = match text.strip_prefix("GPIO").and_then(|rest| rest.split_once('_')) {
            Some((bank, index)) => bank
                .parse()
                .ok()
                .zip(index.parse().ok())
                .and_then(|(bank, index)| Self::new(bank, index)),
            None => text.parse().ok().and_then(Self::from_number),
        };
        line.ok_or_else(|| format!("{text:?} is no GPIO line (GPIO1_0 … GPIO7_31, or 0 … 223)"))
    }
}

/// A line's state as the SoC holds it, or a level a peripheral drives: one record of the wire.
///
/// Four bytes: the line's number (little-endian `u16`), flags, a zero byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub line: Line,
    /// High: the level the SoC drives on an output, or the peripherals' level on an input.
    pub level: bool,
    /// The SoC drives the line (it is an output).
    pub output: bool,
    /// A user on the SoC's side holds the line (exported in sysfs, or requested in the kernel).
    pub requested: bool,
    /// Part of a snapshot of every line: sent when the reader opened the device, and again after
    /// the reader fell behind and changes were lost.
    pub snapshot: bool,
}

impl Record {
    pub const SIZE: usize = 4;

    const LEVEL: u8 = 0x01;
    const OUTPUT: u8 = 0x02;
    const REQUESTED: u8 = 0x04;
    const SNAPSHOT: u8 = 0x80;

    /// The record that sets the peripherals' level on `line`, as the device takes it.
    pub fn drive(line: Line, level: bool) -> Self {
        Self { line, level, output: false, requested: false, snapshot: false }
    }

    /// The record's bytes.
    pub fn encode(self) -> [u8; Self::SIZE] {
        let [low, high] = self.line.number().to_le_bytes();
        let flags = [
            (self.level, Self::LEVEL),
            (self.output, Self::OUTPUT),
            (self.requested, Self::REQUESTED),
            (self.snapshot, Self::SNAPSHOT),
        ]
        .into_iter()
        .filter(|&(set, _)| set)
        .fold(0, |flags, (_, flag)| flags | flag);
        [low, high, flags, 0]
    }

    /// A record from its bytes; `None` for a malformed one.
    pub fn decode(bytes: [u8; Self::SIZE]) -> Option<Self> {
        let [low, high, flags, reserved] = bytes;
        let known = Self::LEVEL | Self::OUTPUT | Self::REQUESTED | Self::SNAPSHOT;
        if reserved != 0 || flags & !known != 0 {
            return None;
        }
        Some(Self {
            line: Line::from_number(u16::from_le_bytes([low, high]))?,
            level: flags & Self::LEVEL != 0,
            output: flags & Self::OUTPUT != 0,
            requested: flags & Self::REQUESTED != 0,
            snapshot: flags & Self::SNAPSHOT != 0,
        })
    }
}

/// A line the unit's board wires to something, named after what drives or reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamedLine {
    pub name: &'static str,
    pub line: Line,
    /// Asserted when low.
    pub active_low: bool,
    /// Who uses it on the unit: the device tree node and property, or the firmware's program.
    pub user: &'static str,
}

const fn line(bank: u8, index: u8) -> Line {
    match Line::new(bank, index) {
        Some(line) => line,
        None => panic!("no such line"),
    }
}

const fn named(name: &'static str, line: Line, active_low: bool, user: &'static str) -> NamedLine {
    NamedLine { name, line, active_low, user }
}

/// The lines of the unit's board (device tree of `1010107_EU_BL_01`, and the firmware's own
/// use of sysfs lines), by name.
pub const UNIT_LINES: &[NamedLine] = &[
    named("usb-hub-otg-chen", line(1, 0), false, "ovipusbhub@2d otg-chen-gpios"),
    named("usb-hub-user-chen", line(1, 31), false, "ovipusbhub@2d user-chen-gpios"),
    named("usb-hub-user-notify", line(5, 12), true, "ovipusbhub@2d user-notify-gpios"),
    named("usb-otg-id", line(2, 10), false, "gpio_helper USB-OTG-ID"),
    named("camera-powerdown", line(2, 17), false, "adv7182@21 pwn-gpios"),
    named("camera-reset", line(2, 18), false, "adv7182@21 rst-gpios"),
    named("vlow1", line(2, 31), false, "vlowhandler vlow-gpio1"),
    named("vlow2", line(5, 9), true, "vlowhandler vlow-gpio2"),
    named("watchdog-lifesign", line(5, 4), false, "contiwdog lifesign-gpio"),
    named("watchdog-state1", line(5, 0), false, "contiwdog state1-gpio"),
    named("watchdog-state2", line(5, 5), false, "contiwdog state2-gpio"),
    named("vuc-message-request", line(4, 5), false, "ntw mrq-gpio"),
    named("gnss-pps", line(3, 31), false, "pps_timestamp pps-gpio"),
    named(
        "gnss-reset",
        line(3, 13),
        false,
        "libgph (sysfs): high holds the GNSS receiver in reset",
    ),
    named("gnss-on-off", line(3, 5), false, "libgph (sysfs): the GNSS receiver's ON_OFF"),
    named("gnss-boot", line(3, 8), false, "libgph (sysfs): the GNSS receiver's boot mode"),
    named("gnss-wakeup", line(3, 30), false, "libgph (sysfs): high while the GNSS receiver is on"),
    named("gyro-power", line(2, 21), false, "positioning gyro pwr-gpio-user-space"),
    named("lvds1-bws", line(1, 25), false, "lvds_display_driver gpio_lvds1_bws"),
    named("lvds1-lflt", line(1, 26), false, "lvds_display_driver gpio_lvds1_lflt"),
    named("lvds1-int", line(1, 13), false, "lvds_display_driver gpio_lvds1_int"),
    named("lvds1-en-disp", line(6, 16), false, "lvds_display_driver gpio_lvds1_en_disp"),
    named("lvds1-sens-disp", line(6, 31), false, "lvds_display_driver gpio_lvds1_sens_disp"),
    named("lvds2-bws", line(4, 30), false, "lvds_display_driver gpio_lvds2_bws"),
    named("lvds2-lflt", line(4, 29), false, "lvds_display_driver gpio_lvds2_lflt"),
    named("lvds-pwdn", line(3, 11), false, "lvds_display_driver gpio_lvds_pwdn"),
    named("dirana-reset", line(3, 10), false, "avDiranaBoot (sysfs)"),
    named(
        "dirana-ready",
        line(7, 11),
        false,
        "avDiranaBoot (sysfs): high while the DSP takes a message",
    ),
    named(
        "csr-reset",
        line(2, 19),
        false,
        "csr_chip_power (sysfs): low holds the Bluetooth and Wi-Fi chip in reset",
    ),
    named("csr-ready", line(1, 21), false, "csr_chip_power (sysfs): high once the chip is up"),
    named(
        "mfi-reset",
        line(1, 9),
        false,
        "libiap (sysfs): low holds the Apple authentication chip in reset",
    ),
];

/// The board's line called `name`.
pub fn named_line(name: &str) -> Option<&'static NamedLine> {
    UNIT_LINES.iter().find(|line| line.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_numbered_as_the_units_kernel_numbers_them() {
        assert_eq!(Line::new(1, 0).unwrap().number(), 0);
        assert_eq!(Line::new(3, 10).unwrap().number(), 74);
        assert_eq!(Line::new(7, 11).unwrap().number(), 203);
        assert_eq!(Line::new(7, 31).unwrap().number(), LINES - 1);
        assert_eq!(Line::from_number(134), Line::new(5, 6));
        for number in 0..LINES {
            assert_eq!(Line::from_number(number).unwrap().number(), number);
        }
        assert_eq!(Line::new(0, 0), None);
        assert_eq!(Line::new(8, 0), None);
        assert_eq!(Line::new(1, 32), None);
        assert_eq!(Line::from_number(LINES), None);
    }

    #[test]
    fn lines_read_and_print_in_the_socs_terms() {
        let reset: Line = "GPIO3_10".parse().unwrap();
        assert_eq!(reset.to_string(), "GPIO3_10");
        assert_eq!("74".parse(), Ok(reset));
        assert!("GPIO8_1".parse::<Line>().is_err());
        assert!("GPIO3".parse::<Line>().is_err());
        assert!("224".parse::<Line>().is_err());
    }

    #[test]
    fn records_carry_line_and_flags() {
        let ready = Line::new(7, 11).unwrap();
        assert_eq!(Record::drive(ready, true).encode(), [0xcb, 0x00, 0x01, 0x00]);
        assert_eq!(Record::drive(ready, false).encode(), [0xcb, 0x00, 0x00, 0x00]);
        for flags in 0..16u8 {
            let bytes = [74, 0, (flags & 0x07) | (flags & 0x08) << 4, 0];
            assert_eq!(Record::decode(bytes).unwrap().encode(), bytes);
        }

        let record = Record::decode([74, 0, 0x02 | 0x04 | 0x80, 0]).unwrap();
        assert_eq!(record.line.number(), 74);
        assert!(!record.level && record.output && record.requested && record.snapshot);
        assert_eq!(Record::decode([74, 0, 0x08, 0]), None, "unknown flag");
        assert_eq!(Record::decode([74, 0, 0, 1]), None, "reserved byte");
        assert_eq!(Record::decode([224, 0, 0, 0]), None, "no such line");
    }

    #[test]
    fn the_boards_lines_have_unique_names() {
        for (i, a) in UNIT_LINES.iter().enumerate() {
            assert!(UNIT_LINES[i + 1..].iter().all(|b| b.name != a.name), "{}", a.name);
        }
        assert_eq!(named_line("dirana-ready").unwrap().line.number(), 203);
        assert_eq!(named_line("watchdog-lifesign").unwrap().line.to_string(), "GPIO5_4");
    }
}
