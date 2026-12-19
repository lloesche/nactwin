//! The emulated car's vehicle calibration (display languages and cluster coding). The firmware's
//! public resource table already defines the switches for each language. The persistence
//! administrator installs configurable defaults alongside the firmware's factory defaults,
//! preserving user choices.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use nac_vuc::can::Language;
use serde_json::value::RawValue;
use tar::{Archive, Builder};

// Emulator limits. The production resource archive expands to 2.6 MiB, of which
// 5.6 KiB is the public configurable defaults object.
const MAX_ARCHIVE: u64 = 8 * 1024 * 1024;
const MAX_DEFAULTS: u64 = 64 * 1024;
/// Public configurable defaults in the update medium's resource installation archive.
const DEFAULTS: &str = "resource/public/public/key/configurableDefaultData.json";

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

/// Vehicle calibration defaults for the secondary 12" panoramic instrument cluster:
/// - `ERG_OVIP_LOADING_SETUP_HWCONFIG` byte 2 bit 1 (`0x02`): hardware capability `VIDEO_OUT`
///   (LVDS2 output fitted).
/// - `ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000`: secondary cluster display fitted.
/// - `D9G`, `D9H`, `D9I`, `DLD`, `DM4`, `BT5`: CAN navigation guidance and speed-limit export to
///   the instrument cluster.
const CLUSTER_CALIBRATION: &[CalibrationEntry] = &[
    CalibrationEntry {
        key: "ERG_OVIP_LOADING_SETUP_HWCONFIG",
        size: 10,
        data: "00000200000000000000",
    },
    CalibrationEntry::flag("ERG_OVIP_DBZ_BTEL_ATT_DG_ECRAN_SECOND_000"),
    CalibrationEntry::flag("ERG_OVIP_D9G_BTEL_ATT_DG_EXP_NAV_CSR_000"),
    CalibrationEntry::flag("ERG_OVIP_D9H_BTEL_ATT_DG_EXP_NAV_CAR_000"),
    CalibrationEntry::flag("ERG_OVIP_D9I_BTEL_ATT_DG_EXP_NAV_JVAR_000"),
    CalibrationEntry::flag("ERG_OVIP_DLD_BTEL_DG_EXP_NAV_JVRP16_000"),
    CalibrationEntry::flag("ERG_OVIP_DM4_BTEL_ATT_DG_EXP_NAV_ILV_000"),
    CalibrationEntry::flag("ERG_OVIP_BT5_BTEL_ATT_DG_VITESSE_LIMIT_000"),
];

/// Builds the emulated vehicle's public calibration package (display-language switches plus
/// secondary cluster and CAN navigation-export coding) for the persistence administrator.
pub fn vehicle_calibration(resources: impl Read) -> io::Result<Vec<u8>> {
    let entries = Language::SWITCHES
        .iter()
        .copied()
        .map(CalibrationEntry::flag)
        .chain(CLUSTER_CALIBRATION.iter().copied());
    calibration(resources, entries)
}

/// Builds a public calibration package for the persistence administrator. The application
/// and group installation rules are empty so this never reinstalls unrelated applications.
fn calibration(
    resources: impl Read,
    entries: impl IntoIterator<Item = CalibrationEntry>,
) -> io::Result<Vec<u8>> {
    let entries: Vec<CalibrationEntry> = entries.into_iter().collect();
    let mut bytes = Vec::new();
    GzDecoder::new(resources).take(MAX_ARCHIVE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ARCHIVE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "resource archive too large"));
    }
    let mut source = Archive::new(bytes.as_slice());
    let mut package = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let mut found = false;
    for entry in source.entries()? {
        let mut entry = entry?;
        // The production bundle contains only files and directories. Sparse files could
        // expand beyond the decompressed archive's size.
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected resource type"));
        }
        let path = entry.path()?;
        let path = path.strip_prefix(".").unwrap_or(&path);
        let mut header = entry.header().clone();
        if path == Path::new(DEFAULTS) {
            if found || entry.size() > MAX_DEFAULTS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "duplicate or oversized public configurable defaults",
                ));
            }
            let mut json = String::new();
            entry.read_to_string(&mut json)?;
            let data = calibrated(&json, &entries)?;
            header.set_size(data.len() as u64);
            header.set_cksum();
            package.append(&header, data.as_bytes())?;
            found = true;
        } else if path.starts_with("resource/public") {
            package.append(&header, entry)?;
        } else if path == Path::new("resource/apps/installRules.json")
            || path == Path::new("resource/groups/installRules.json")
        {
            header.set_size(2);
            header.set_cksum();
            package.append(&header, &b"{}"[..])?;
        }
    }
    if !found {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing public configurable defaults",
        ));
    }
    package.into_inner()?.finish()
}

/// Insert just the missing calibration entries. Borrow the original JSON object so
/// all other defaults keep their spelling, order, whitespace and values, including any explicit
/// factory coding.
fn calibrated(json: &str, entries: &[CalibrationEntry]) -> io::Result<String> {
    let document: BTreeMap<String, &RawValue> = serde_json::from_str(json)?;
    let object = document
        .get("resources")
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing public resources object")
        })?
        .get();
    let existing: BTreeMap<String, &RawValue> = serde_json::from_str(object)?;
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
    debug_assert!(object.starts_with('{'));
    let start = object.as_ptr().addr() - json.as_ptr().addr() + 1;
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
            SWITCHES.iter().chain(CLUSTER_CALIBRATION).copied().collect();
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
    fn oversized_archives_and_defaults_are_rejected() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        io::copy(&mut io::repeat(0).take(MAX_ARCHIVE + 1), &mut encoder).unwrap();
        let compressed = encoder.finish().unwrap();
        let err = calibration(compressed.as_slice(), SWITCHES.iter().copied()).unwrap_err();
        assert_eq!(err.to_string(), "resource archive too large");

        let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = Header::new_gnu();
        header.set_size(MAX_DEFAULTS + 1);
        archive.append_data(&mut header, DEFAULTS, io::repeat(0).take(MAX_DEFAULTS + 1)).unwrap();
        let source = archive.into_inner().unwrap().finish().unwrap();
        let err = calibration(source.as_slice(), SWITCHES.iter().copied()).unwrap_err();
        assert!(err.to_string().contains("oversized"));
    }

    #[test]
    fn only_public_resources_are_carried_and_other_files_keep_their_bytes() {
        let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (path, data) in [
            ("./resource/public/public/other", "other  \n"),
            ("./resource/groups/installRules.json", "old"),
            ("./resource/apps/installRules.json", "old"),
            ("./resource/apps/unrelated", "discard"),
            (DEFAULTS, r#"{"resources":{}}"#),
        ] {
            let mut header = Header::new_gnu();
            header.set_size(data.len() as u64);
            archive.append_data(&mut header, path, data.as_bytes()).unwrap();
        }
        let source = archive.into_inner().unwrap().finish().unwrap();
        let generated = calibration(source.as_slice(), SWITCHES.iter().copied()).unwrap();
        assert_eq!(generated, calibration(source.as_slice(), SWITCHES.iter().copied()).unwrap());
        let mut archive = Archive::new(GzDecoder::new(generated.as_slice()));
        let mut contents = Vec::new();
        for entry in archive.entries().unwrap() {
            let mut text = String::new();
            entry.unwrap().read_to_string(&mut text).unwrap();
            contents.push(text);
        }
        assert_eq!(&contents[..3], ["other  \n", "{}", "{}"]);
        assert_eq!(contents.len(), 4);
        assert_eq!(contents[3], calibrated(r#"{"resources":{}}"#, SWITCHES).unwrap());

        // `vehicle_calibration` bundles all language switches together with cluster coding.
        let full = vehicle_calibration(source.as_slice()).unwrap();
        let mut archive = Archive::new(GzDecoder::new(full.as_slice()));
        let defaults = archive
            .entries()
            .unwrap()
            .find_map(|entry| {
                let mut entry = entry.unwrap();
                let path = entry.path().unwrap();
                let path = path.strip_prefix(".").unwrap_or(&path);
                if path == Path::new(DEFAULTS) {
                    let mut text = String::new();
                    entry.read_to_string(&mut text).unwrap();
                    Some(text)
                } else {
                    None
                }
            })
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&defaults).unwrap();
        let resources = parsed["resources"].as_object().unwrap();
        assert_eq!(resources.len(), Language::SWITCHES.len() + CLUSTER_CALIBRATION.len());
        assert_eq!(resources["ERG_OVIP_DAT_DG_GERMAN"]["data"], "01");
        assert_eq!(resources["ERG_OVIP_LOADING_SETUP_HWCONFIG"]["data"], "00000200000000000000");
    }
}
