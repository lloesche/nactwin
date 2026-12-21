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
use std::fmt::Write;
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
    /// Present in the reference car's secured container only (application-private record).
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
    /// Single-byte bitmask mapping bit indices (`0` = LSB `0x01`, `7` = MSB `0x80`) to labels.
    Bitflags(&'static [(u8, &'static str)]),
    /// Big-endian unsigned integer (`1`, `2`, or `4` bytes) with optional unit and valid bounds.
    Unsigned { unit: &'static str, min: Option<u32>, max: Option<u32> },
    /// Raw hexadecimal byte(s) such as an unmapped bitfield, checksum, or unverified scalar.
    Raw,
    /// NUL- or space-padded ASCII text field.
    Ascii,
    /// Multi-byte binary calibration, packed zone mirror, or unit-unique opaque block.
    Blob,
}

impl ValueKind {
    /// Plain-text summary of valid values or encoding, for sidebar tooltips.
    pub fn describe(self) -> String {
        self.format(false)
    }

    /// Format valid values or encoding as plain text (`markdown = false`) or Markdown table text.
    pub(super) fn format(self, markdown: bool) -> String {
        let esc = |s: &str| {
            if markdown { s.replace('|', "\\|").replace('\n', " ") } else { s.to_owned() }
        };
        match self {
            Self::Bool => {
                if markdown {
                    "`00` Off, `01` On".to_owned()
                } else {
                    "Values: 00 = Off, 01 = On".to_owned()
                }
            }
            Self::Enum(variants) => {
                let sep = if markdown { "; " } else { ", " };
                let list = variants
                    .iter()
                    .map(|(code, label)| {
                        if markdown {
                            format!("`{code:02X}` {}", esc(label))
                        } else {
                            format!("{code:02X} = {label}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(sep);
                if markdown { list } else { format!("Values: {list}") }
            }
            Self::Bitflags(bits) => {
                let sep = if markdown { "; " } else { ", " };
                let list = bits
                    .iter()
                    .map(|(bit, label)| {
                        if markdown {
                            format!("b{bit} {}", esc(label))
                        } else {
                            format!("b{bit} = {label}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(sep);
                if markdown { list } else { format!("Bits: {list}") }
            }
            Self::Unsigned { unit, min, max } => {
                let mut out = String::from(if markdown { "Unsigned" } else { "Numeric" });
                if !unit.is_empty() {
                    let _ = write!(out, " ({})", esc(unit));
                }
                match (min, max) {
                    (Some(lo), Some(hi)) => {
                        let prefix = if markdown { ", " } else { ", range " };
                        let _ = write!(out, "{prefix}{lo}..={hi}");
                    }
                    (Some(lo), None) => {
                        let prefix = if markdown { ", >= " } else { ", min " };
                        let _ = write!(out, "{prefix}{lo}");
                    }
                    (None, Some(hi)) => {
                        let prefix = if markdown { ", <= " } else { ", max " };
                        let _ = write!(out, "{prefix}{hi}");
                    }
                    (None, None) => {}
                }
                out
            }
            Self::Raw => {
                if markdown {
                    "Raw hex".to_owned()
                } else {
                    "Encoding: raw hex".to_owned()
                }
            }
            Self::Ascii => {
                if markdown {
                    "ASCII text".to_owned()
                } else {
                    "Encoding: ASCII text".to_owned()
                }
            }
            Self::Blob => {
                if markdown {
                    "Binary block".to_owned()
                } else {
                    "Encoding: binary block".to_owned()
                }
            }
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
            ValueKind::Bitflags(bits) => {
                if hex.len() != 2 {
                    return None;
                }
                let byte = u8::from_str_radix(hex, 16).ok()?;
                if byte == 0 {
                    return Some("None".to_owned());
                }
                let mut active = Vec::new();
                let mut known_mask = 0u8;
                for &(bit, label) in bits {
                    if bit < 8 {
                        let mask = 1u8 << bit;
                        known_mask |= mask;
                        if (byte & mask) != 0 {
                            active.push(label.to_owned());
                        }
                    }
                }
                let unknown = byte & !known_mask;
                if unknown != 0 {
                    active.push(format!("0x{unknown:02X}"));
                }
                Some(active.join(", "))
            }
            ValueKind::Unsigned { unit, .. } => {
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
    use std::path::Path;

    use super::reference::{DOC_BEGIN_MARKER, DOC_END_MARKER, render_reference_tables};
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
                ValueKind::Bitflags(bits) => {
                    assert!(!bits.is_empty(), "empty bitflags for {}", item.erg_name);
                    let mut seen = BTreeSet::new();
                    for &(bit, label) in bits {
                        assert!(bit < 8, "bit index {bit} out of range for {}", item.erg_name);
                        assert!(seen.insert(bit), "duplicate bit {bit} for {}", item.erg_name);
                        assert!(!label.is_empty(), "empty bit label for {}", item.erg_name);
                        assert!(
                            has_balanced_parens(label),
                            "unbalanced parens in bit label {label:?} for {}",
                            item.erg_name
                        );
                    }
                }
                ValueKind::Unsigned { unit, min, max } => {
                    assert!(
                        unit != "bitfield" && unit != "CRC-16",
                        "non-decimal unit {unit:?} used with Unsigned for {}",
                        item.erg_name
                    );
                    if let (Some(lo), Some(hi)) = (min, max) {
                        assert!(lo < hi, "invalid range {lo}..={hi} for {}", item.erg_name);
                    }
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
        assert_eq!(in_sidebar, 752, "expected all 752 sidebar-exposed keys");
    }

    #[test]
    fn every_car_preset_and_secured_key_is_identified_in_the_catalog() {
        for (key, size) in crate::factory::coding::car_key_sizes() {
            let item = lookup(key).unwrap_or_else(|| panic!("car preset key missing: {key}"));
            assert!(item.is_identified(), "car preset key must be identified: {key}");
            if matches!(item.values, ValueKind::Bool | ValueKind::Enum(_) | ValueKind::Bitflags(_))
            {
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
    fn describe_value_decodes_valid_inputs_and_preserves_unmapped_bits() {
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

        let sample_enum = CodingKeyInfo {
            values: ValueKind::Enum(&[(0x01, "Citroen"), (0x02, "Peugeot")]),
            ..sample_bool
        };
        assert_eq!(sample_enum.describe_value("01").as_deref(), Some("Citroen"));
        assert_eq!(sample_enum.describe_value("09"), None);
        assert_eq!(sample_enum.describe_value("0001"), None);
        assert_eq!(sample_enum.describe_value("1"), None);

        let sample_bits =
            CodingKeyInfo { values: ValueKind::Bitflags(&[(0, "A"), (2, "C")]), ..sample_bool };
        assert_eq!(sample_bits.describe_value("00").as_deref(), Some("None"));
        assert_eq!(sample_bits.describe_value("05").as_deref(), Some("A, C"));
        assert_eq!(sample_bits.describe_value("25").as_deref(), Some("A, C, 0x20"));
        assert_eq!(sample_bits.describe_value("20").as_deref(), Some("0x20"));

        let sample_num = CodingKeyInfo {
            values: ValueKind::Unsigned { unit: "px", min: Some(0), max: Some(800) },
            ..sample_bool
        };
        assert_eq!(sample_num.describe_value("0180").as_deref(), Some("384 px"));

        let sample_raw = CodingKeyInfo { values: ValueKind::Raw, ..sample_bool };
        assert_eq!(sample_raw.describe_value("84"), None);

        let sample_ascii = CodingKeyInfo { values: ValueKind::Ascii, ..sample_bool };
        assert_eq!(sample_ascii.describe_value("42545F4349540000").as_deref(), Some("BT_CIT"));
    }

    #[test]
    fn coding_reference_doc_matches_catalog() {
        let doc_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/coding-reference.md");
        let doc = std::fs::read_to_string(&doc_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", doc_path.display()))
            .replace("\r\n", "\n");
        let start =
            doc.find(DOC_BEGIN_MARKER).expect("docs/coding-reference.md missing BEGIN marker")
                + DOC_BEGIN_MARKER.len();
        let end = doc.find(DOC_END_MARKER).expect("docs/coding-reference.md missing END marker");
        assert!(start <= end, "coding-reference markers out of order");
        let actual = doc[start..end].trim();
        let expected = render_reference_tables();
        assert_eq!(
            actual,
            expected.trim(),
            "docs/coding-reference.md is out of sync with crates/nac-image/src/factory/catalog"
        );
    }
}
