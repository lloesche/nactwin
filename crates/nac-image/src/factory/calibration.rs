//! The unit's public persistence archive supplies both the coding catalogue and the
//! descriptors for a configurable-only install. The administrator leaves profiles intact.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Component, Path};

use super::coding::{self, Coding, CodingReport};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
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
const FACTORY: &str = "resource/public/public/key/factoryDefaultData.json";
const DEFAULTS: &str = "resource/public/public/key/configurableDefaultData.json";

// Only configurable defaults change. The full public install also processes the
// resource table and factory defaults while persistence clients are locked out.
const CONFIGURABLE_ONLY: &str = r#"{"public":"PersAdminCfgInstallRules_UpdateDefaultConfig"}"#;

fn checked_path(entry: &tar::Entry<'_, impl Read>) -> io::Result<std::path::PathBuf> {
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
        || path.components().any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid resource path"));
    }
    Ok(path)
}

fn catalogue(bytes: &[u8]) -> io::Result<coding::Resources> {
    let mut documents = BTreeMap::new();
    for entry in Archive::new(bytes).entries()? {
        let mut entry = entry?;
        let path = checked_path(&entry)?;
        let path = path.strip_prefix(".").unwrap_or(&path);
        if let Some(name) =
            [TABLE, FACTORY, DEFAULTS, RULES].into_iter().find(|name| path == Path::new(name))
        {
            let value =
                read_json(&mut entry, if name == DEFAULTS { MAX_DEFAULTS } else { MAX_TABLE })?;
            if !entry.header().entry_type().is_file() || documents.insert(name, value).is_some() {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("invalid {name}")));
            }
        }
    }
    let get = |name| {
        documents
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("missing {name}")))
    };
    get(RULES)?;
    coding::catalogue(get(TABLE)?, get(FACTORY)?, get(DEFAULTS)?)
}

/// Build the full set each time so deleting an override restores its original value.
pub fn vehicle_calibration(
    resources: impl Read,
    changes: &Coding,
) -> io::Result<(Vec<u8>, CodingReport)> {
    let bytes = unpack(resources)?;
    let (entries, report) = coding::effective(catalogue(&bytes)?, changes);
    Ok((package_bytes(&bytes, &entries)?, report))
}

fn unpack(resources: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    GzDecoder::new(resources).take(MAX_ARCHIVE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ARCHIVE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "resource archive too large"));
    }
    Ok(bytes)
}

fn package_bytes(bytes: &[u8], entries: &Coding) -> io::Result<Vec<u8>> {
    let mut source = Archive::new(bytes);
    let mut package = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let required = [RULES, TABLE, DEFAULTS].map(Path::new);
    let mut missing = BTreeSet::from(required);
    for entry in source.entries()? {
        let mut entry = entry?;
        let path = checked_path(&entry)?;
        let kind = entry.header().entry_type();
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
    entries: &Coding,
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
fn calibration_table(json: &str, entries: &Coding) -> io::Result<String> {
    let object = resources(json)?;
    let table: BTreeMap<String, &RawValue> = serde_json::from_str(&json[object.clone()])?;
    let mut selected = BTreeMap::new();
    for name in entries.keys() {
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

/// Keep unrelated configurable defaults verbatim. Explicit coding replaces an
/// existing configurable value, including when restoring a firmware default.
fn calibrated(json: &str, entries: &Coding) -> io::Result<String> {
    let object = resources(json)?;
    let mut existing: BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(&json[object.clone()])?;
    for (key, data) in entries {
        let item = serde_json::json!({"size": (data.len()/2).to_string(), "data": data});
        existing.insert(key.clone(), serde_json::value::to_raw_value(&item)?);
    }
    let mut result = json.to_owned();
    result.replace_range(object, &serde_json::to_string(&existing)?);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tar::Header;

    fn switches() -> Coding {
        ["ERG_OVIP_DAT_DG_ENGLISH", "ERG_OVIP_DAT_DG_GERMAN"]
            .map(|s| (s.to_owned(), "01".to_owned()))
            .into()
    }
    fn calibration(resources: impl Read, entries: &Coding) -> io::Result<Vec<u8>> {
        package_bytes(&unpack(resources)?, entries)
    }

    #[test]
    fn oversized_archives_and_public_documents_are_rejected() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        io::copy(&mut io::repeat(0).take(MAX_ARCHIVE + 1), &mut encoder).unwrap();
        let compressed = encoder.finish().unwrap();
        let err = calibration(compressed.as_slice(), &switches()).unwrap_err();
        assert_eq!(err.to_string(), "resource archive too large");

        for (path, limit) in [(DEFAULTS, MAX_DEFAULTS), (TABLE, MAX_TABLE)] {
            let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
            let mut header = Header::new_gnu();
            header.set_size(limit + 1);
            archive.append_data(&mut header, path, io::repeat(0).take(limit + 1)).unwrap();
            let source = archive.into_inner().unwrap().finish().unwrap();
            let err = calibration(source.as_slice(), &switches()).unwrap_err();
            assert!(err.to_string().contains("oversized"));
        }
    }

    #[test]
    fn the_table_keeps_only_the_requested_descriptors() {
        let json = r#"{"version":1,"resources":{"other":{},"A":{"size": 1}}}"#;
        assert_eq!(
            calibration_table(json, &Coding::from([("A".into(), "01".into())])).unwrap(),
            r#"{"version":1,"resources":{"A":{"size": 1}}}"#
        );
    }

    #[test]
    fn every_calibration_entry_needs_a_descriptor() {
        assert!(
            calibration_table(r#"{"resources":{}}"#, &Coding::from([("A".into(), "01".into())]))
                .is_err()
        );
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
            let missing = calibration(package(&files).as_slice(), &switches()).unwrap_err();
            assert!(missing.to_string().contains(path));
            files.extend([(path, data), (path, data)]);
            let duplicate = calibration(package(&files).as_slice(), &switches()).unwrap_err();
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
        assert!(
            calibration(source.as_slice(), &switches()).unwrap_err().to_string().contains(RULES)
        );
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
            let err = calibration(source.as_slice(), &switches()).unwrap_err();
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
        let generated = calibration(source.as_slice(), &switches()).unwrap();
        assert_eq!(generated, calibration(source.as_slice(), &switches()).unwrap());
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
        assert_eq!(
            contents[Path::new(TABLE)],
            calibration_table(DESCRIPTORS, &switches()).unwrap()
        );
        assert_eq!(
            contents[Path::new(DEFAULTS)],
            calibrated(r#"{"resources":{}}"#, &switches()).unwrap()
        );
    }

    fn demo_package() -> Vec<u8> {
        let mut table = BTreeMap::new();
        let mut factory = BTreeMap::new();
        for (key, size) in coding::car_key_sizes().chain([("extra", 2)]) {
            let permission = if key == "ERG_OVIP_LOADING_SETUP_HWCONFIG" { "RO" } else { "RW" };
            table.insert(
                key,
                serde_json::json!({
                    "responsible":"ovip-core-ssw-diag-telecoding",
                    "permission":permission,
                    "max_size":size.to_string()
                }),
            );
            factory
                .insert(key, serde_json::json!({"size":size.to_string(),"data":"00".repeat(size)}));
        }
        let variants = "ERG_OVIP_LOADING_SETUP_VARIANTS";
        table.insert(
            variants,
            serde_json::json!({
                "permission":"RO","max_size":"10","storage":"hwinfo"
            }),
        );
        factory.insert(variants, serde_json::json!({"size":"10","data":"1234A1567890ABCDEF12"}));
        let descriptors = serde_json::json!({"resources": table}).to_string();
        let defaults = serde_json::json!({"resources": factory}).to_string();
        package(&[
            (RULES, "old"),
            (TABLE, &descriptors),
            (FACTORY, &defaults),
            (DEFAULTS, r#"{"resources":{"extra":{"size":"2","data":"1234"}}}"#),
        ])
    }

    fn unpack_json(bytes: &[u8]) -> BTreeMap<std::path::PathBuf, serde_json::Value> {
        let mut files = BTreeMap::new();
        for entry in Archive::new(GzDecoder::new(bytes)).entries().unwrap() {
            let entry = entry.unwrap();
            let path = entry.path().unwrap().into_owned();
            let value: serde_json::Value = serde_json::from_reader(entry).unwrap();
            files.insert(path, value);
        }
        files
    }

    #[test]
    fn a_saved_override_cannot_change_the_hardware_variant() {
        let source = demo_package();
        let variants = "ERG_OVIP_LOADING_SETUP_VARIANTS";
        let changes = Coding::from([(variants.into(), "00".repeat(10))]);
        let (bytes, report) = vehicle_calibration(source.as_slice(), &changes).unwrap();
        assert!(!report.catalogue.contains_key(variants));
        assert_eq!(report.ignored, [variants]);
        assert_eq!(
            unpack_json(&bytes)[Path::new(DEFAULTS)]["resources"][variants]["data"],
            "1637BD567890ABCDEF12"
        );
    }

    #[test]
    fn resetting_the_switch_keeps_the_hardware_and_preserves_unrelated_bits() {
        let source = demo_package();
        let variants = "ERG_OVIP_LOADING_SETUP_VARIANTS";
        let switch = "ERG_DUZ_BTEL_DIAG_ML_ON_OFF_000";
        let (car, report) = vehicle_calibration(source.as_slice(), &Coding::new()).unwrap();
        let changes = Coding::from([(switch.into(), report.catalogue[switch].factory.clone())]);
        let (factory, _) = vehicle_calibration(source.as_slice(), &changes).unwrap();
        for (bytes, expected) in [(factory, "00"), (car, "01")] {
            let files = unpack_json(&bytes);
            let resources = &files[Path::new(DEFAULTS)]["resources"];
            assert_eq!(resources[variants]["data"], "1637BD567890ABCDEF12");
            assert_eq!(resources[switch]["data"], expected);
        }
    }

    #[test]
    fn only_valid_changes_affect_the_package_hash() {
        let source = demo_package();
        let build = |changes: &Coding| vehicle_calibration(source.as_slice(), changes).unwrap();
        let (full, _) = build(&Coding::new());
        let changes = Coding::from([("extra".into(), "ABCD".into())]);
        let (changed, report) = build(&changes);
        assert_ne!(changed, full);
        assert_eq!(report.catalogue["extra"].car, "1234");
        assert!(report.ignored.is_empty());
        let mut mixed = changes;
        mixed.insert("ERG_OVIP_DG5_BTEL_CLIM_ACTIVATION_000".into(), "02".into());
        let (archive, report) = build(&mixed);
        assert_eq!(archive, changed);
        assert_eq!(report.ignored, ["ERG_OVIP_DG5_BTEL_CLIM_ACTIVATION_000"]);
        for (key, value) in [("old", "00"), ("extra", "GGGG"), ("extra", "00")] {
            let (archive, report) = build(&Coding::from([(key.into(), value.into())]));
            assert_eq!(archive, full);
            assert_eq!(report.ignored, [key]);
        }
    }

    #[test]
    fn the_package_writes_off_explicitly_and_restores_the_configurable_default() {
        let source = demo_package();
        let build = |changes: &Coding| vehicle_calibration(source.as_slice(), changes).unwrap().0;
        let full = build(&Coding::new());
        let flag = "ERG_OVIP_DG5_BTEL_CLIM_ACTIVATION_000";
        let off = Coding::from([(flag.into(), "00".into()), ("extra".into(), "0022".into())]);
        let changed = unpack_json(&build(&off));
        let overrides = &changed[Path::new(DEFAULTS)]["resources"];
        assert_eq!(overrides[flag]["data"], "00");
        assert_eq!(overrides["extra"]["data"], "0022");
        let files = unpack_json(&full);
        let resources = files[Path::new(DEFAULTS)]["resources"].as_object().unwrap();
        assert_eq!(resources[flag]["data"], "01");
        assert_eq!(resources["extra"]["data"], "1234");
        assert_eq!(resources["ERG_DSN_BTEL_DATE_TIME_DISP_000"]["data"], "00");
        assert_eq!(resources["ERG_DSO_BTEL_DATE_TIME_MENU_000"]["data"], "01");
        assert_eq!(resources["ERG_DTO_BTEL_DATE_TIME_SYNC_000"]["data"], "01");
        assert_eq!(resources["ERG_DTP_BTEL_DATE_TIME_SYNC_INIT_000"]["data"], "01");
        assert_eq!(resources["ERG_DTQ_BTEL_DATE_TIME_ZONE_INIT_000"]["data"], "34");
        assert_eq!(resources["ERG_OVIP_BTEL_BT"]["data"], "01");
        assert_eq!(resources["ERG_OVIP_APW_BTEL_OPTION_BLUETOOTH_000"]["data"], "01");
        assert_eq!(resources["ERG_DSH_BTEL_AMBIANCE_DEFAULT_000"]["data"], "04");
        assert_eq!(resources["ERG_OVIP_DAT_DG_GERMAN"]["data"], "01");
        assert_eq!(resources["ERG_OVIP_DAT_DG_SIMPLIFIED_CHINESE"]["data"], "00");
        assert_eq!(resources["ERG_OVIP_E3W_BTEL_DAT_DG_CARLINE_002"]["data"], "07");
        assert_eq!(resources["ERG_OVIP_BTEL_OPTION_EXPORT_MEDIA_000"]["data"], "01");
        assert_eq!(resources["ERG_OVIP_LOADING_SETUP_HWCONFIG"]["data"], "0504BB00000000000000");
        let table = files[Path::new(TABLE)]["resources"].as_object().unwrap();
        assert_eq!(resources.len(), table.len());
    }
}
