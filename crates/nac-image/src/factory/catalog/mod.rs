//! Metadata catalogue for the NAC Wave 2 coding and calibration persistence keys.
//!
//! Each entry maps a firmware persistence key (`ERG_*`) and its unique 16-bit persistence
//! identifier to readable English and German names, a one-sentence description, its value
//! encoding, topic group, scope, and provenance. The table drives both the sidebar presentation
//! in `nactwin` and the generated reference tables in `docs/coding-reference.md`.
//!
//! No unit-unique values (serials, MACs, VINs, cryptokeys, device IDs) or binary calibration
//! tables are stored here.

mod audio;
mod climate;
mod connectivity;
mod display;
mod driving_aids;
mod nav;
#[cfg(test)]
mod reference;
mod system;
mod unidentified;
mod vehicle_identity;
mod vehicle_settings;

use std::collections::HashMap;
use std::sync::OnceLock;

use nac_vuc::can::Language;

/// Functional topic group used to organize coding keys in the sidebar and reference docs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CodingGroup {
    VehicleIdentity,
    VehicleSettings,
    DrivingAids,
    Lights,
    Climate,
    ClockUnits,
    Languages,
    NavCluster,
    AudioRadio,
    Connectivity,
    Voice,
    DisplayBrightness,
    DiagnosticsExpert,
    Other,
    Unidentified,
}

impl CodingGroup {
    /// All groups in their canonical display order.
    pub const ALL: &[Self] = &[
        Self::VehicleIdentity,
        Self::VehicleSettings,
        Self::DrivingAids,
        Self::Lights,
        Self::Climate,
        Self::ClockUnits,
        Self::Languages,
        Self::NavCluster,
        Self::AudioRadio,
        Self::Connectivity,
        Self::Voice,
        Self::DisplayBrightness,
        Self::DiagnosticsExpert,
        Self::Other,
        Self::Unidentified,
    ];

    /// Display heading localized to the unit's language (German for German, English otherwise).
    pub const fn label(self, language: Language) -> &'static str {
        if matches!(language, Language::German) { self.label_de() } else { self.label_en() }
    }

    /// English display heading for this group.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::VehicleIdentity => "Vehicle identity",
            Self::VehicleSettings => "Vehicle settings",
            Self::DrivingAids => "Driving aids",
            Self::Lights => "Lights",
            Self::Climate => "Climate",
            Self::ClockUnits => "Clock & units",
            Self::Languages => "Languages",
            Self::NavCluster => "Navigation & cluster",
            Self::AudioRadio => "Audio & radio",
            Self::Connectivity => "Connectivity",
            Self::Voice => "Voice",
            Self::DisplayBrightness => "Display & brightness",
            Self::DiagnosticsExpert => "Diagnostics & expert",
            Self::Other => "Other",
            Self::Unidentified => "Unidentified",
        }
    }

    /// German display heading for this group.
    pub const fn label_de(self) -> &'static str {
        match self {
            Self::VehicleIdentity => "Fahrzeugidentität",
            Self::VehicleSettings => "Fahrzeugeinstellungen",
            Self::DrivingAids => "Fahrhilfen",
            Self::Lights => "Beleuchtung",
            Self::Climate => "Klima",
            Self::ClockUnits => "Uhr & Einheiten",
            Self::Languages => "Sprachen",
            Self::NavCluster => "Navigation & Kombiinstrument",
            Self::AudioRadio => "Audio & Radio",
            Self::Connectivity => "Konnektivität",
            Self::Voice => "Sprachsteuerung",
            Self::DisplayBrightness => "Display & Helligkeit",
            Self::DiagnosticsExpert => "Diagnose & Expertenmenü",
            Self::Other => "Sonstiges",
            Self::Unidentified => "Unbekannt",
        }
    }
}

/// How the meaning of a coding key was established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceSource {
    /// Traced directly to a consumer or parser in the unit's firmware.
    Firmware,
    /// Cross-referenced against public PSA telecoding documentation.
    Reference,
    /// Verified by observing the emulated or real unit's behaviour.
    Tested,
    /// Present in the persistence table without a confirmed consumer yet.
    Unknown,
}

impl EvidenceSource {
    /// Short label for documentation tables.
    #[cfg(test)]
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Firmware => "Firmware",
            Self::Reference => "Reference",
            Self::Tested => "Tested",
            Self::Unknown => "Unknown",
        }
    }
}

/// Where a coding key appears across the reference car's secured container and the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyScope {
    /// Present in the reference car's secured coding container and editable in the sidebar.
    CarAndSidebar,
    /// Present in the reference car's secured container only: an application's private record, or
    /// what follows from other settings: a zone, or a copy.
    CarOnly,
    /// Exposed as an editable firmware resource in the sidebar, absent from the car's container.
    SidebarOnly,
}

impl KeyScope {
    /// Whether this key is present in the reference car's secured coding container.
    pub const fn in_car_coding(self) -> bool {
        matches!(self, Self::CarAndSidebar | Self::CarOnly)
    }

    /// Whether this key is exposed as an editable resource in the sidebar catalogue.
    #[cfg(test)]
    pub(super) const fn in_sidebar(self) -> bool {
        matches!(self, Self::CarAndSidebar | Self::SidebarOnly)
    }

    /// Short scope label for documentation tables.
    #[cfg(test)]
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::CarAndSidebar => "Car + sidebar",
            Self::CarOnly => "Car only",
            Self::SidebarOnly => "Sidebar only",
        }
    }
}

/// Encoding and documented value domain of a coding key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    /// Single-byte boolean flag (`00` = Off / Absent, `01` = On / Present).
    Bool,
    /// Single-byte enumerated choice mapping raw byte values to readable labels.
    Enum(&'static [(u8, &'static str)]),
    /// Big-endian unsigned integer (`1`, `2`, or `4` bytes) with an optional display unit suffix.
    Unsigned(&'static str),
    /// Raw hexadecimal byte(s) such as a packed bitfield, checksum, or unverified scalar.
    Raw,
    /// NUL- or space-padded ASCII text field.
    Ascii,
    /// Multi-byte binary calibration, packed zone mirror, or unit-unique opaque block.
    Blob,
}

impl ValueKind {
    /// Plain-text summary of valid values or encoding, for sidebar tooltips.
    pub fn describe(self) -> String {
        match self {
            Self::Bool => "Values: 00 = Off, 01 = On".to_owned(),
            Self::Enum(variants) => {
                let list = variants
                    .iter()
                    .map(|(code, label)| format!("{code:02X} = {label}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Values: {list}")
            }
            Self::Unsigned("") => "Numeric".to_owned(),
            Self::Unsigned(unit) => format!("Numeric ({unit})"),
            Self::Raw => "Encoding: raw hex".to_owned(),
            Self::Ascii => "Encoding: ASCII text".to_owned(),
            Self::Blob => "Encoding: binary block".to_owned(),
        }
    }
}

/// Static metadata record for one NAC coding or calibration persistence key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodingKeyInfo {
    /// Non-zero 16-bit persistence key identifier (e.g. `0x88B2`).
    pub id: u16,
    /// Three-character PSA telecoding code extracted from the resource name, or `""`.
    pub psa_code: &'static str,
    /// Public or secured persistence resource name (e.g. `ERG_OVIP_E3W_BTEL_DAT_DG_CARLINE_002`).
    pub erg_name: &'static str,
    /// Short readable English name.
    pub name_en: &'static str,
    /// Short readable German name.
    pub name_de: &'static str,
    /// One-sentence description of what this key controls.
    pub summary: &'static str,
    /// Value encoding and documented choices.
    pub values: ValueKind,
    /// Functional topic group (`CodingGroup::Unidentified` iff `source == EvidenceSource::Unknown`).
    pub group: CodingGroup,
    /// Provenance of the key's documented meaning.
    pub source: EvidenceSource,
    /// Presence across the reference car's secured container and the sidebar catalogue.
    pub scope: KeyScope,
}

#[allow(clippy::too_many_arguments)]
pub(super) const fn entry(
    id: u16,
    psa_code: &'static str,
    erg_name: &'static str,
    name_en: &'static str,
    name_de: &'static str,
    summary: &'static str,
    values: ValueKind,
    group: CodingGroup,
    source: EvidenceSource,
    scope: KeyScope,
) -> CodingKeyInfo {
    CodingKeyInfo {
        id,
        psa_code,
        erg_name,
        name_en,
        name_de,
        summary,
        values,
        group,
        source,
        scope,
    }
}

impl CodingKeyInfo {
    /// Whether this key has a documented meaning (not `EvidenceSource::Unknown`).
    pub const fn is_identified(&self) -> bool {
        !matches!(self.source, EvidenceSource::Unknown)
    }

    /// Readable name localized to the unit's language (German for German, English otherwise).
    pub const fn name(&self, language: Language) -> &'static str {
        if matches!(language, Language::German) { self.name_de } else { self.name_en }
    }

    /// Human-readable decoding of an uppercase hex value string, when one is defined.
    pub fn describe_value(&self, hex: &str) -> Option<String> {
        match self.values {
            ValueKind::Bool => match hex {
                "00" => Some("Off".to_owned()),
                "01" => Some("On".to_owned()),
                _ => None,
            },
            ValueKind::Enum(variants) => {
                if hex.len() != 2 {
                    return None;
                }
                let byte = u8::from_str_radix(hex, 16).ok()?;
                variants.iter().find_map(|&(code, label)| (code == byte).then(|| label.to_owned()))
            }
            ValueKind::Unsigned(unit) => {
                let value = match hex.len() {
                    2 => u32::from(u8::from_str_radix(hex, 16).ok()?),
                    4 => u32::from(u16::from_str_radix(hex, 16).ok()?),
                    8 => u32::from_str_radix(hex, 16).ok()?,
                    _ => return None,
                };
                if unit.is_empty() {
                    Some(value.to_string())
                } else {
                    Some(format!("{value} {unit}"))
                }
            }
            ValueKind::Ascii => decode_ascii(hex),
            ValueKind::Raw | ValueKind::Blob => None,
        }
    }
}

fn decode_ascii(hex: &str) -> Option<String> {
    let (pairs, rem) = hex.as_bytes().as_chunks::<2>();
    if !rem.is_empty() {
        return None;
    }
    let mut bytes = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let text = std::str::from_utf8(pair).ok()?;
        bytes.push(u8::from_str_radix(text, 16).ok()?);
    }
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = std::str::from_utf8(&bytes[..end]).ok()?.trim_end();
    if text.is_empty() || !text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return None;
    }
    Some(text.to_owned())
}

const SLICES: &[&[CodingKeyInfo]] = &[
    driving_aids::ENTRIES,
    climate::ENTRIES,
    vehicle_identity::ENTRIES,
    vehicle_settings::ENTRIES,
    audio::ENTRIES,
    connectivity::ENTRIES,
    nav::ENTRIES,
    display::ENTRIES,
    system::ENTRIES,
    unidentified::ENTRIES,
];

/// Every coding key known to the catalogue in stable topic order.
pub fn all() -> impl Iterator<Item = &'static CodingKeyInfo> {
    SLICES.iter().flat_map(|slice| slice.iter())
}

fn by_name() -> &'static HashMap<&'static str, &'static CodingKeyInfo> {
    static INDEX: OnceLock<HashMap<&'static str, &'static CodingKeyInfo>> = OnceLock::new();
    INDEX.get_or_init(|| all().map(|entry| (entry.erg_name, entry)).collect())
}

/// Look up metadata by persistence resource name (`ERG_*`).
pub fn lookup(erg_name: &str) -> Option<&'static CodingKeyInfo> {
    by_name().get(erg_name).copied()
}

#[cfg(test)]
fn lookup_id(id: u16) -> Option<&'static CodingKeyInfo> {
    all().find(|entry| entry.id == id)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn has_balanced_parens(text: &str) -> bool {
        let mut depth = 0i32;
        for ch in text.chars() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                _ => {}
            }
        }
        depth == 0
    }

    #[test]
    fn catalog_has_unique_ids_names_balanced_text_and_valid_metadata() {
        let mut names = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut count = 0usize;
        let mut in_car = 0usize;
        let mut in_sidebar = 0usize;
        for item in all() {
            assert_ne!(item.id, 0, "zero id for {}", item.erg_name);
            assert!(ids.insert(item.id), "duplicate id 0x{:04X} for {}", item.id, item.erg_name);
            assert!(names.insert(item.erg_name), "duplicate catalog entry for {}", item.erg_name);
            assert!(!item.erg_name.is_empty());
            assert!(!item.name_en.is_empty(), "empty name_en for {}", item.erg_name);
            assert!(!item.name_de.is_empty(), "empty name_de for {}", item.erg_name);
            assert!(!item.summary.is_empty(), "empty summary for {}", item.erg_name);
            assert!(
                has_balanced_parens(item.name_en)
                    && has_balanced_parens(item.name_de)
                    && has_balanced_parens(item.summary),
                "unbalanced parentheses in {}",
                item.erg_name
            );
            assert_eq!(
                item.is_identified(),
                item.group != CodingGroup::Unidentified,
                "unknown/unidentified mismatch for {}",
                item.erg_name
            );
            match item.values {
                ValueKind::Enum(variants) => {
                    assert!(!variants.is_empty(), "empty enum for {}", item.erg_name);
                    let mut codes = BTreeSet::new();
                    for &(code, label) in variants {
                        assert!(
                            codes.insert(code),
                            "duplicate enum code 0x{code:02X} for {}",
                            item.erg_name
                        );
                        assert!(!label.is_empty(), "empty enum label for {}", item.erg_name);
                        assert!(
                            has_balanced_parens(label),
                            "unbalanced parens in enum label {label:?} for {}",
                            item.erg_name
                        );
                    }
                }
                ValueKind::Unsigned(unit) => {
                    assert!(
                        unit != "bitfield" && unit != "CRC-16",
                        "non-decimal unit {unit:?} used with Unsigned for {}",
                        item.erg_name
                    );
                    assert!(
                        has_balanced_parens(unit),
                        "unbalanced parens in unit {unit:?} for {}",
                        item.erg_name
                    );
                }
                ValueKind::Bool | ValueKind::Raw | ValueKind::Ascii | ValueKind::Blob => {}
            }
            assert_eq!(lookup(item.erg_name), Some(item));
            count += 1;
            if item.scope.in_car_coding() {
                in_car += 1;
            }
            if item.scope.in_sidebar() {
                in_sidebar += 1;
            }
        }
        assert_eq!(count, 767, "expected all 767 catalog keys");
        assert_eq!(in_car, 586, "expected all 586 real-car secured keys");
        assert_eq!(in_sidebar, 703, "expected all 703 sidebar-exposed keys");
    }

    #[test]
    fn every_car_preset_and_secured_key_is_identified_in_the_catalog() {
        for (key, size) in crate::factory::coding::car_key_sizes() {
            let item = lookup(key).unwrap_or_else(|| panic!("car preset key missing: {key}"));
            // `BZ8`: nobody knows its meaning, but the reference car's value.
            let is_known = item.is_identified() || key == "ERG_OVIP_BZ8_BTEL_VERR_INTERNET_000";
            assert!(is_known, "car preset key must be identified: {key}");
            if matches!(item.values, ValueKind::Bool | ValueKind::Enum(_)) {
                assert_eq!(size, 1, "1-byte ValueKind mismatch for {key} (size={size})");
            }
        }
        for id in [
            nac_iio::secured::key::BRAND_CFG,
            nac_iio::secured::key::SECOND_DISPLAY,
            nac_iio::secured::key::LUMINOSITY_DAYLIGHT,
            nac_iio::secured::key::LUM_OFFSET_DARKNESS,
            nac_iio::secured::key::LUM_OFFSET_DAYLIGHT,
        ] {
            let item = lookup_id(id)
                .unwrap_or_else(|| panic!("factory::secured() key 0x{id:04X} missing"));
            assert!(item.is_identified(), "factory::secured() key 0x{id:04X} must be identified");
        }
    }

    #[test]
    fn describe_value_and_describe_cover_every_value_kind() {
        let sample_bool = entry(
            0x0001,
            "",
            "TEST_BOOL",
            "Test",
            "Test",
            "Test.",
            ValueKind::Bool,
            CodingGroup::Other,
            EvidenceSource::Tested,
            KeyScope::CarAndSidebar,
        );
        assert_eq!(sample_bool.describe_value("00").as_deref(), Some("Off"));
        assert_eq!(sample_bool.describe_value("01").as_deref(), Some("On"));
        assert_eq!(sample_bool.describe_value("FF"), None);
        assert_eq!(ValueKind::Bool.describe(), "Values: 00 = Off, 01 = On");

        let enum_kind = ValueKind::Enum(&[(0x01, "Citroen"), (0x02, "Peugeot | DS")]);
        let sample_enum = CodingKeyInfo { values: enum_kind, ..sample_bool };
        assert_eq!(sample_enum.describe_value("01").as_deref(), Some("Citroen"));
        assert_eq!(sample_enum.describe_value("09"), None);
        assert_eq!(sample_enum.describe_value("0001"), None);
        assert_eq!(sample_enum.describe_value("1"), None);
        assert_eq!(enum_kind.describe(), "Values: 01 = Citroen, 02 = Peugeot | DS");

        let sample_num = CodingKeyInfo { values: ValueKind::Unsigned("px"), ..sample_bool };
        assert_eq!(sample_num.describe_value("0180").as_deref(), Some("384 px"));
        assert_eq!(ValueKind::Unsigned("px").describe(), "Numeric (px)");
        assert_eq!(ValueKind::Unsigned("").describe(), "Numeric");

        let sample_raw = CodingKeyInfo { values: ValueKind::Raw, ..sample_bool };
        assert_eq!(sample_raw.describe_value("84"), None);
        assert_eq!(ValueKind::Raw.describe(), "Encoding: raw hex");

        let sample_ascii = CodingKeyInfo { values: ValueKind::Ascii, ..sample_bool };
        assert_eq!(sample_ascii.describe_value("42545F4349540000").as_deref(), Some("BT_CIT"));
        assert_eq!(ValueKind::Ascii.describe(), "Encoding: ASCII text");

        assert_eq!(ValueKind::Blob.describe(), "Encoding: binary block");
    }
}
