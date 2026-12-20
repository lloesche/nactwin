//! The emulated car's vehicle calibration (language and display coding). The firmware's
//! public resource table already defines the switches for each language. The persistence
//! administrator installs configurable defaults alongside the firmware's factory defaults,
//! preserving user choices.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Component, Path};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use nac_vuc::can::Language;
use serde_json::value::RawValue;
use tar::{Archive, Builder};

// Emulator limits. The production resource archive expands to 2.6 MiB, of which
// 182 KiB is the public table and 5.6 KiB the public configurable defaults object.
const MAX_ARCHIVE: u64 = 8 * 1024 * 1024;
const MAX_TABLE: u64 = 512 * 1024;
const MAX_DEFAULTS: u64 = 64 * 1024;
/// The public part of the update medium's resource installation archive.
const RULES: &str = "resource/public/installRules.json";
const TABLE: &str = "resource/public/public/resourceconfiguration.json";
const DEFAULTS: &str = "resource/public/public/key/configurableDefaultData.json";

// Only configurable defaults change. The full public install also processes the
// resource table and factory defaults while persistence clients are locked out.
const CONFIGURABLE_ONLY: &str = r#"{"public":"PersAdminCfgInstallRules_UpdateDefaultConfig"}"#;

/// One public persistence key-value default installed into the unit's calibration archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CalibrationEntry {
    key: &'static str,
    size: usize,
    data: &'static str,
}

impl CalibrationEntry {
    /// A 1-byte enabled flag (`size = 1`, `data = "01"`).
    const fn flag(key: &'static str) -> Self {
        Self { key, size: 1, data: "01" }
    }
}

/// Display defaults for the touchscreen and secondary 12" panoramic instrument cluster:
/// - `ERG_DSN_BTEL_DATE_TIME_DISP_000`: show the clock in the touchscreen status bar.
/// - `ERG_DSO_BTEL_DATE_TIME_MENU_000`: show the date and time settings.
/// - `ERG_DTO_BTEL_DATE_TIME_SYNC_000`: offer GPS clock synchronization.
/// - `ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000`: enable sync until the user chooses otherwise.
/// - `ERG_DTQ_BTEL_DATE_TIME_ZONE_INIT_000`: Berlin standard time (52 quarter-hours from UTC−12).
/// - `ERG_OVIP_LOADING_SETUP_HWCONFIG` byte 2 bit 1 (`0x02`): hardware capability `VIDEO_OUT`
///   (LVDS2 output fitted).
/// - `ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000`: secondary cluster display fitted.
/// - `ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000`: enable the media export to the cluster (`0x328`).
/// - `D9G`, `D9H`, `D9I`, `DLD`, `DM4`, `BT5`: CAN navigation guidance and speed-limit export to
///   the instrument cluster.
const DISPLAY_CALIBRATION: &[CalibrationEntry] = &[
    CalibrationEntry {
        key: "ERG_OVIP_LOADING_SETUP_HWCONFIG",
        size: 10,
        data: "00000200000000000000",
    },
    CalibrationEntry::flag("ERG_DSN_BTEL_DATE_TIME_DISP_000"),
    CalibrationEntry::flag("ERG_DSO_BTEL_DATE_TIME_MENU_000"),
    CalibrationEntry::flag("ERG_DTO_BTEL_DATE_TIME_SYNC_000"),
    CalibrationEntry::flag("ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000"),
    CalibrationEntry { key: "ERG_DTQ_BTEL_DATE_TIME_ZONE_INIT_000", size: 1, data: "34" },
    CalibrationEntry::flag("ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000"),
    CalibrationEntry::flag("ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000"),
    CalibrationEntry::flag("ERG_OVIP_D9G_BTEL_ATT_DG_EXP_NAV_CSR_000"),
    CalibrationEntry::flag("ERG_OVIP_D9H_BTEL_ATT_DG_EXP_NAV_CAR_000"),
    CalibrationEntry::flag("ERG_OVIP_D9I_BTEL_ATT_DG_EXP_NAV_JVAR_000"),
    CalibrationEntry::flag("ERG_OVIP_DLD_BTEL_DG_EXP_NAV_JVRP16_000"),
    CalibrationEntry::flag("ERG_OVIP_DM4_BTEL_ATT_DG_EXP_NAV_ILV_000"),
    CalibrationEntry::flag("ERG_OVIP_BT5_BTEL_ATT_DG_VITESSE_LIMIT_000"),
];

/// Builds the emulated vehicle's public calibration package (display-language switches plus
/// touchscreen clock, secondary cluster, and CAN media and navigation export coding).
pub fn vehicle_calibration(resources: impl Read) -> io::Result<Vec<u8>> {
    let entries = Language::SWITCHES
        .iter()
        .copied()
        .map(CalibrationEntry::flag)
        .chain(DISPLAY_CALIBRATION.iter().copied());
    calibration(resources, &entries.collect::<Vec<_>>())
}

/// Builds a public calibration package for the persistence administrator. The application
/// and group installation rules are empty so this never reinstalls unrelated applications.
fn calibration(resources: impl Read, entries: &[CalibrationEntry]) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    GzDecoder::new(resources).take(MAX_ARCHIVE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ARCHIVE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "resource archive too large"));
    }
    let mut source = Archive::new(bytes.as_slice());
    let mut package = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let required = [RULES, TABLE, DEFAULTS].map(Path::new);
    let mut missing = BTreeSet::from(required);
    for entry in source.entries()? {
        let mut entry = entry?;
        // The production bundle contains only files and directories. Sparse files could
        // expand beyond the decompressed archive's size.
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected resource type"));
        }
        // The output carries the raw header, without GNU or PAX path overrides.
        // Never classify one name and hand the firmware a different one.
        let path = entry.path()?.into_owned();
        if entry.path_bytes() != entry.header().path_bytes()
            || path
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid resource path"));
        }
        let path = path.strip_prefix(".").unwrap_or(&path);
        let mut header = entry.header().clone();
        if required.contains(&path) && (!kind.is_file() || !missing.remove(path)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid or duplicate {}", path.display()),
            ));
        }
        let Some(data) = replacement(path, &mut entry, entries)? else {
            if path.starts_with("resource/public") {
                package.append(&header, entry)?;
            }
            continue;
        };
        header.set_size(data.len() as u64);
        header.set_cksum();
        package.append(&header, data.as_bytes())?;
    }
    if let Some(path) = missing.first() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("missing {}", path.display()),
        ));
    }
    package.into_inner()?.finish()
}

fn replacement(
    path: &Path,
    entry: &mut tar::Entry<'_, impl Read>,
    entries: &[CalibrationEntry],
) -> io::Result<Option<String>> {
    Ok(Some(if path == Path::new(DEFAULTS) {
        calibrated(&read_json(entry, MAX_DEFAULTS)?, entries)?
    } else if path == Path::new(TABLE) {
        calibration_table(&read_json(entry, MAX_TABLE)?, entries)?
    } else if path == Path::new(RULES) {
        CONFIGURABLE_ONLY.to_owned()
    } else if path == Path::new("resource/apps/installRules.json")
        || path == Path::new("resource/groups/installRules.json")
    {
        "{}".to_owned()
    } else {
        return Ok(None);
    }))
}

fn read_json(entry: &mut tar::Entry<'_, impl Read>, limit: u64) -> io::Result<String> {
    if entry.size() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized public resource document",
        ));
    }
    let mut json = String::new();
    entry.read_to_string(&mut json)?;
    Ok(json)
}

fn resources(json: &str) -> io::Result<Range<usize>> {
    let document: BTreeMap<String, &RawValue> = serde_json::from_str(json)?;
    let object = document.get("resources").map(|value| value.get()).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing public resources object")
    })?;
    let start = object.as_ptr().addr() - json.as_ptr().addr();
    Ok(start..start + object.len())
}

/// The administrator walks every descriptor under the global lock, even with a
/// configurable-only rule. Supply just the calibration descriptors in their original form.
fn calibration_table(json: &str, entries: &[CalibrationEntry]) -> io::Result<String> {
    let object = resources(json)?;
    let table: BTreeMap<String, &RawValue> = serde_json::from_str(&json[object.clone()])?;
    let mut selected = BTreeMap::new();
    for entry in entries {
        let name = entry.key;
        let descriptor = table.get(name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("missing calibration descriptor {name}"),
            )
        })?;
        selected.insert(name, descriptor);
    }
    let mut result = json.to_owned();
    result.replace_range(object, &serde_json::to_string(&selected)?);
    Ok(result)
}

/// Insert just the missing calibration entries. Borrow the original JSON object so all other defaults
/// keep their spelling, order, whitespace and values, including any explicit factory coding.
fn calibrated(json: &str, entries: &[CalibrationEntry]) -> io::Result<String> {
    let object = resources(json)?;
    let existing: BTreeMap<String, &RawValue> = serde_json::from_str(&json[object.clone()])?;
    let mut additions = BTreeMap::new();
    for &entry in entries {
        if !existing.contains_key(entry.key) {
            additions.insert(
                entry.key,
                serde_json::json!({"size": entry.size.to_string(), "data": entry.data}),
            );
        }
    }
    if additions.is_empty() {
        return Ok(json.to_owned());
    }
    let encoded = serde_json::to_string(&additions)?;
    // Parsing as a map guarantees the borrowed JSON slice starts with the opening brace.
    let start = object.start + 1;
    let mut result = json.to_owned();
    if !existing.is_empty() {
        result.insert(start, ',');
    }
    result.insert_str(start, &encoded[1..encoded.len() - 1]);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tar::Header;

    const SWITCHES: &[CalibrationEntry] = &[
        CalibrationEntry::flag("ERG_OVIP_DAT_DG_ENGLISH"),
        CalibrationEntry::flag("ERG_OVIP_DAT_DG_GERMAN"),
    ];

    #[test]
    fn only_missing_switches_are_added_and_a_second_pass_is_identical() {
        let old = r#"{"version": "1","resources" : {
            "other" : {"data":"03"}, "ERG_OVIP_DAT_DG_ENGLISH":{"size":"1","data":"00"}
        }}"#;
        let all: Vec<CalibrationEntry> =
            SWITCHES.iter().chain(DISPLAY_CALIBRATION).copied().collect();
        let new = calibrated(old, &all).unwrap();
        assert!(new.ends_with(old.split_once(" : {").unwrap().1));
        assert_eq!(calibrated(&new, &all).unwrap(), new);
        let parsed: serde_json::Value = serde_json::from_str(&new).unwrap();
        let resources = &parsed["resources"];
        assert_eq!(resources.as_object().unwrap().len(), all.len() + 1);
        assert_eq!(resources["ERG_OVIP_DAT_DG_ENGLISH"]["data"], "00");
        assert_eq!(resources["ERG_OVIP_DAT_DG_GERMAN"]["data"], "01");
        assert_eq!(resources["ERG_OVIP_LOADING_SETUP_HWCONFIG"]["size"], "10");
        assert_eq!(resources["ERG_OVIP_LOADING_SETUP_HWCONFIG"]["data"], "00000200000000000000");
        assert_eq!(resources["ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000"]["data"], "01");
        assert!(calibrated("{}", SWITCHES).is_err());
    }

    #[test]
    fn oversized_archives_and_public_documents_are_rejected() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        io::copy(&mut io::repeat(0).take(MAX_ARCHIVE + 1), &mut encoder).unwrap();
        let compressed = encoder.finish().unwrap();
        let err = calibration(compressed.as_slice(), SWITCHES).unwrap_err();
        assert_eq!(err.to_string(), "resource archive too large");

        for (path, limit) in [(DEFAULTS, MAX_DEFAULTS), (TABLE, MAX_TABLE)] {
            let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
            let mut header = Header::new_gnu();
            header.set_size(limit + 1);
            archive.append_data(&mut header, path, io::repeat(0).take(limit + 1)).unwrap();
            let source = archive.into_inner().unwrap().finish().unwrap();
            let err = calibration(source.as_slice(), SWITCHES).unwrap_err();
            assert!(err.to_string().contains("oversized"));
        }
    }

    #[test]
    fn the_table_keeps_only_the_requested_descriptors() {
        let json = r#"{"version":1,"resources":{"other":{},"A":{"size": 1}}}"#;
        assert_eq!(
            calibration_table(json, &[CalibrationEntry::flag("A")]).unwrap(),
            r#"{"version":1,"resources":{"A":{"size": 1}}}"#
        );
    }

    #[test]
    fn every_calibration_entry_needs_a_descriptor() {
        assert!(calibration_table(r#"{"resources":{}}"#, &[CalibrationEntry::flag("A")]).is_err());
    }

    const DESCRIPTORS: &str = r#"{"resources":{
        "ERG_OVIP_DAT_DG_ENGLISH":{},"ERG_OVIP_DAT_DG_GERMAN":{},"other":{}
    }}"#;

    fn package(files: &[(&str, &str)]) -> Vec<u8> {
        let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for &(path, data) in files {
            let mut header = Header::new_gnu();
            header.set_size(data.len() as u64);
            archive.append_data(&mut header, path, data.as_bytes()).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn required_files_must_appear_once_as_files() {
        let required = [(RULES, "old"), (TABLE, DESCRIPTORS), (DEFAULTS, r#"{"resources":{}}"#)];
        for &(path, data) in &required {
            let mut files = required.to_vec();
            files.retain(|&(name, _)| name != path);
            let missing = calibration(package(&files).as_slice(), SWITCHES).unwrap_err();
            assert!(missing.to_string().contains(path));
            files.extend([(path, data), (path, data)]);
            let duplicate = calibration(package(&files).as_slice(), SWITCHES).unwrap_err();
            assert!(duplicate.to_string().contains(path));
        }
    }

    #[test]
    fn a_directory_cannot_replace_the_public_rules() {
        let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_size(0);
        archive.append_data(&mut header, RULES, io::empty()).unwrap();
        let source = archive.into_inner().unwrap().finish().unwrap();
        assert!(calibration(source.as_slice(), SWITCHES).unwrap_err().to_string().contains(RULES));
    }

    #[test]
    fn public_files_cannot_escape_their_directory_or_override_the_header_name() {
        let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = Header::new_gnu();
        let path = b"resource/public/../other";
        header.as_mut_bytes()[..path.len()].copy_from_slice(path);
        header.set_size(0);
        header.set_cksum();
        archive.append(&header, io::empty()).unwrap();
        let traversal = archive.into_inner().unwrap().finish().unwrap();
        let long = package(&[(&format!("resource/public/{}", "x".repeat(110)), "")]);
        for source in [traversal, long] {
            let err = calibration(source.as_slice(), SWITCHES).unwrap_err();
            assert_eq!(err.to_string(), "invalid resource path");
        }
    }

    #[test]
    fn only_public_configurable_defaults_are_installed() {
        let source = package(&[
            ("./resource/public/public/other", "other  \n"),
            ("./resource/public/installRules.json", "old"),
            ("./resource/groups/installRules.json", "old"),
            ("./resource/apps/installRules.json", "old"),
            ("./resource/apps/unrelated", "discard"),
            (DEFAULTS, r#"{"resources":{}}"#),
            (TABLE, DESCRIPTORS),
        ]);
        let generated = calibration(source.as_slice(), SWITCHES).unwrap();
        assert_eq!(generated, calibration(source.as_slice(), SWITCHES).unwrap());
        let mut archive = Archive::new(GzDecoder::new(generated.as_slice()));
        let mut contents = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().into_owned();
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            assert!(contents.insert(path, text).is_none());
        }
        assert_eq!(contents.len(), 6);
        assert_eq!(contents[Path::new("resource/public/public/other")], "other  \n");
        let rule: serde_json::Value = serde_json::from_str(&contents[Path::new(RULES)]).unwrap();
        assert_eq!(rule["public"], "PersAdminCfgInstallRules_UpdateDefaultConfig");
        assert_eq!(contents[Path::new("resource/groups/installRules.json")], "{}");
        assert_eq!(contents[Path::new("resource/apps/installRules.json")], "{}");
        assert_eq!(contents[Path::new(TABLE)], calibration_table(DESCRIPTORS, SWITCHES).unwrap());
        assert_eq!(
            contents[Path::new(DEFAULTS)],
            calibrated(r#"{"resources":{}}"#, SWITCHES).unwrap()
        );
    }

    #[test]
    fn vehicle_calibration_carries_languages_and_display_coding_together() {
        let keys =
            Language::SWITCHES.iter().copied().chain(DISPLAY_CALIBRATION.iter().map(|e| e.key));
        let table: BTreeMap<_, _> = keys.map(|key| (key, serde_json::json!({}))).collect();
        let descriptors = serde_json::json!({"resources": table}).to_string();
        let source =
            package(&[(RULES, "old"), (TABLE, &descriptors), (DEFAULTS, r#"{"resources":{}}"#)]);
        let full = vehicle_calibration(source.as_slice()).unwrap();
        let mut archive = Archive::new(GzDecoder::new(full.as_slice()));
        let mut files = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let path = entry.path().unwrap().into_owned();
            let value: serde_json::Value = serde_json::from_reader(entry).unwrap();
            files.insert(path, value);
        }
        let resources = files[Path::new(DEFAULTS)]["resources"].as_object().unwrap();
        assert_eq!(resources["ERG_DSN_BTEL_DATE_TIME_DISP_000"]["data"], "01");
        assert_eq!(resources["ERG_DSO_BTEL_DATE_TIME_MENU_000"]["data"], "01");
        assert_eq!(resources["ERG_DTO_BTEL_DATE_TIME_SYNC_000"]["data"], "01");
        assert_eq!(resources["ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000"]["data"], "01");
        assert_eq!(resources["ERG_DTQ_BTEL_DATE_TIME_ZONE_INIT_000"]["data"], "34");
        assert_eq!(resources.len(), Language::SWITCHES.len() + DISPLAY_CALIBRATION.len());
        assert_eq!(resources["ERG_OVIP_DAT_DG_GERMAN"]["data"], "01");
        assert_eq!(resources["ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000"]["data"], "01");
        assert_eq!(resources["ERG_OVIP_LOADING_SETUP_HWCONFIG"]["data"], "00000200000000000000");
        assert_eq!(files[Path::new(TABLE)]["resources"], serde_json::json!(table));
    }
}
