//! One setting: where it is in the coding, what it is called and which values it has.

use nac_coding_link::{Zones, hex};
use nac_image::factory::{CodingGroup, CodingKeyInfo, ValueKind};

use crate::message::{Message, Result};

/// The bits of a zone that a setting has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Field {
    pub zone: u16,
    pub start: usize,
    pub len: usize,
    /// The bits within the byte, without gaps. All of them if the field has several bytes.
    pub mask: u8,
}

impl Field {
    /// The setting's value: the bits moved to the right, or the bytes as they are.
    pub fn get(self, zones: &Zones) -> Vec<u8> {
        let bytes = &zones[&self.zone][self.start..][..self.len];
        bytes.iter().map(|byte| (byte & self.mask) >> self.mask.trailing_zeros()).collect()
    }

    /// Sets the value and leaves the zone's other bits alone.
    pub fn set(self, zones: &mut Zones, value: &[u8]) {
        let zone = zones.get_mut(&self.zone).expect("the coding has every zone");
        for (byte, value) in zone[self.start..][..self.len].iter_mut().zip(value) {
            *byte = *byte & !self.mask | value << self.mask.trailing_zeros() & self.mask;
        }
    }

    /// The highest value a byte of the field can have.
    pub fn max(self) -> u8 {
        self.mask >> self.mask.trailing_zeros()
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.zone == other.zone
            && self.start < other.start + other.len
            && other.start < self.start + self.len
            && self.mask & other.mask != 0
    }
}

/// A name the unit has for a field.
#[derive(Clone, Debug)]
pub struct Name {
    /// The unit's resource, e.g. `ERG_OVIP_BZ3_BTEL_ATT_DG_INTERNET_000`.
    pub resource: String,
    /// What the catalogue knows about it.
    pub info: Option<&'static CodingKeyInfo>,
}

impl Name {
    /// PSA's three-character code, if it has one.
    pub fn code(&self) -> Option<&'static str> {
        self.info.map(|info| info.psa_code).filter(|code| !code.is_empty())
    }
}

/// A setting. Where the unit has several names for the same bits, it is one setting with all of
/// them.
#[derive(Clone, Debug)]
pub struct Setting {
    /// The short name to give on the command line: the PSA code if no other setting has the same,
    /// else a resource name.
    pub id: String,
    pub field: Field,
    /// At least one; the first is the one it is shown with.
    pub names: Vec<Name>,
}

impl Setting {
    fn info(&self) -> Option<&'static CodingKeyInfo> {
        self.names[0].info
    }

    /// Whether `text` is the PSA code or a resource name of the setting, in capitals or not.
    pub fn is_called(&self, text: &str) -> bool {
        self.names.iter().any(|name| {
            name.resource.eq_ignore_ascii_case(text)
                || name.code().is_some_and(|code| code.eq_ignore_ascii_case(text))
        })
    }

    /// PSA's code of the name it is shown with, if that has one. Other settings may have it too.
    pub fn code(&self) -> Option<&'static str> {
        self.names[0].code()
    }

    pub fn title(&self) -> &'static str {
        self.info().map_or("Unknown setting", |info| info.name_en)
    }

    pub fn summary(&self) -> &'static str {
        self.info().map_or("Nothing is known about it.", |info| info.summary)
    }

    pub fn group(&self) -> CodingGroup {
        self.info().map_or(CodingGroup::Unidentified, |info| info.group)
    }

    fn kind(&self) -> ValueKind {
        self.info().map_or(ValueKind::Raw, |info| info.values)
    }

    /// The values to choose from, or none if the setting is a block of bytes. For a number these
    /// are all that fit.
    pub fn choices(&self) -> Vec<Vec<u8>> {
        let max = self.field.max();
        match self.kind() {
            _ if self.field.len != 1 => Vec::new(),
            ValueKind::Bool => vec![vec![0], vec![1]],
            ValueKind::Enum(values) => values
                .iter()
                .filter(|(value, _)| *value <= max)
                .map(|(value, _)| vec![*value])
                .collect(),
            _ => (0..=max).map(|value| vec![value]).collect(),
        }
    }

    /// Whether each value has a documented meaning, not just a number.
    pub fn has_named_values(&self) -> bool {
        self.field.len == 1 && matches!(self.kind(), ValueKind::Bool | ValueKind::Enum(_))
    }

    /// The value's meaning, or its bytes if it has none. Where several values mean the same, it
    /// says which one it is.
    pub fn describe(&self, value: &[u8]) -> String {
        let hex = hex(value).to_uppercase();
        let Some(meaning) = self.info().and_then(|info| info.describe_value(&hex)) else {
            return format!("0x{hex}");
        };
        let is_shared = matches!(self.kind(), ValueKind::Enum(values)
            if values.iter().filter(|(_, other)| *other == meaning).count() > 1);
        if is_shared { format!("{meaning} (0x{hex})") } else { meaning }
    }

    /// The values in one line, for the command line's list.
    pub fn describe_choices(&self) -> String {
        match self.kind() {
            _ if self.field.len != 1 => format!("0x and {} bytes in hex", self.field.len),
            ValueKind::Raw | ValueKind::Blob | ValueKind::Ascii => {
                format!("0x00 to 0x{:02X}", self.field.max())
            }
            ValueKind::Unsigned(_) => {
                format!("{} to {}", self.describe(&[0]), self.describe(&[self.field.max()]))
            }
            ValueKind::Bool | ValueKind::Enum(_) => {
                let choices = self.choices();
                choices.iter().map(|value| self.describe(value)).collect::<Vec<_>>().join(" | ")
            }
        }
    }

    /// The value that `text` names: as [`Self::describe`] shows it, in capitals or not, a number
    /// without its unit, or `0x` and the bytes in hex.
    pub fn parse(&self, text: &str) -> Result<Vec<u8>> {
        let text = text.trim();
        let wrong = || {
            Message::new(format!(
                "{} can't be \"{text}\"; its values: {}",
                self.id,
                self.describe_choices()
            ))
        };
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            return parse_hex(hex)
                .filter(|value| value.len() == self.field.len)
                .filter(|value| value.iter().all(|byte| *byte <= self.field.max()))
                .ok_or_else(wrong);
        }
        let text = text.to_lowercase();
        let is_number = matches!(self.kind(), ValueKind::Unsigned(_));
        let is_meant = |value: &Vec<u8>| {
            self.describe(value).to_lowercase() == text || is_number && value[0].to_string() == text
        };
        self.choices().into_iter().find(is_meant).ok_or_else(wrong)
    }
}

/// The bytes that `hex` stands for, two digits each.
pub fn parse_hex(hex: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> =
        hex.chars().map(|c| c.to_digit(16).map(|digit| digit as u8)).collect::<Option<_>>()?;
    let (pairs, rest) = digits.as_chunks();
    rest.is_empty().then(|| pairs.iter().map(|[high, low]| high << 4 | low).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    #[test]
    fn a_value_is_read_and_set_in_its_bits_only() {
        let mut zones = Zones::from([(0x2114, vec![0b1101_0111, 0xAA])]);
        let field = Field { zone: 0x2114, start: 0, len: 1, mask: 0b0110_0000 };
        assert_eq!(field.get(&zones), [0b10]);
        field.set(&mut zones, &[0b01]);
        assert_eq!(zones[&0x2114], [0b1011_0111, 0xAA]);
        assert_eq!(field.max(), 0b11);

        let block = Field { zone: 0x2114, start: 0, len: 2, mask: 0xFF };
        block.set(&mut zones, &[1, 2]);
        assert_eq!(block.get(&zones), [1, 2]);
    }

    #[test]
    fn values_are_given_as_they_are_shown() {
        let layout = testing::layout();
        let setting = |id| layout.find(id).map(|index| &layout.settings[index]).unwrap();

        let browser = setting("BZ3");
        assert_eq!(browser.parse("on"), Ok(vec![1]));
        assert_eq!(browser.parse(" Off "), Ok(vec![0]));
        assert_eq!(browser.parse("0x01"), Ok(vec![1]));
        assert!(browser.parse("0x02").is_err(), "more than its one bit");
        assert!(browser.parse("1").is_err());
        assert_eq!(browser.describe_choices(), "Off | On");

        let brand = setting("DME");
        assert_eq!(brand.parse("citroën"), Ok(vec![1]));
        assert_eq!(brand.describe(&[1]), "Citroën");

        let speed = setting("DRK");
        assert_eq!(speed.parse("180"), Ok(vec![180]));
        assert_eq!(speed.parse("180 km/h"), Ok(vec![180]));
        assert!(speed.parse("256").is_err());

        let block = setting("ERG_OVIP_VISIOPARK_TELE");
        assert_eq!(block.parse(&format!("0x{}", "ab".repeat(41))), Ok(vec![0xAB; 41]));
        assert!(block.parse("0xabab").is_err());
        assert!(block.choices().is_empty());
    }

    #[test]
    fn values_with_the_same_meaning_are_told_apart() {
        let layout = testing::layout();
        let slot = &layout.settings[layout.find("DSA").unwrap()];
        let choices: Vec<String> =
            slot.choices().iter().map(|value| slot.describe(value)).collect();
        assert!(choices.iter().any(|choice| choice.ends_with(')')));
        for (value, choice) in slot.choices().iter().zip(&choices) {
            assert_eq!(slot.parse(choice).as_ref(), Ok(value), "{choice}");
        }
    }

    #[test]
    fn choices_fit_the_field_and_a_value_without_a_meaning_is_shown_in_hex() {
        for setting in &testing::layout().settings {
            for value in setting.choices() {
                assert!(value[0] <= setting.field.max(), "{}", setting.id);
            }
        }
        let layout = testing::layout();
        let brand = &layout.settings[layout.find("D7L").unwrap()];
        assert_eq!(brand.describe(&[3]), "0x03");
    }

    #[test]
    fn hex_takes_whole_bytes() {
        assert_eq!(parse_hex("1f40"), Some(vec![0x1F, 0x40]));
        assert_eq!(parse_hex("1f4"), None);
        assert_eq!(parse_hex("xx"), None);
    }
}
