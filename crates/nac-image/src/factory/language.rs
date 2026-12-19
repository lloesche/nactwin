//! The emulated car's display-language calibration. The firmware's public resource table
//! already defines the switches for each language. The persistence administrator installs
//! configurable defaults alongside the firmware's factory defaults, preserving user choices.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::value::RawValue;
use tar::{Archive, Builder};

// Emulator limits. The production resource archive expands to 2.6 MiB, of which
// 5.6 KiB is the public configurable defaults object.
const MAX_ARCHIVE: u64 = 8 * 1024 * 1024;
const MAX_DEFAULTS: u64 = 64 * 1024;
/// Public configurable defaults in the update medium's resource installation archive.
const DEFAULTS: &str = "resource/public/public/key/configurableDefaultData.json";

/// Builds the public calibration package for the persistence administrator. The application
/// and group installation rules are empty so this never reinstalls unrelated applications.
pub fn language(resources: impl Read, switches: &[&str]) -> io::Result<Vec<u8>> {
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
            let data = calibrated(&json, switches)?;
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

/// Insert just the missing switches. Borrow the original JSON object so all other defaults
/// keep their spelling, order, whitespace and values, including any explicit factory coding.
fn calibrated(json: &str, switches: &[&str]) -> io::Result<String> {
    let document: BTreeMap<String, &RawValue> = serde_json::from_str(json)?;
    let object = document
        .get("resources")
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing public resources object")
        })?
        .get();
    let existing: BTreeMap<String, &RawValue> = serde_json::from_str(object)?;
    let mut additions = BTreeMap::new();
    for &key in switches {
        if !existing.contains_key(key) {
            additions.insert(key, serde_json::json!({"size":"1", "data":"01"}));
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

    const SWITCHES: &[&str] = &["ERG_OVIP_DAT_DG_ENGLISH", "ERG_OVIP_DAT_DG_GERMAN"];

    #[test]
    fn only_missing_switches_are_added_and_a_second_pass_is_identical() {
        let old = r#"{"version": "1","resources" : {
            "other" : {"data":"03"}, "ERG_OVIP_DAT_DG_ENGLISH":{"size":"1","data":"00"}
        }}"#;
        let new = calibrated(old, SWITCHES).unwrap();
        assert!(new.ends_with(old.split_once(" : {").unwrap().1));
        assert_eq!(calibrated(&new, SWITCHES).unwrap(), new);
        let parsed: serde_json::Value = serde_json::from_str(&new).unwrap();
        let resources = &parsed["resources"];
        assert_eq!(resources.as_object().unwrap().len(), SWITCHES.len() + 1);
        assert_eq!(resources["ERG_OVIP_DAT_DG_ENGLISH"]["data"], "00");
        assert_eq!(resources["ERG_OVIP_DAT_DG_GERMAN"]["data"], "01");
        assert!(calibrated("{}", SWITCHES).is_err());
    }

    #[test]
    fn oversized_archives_and_defaults_are_rejected() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        io::copy(&mut io::repeat(0).take(MAX_ARCHIVE + 1), &mut encoder).unwrap();
        let compressed = encoder.finish().unwrap();
        let err = language(compressed.as_slice(), SWITCHES).unwrap_err();
        assert_eq!(err.to_string(), "resource archive too large");

        let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = Header::new_gnu();
        header.set_size(MAX_DEFAULTS + 1);
        archive.append_data(&mut header, DEFAULTS, io::repeat(0).take(MAX_DEFAULTS + 1)).unwrap();
        let source = archive.into_inner().unwrap().finish().unwrap();
        let err = language(source.as_slice(), SWITCHES).unwrap_err();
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
        let generated = language(source.as_slice(), SWITCHES).unwrap();
        assert_eq!(generated, language(source.as_slice(), SWITCHES).unwrap());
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
    }
}
