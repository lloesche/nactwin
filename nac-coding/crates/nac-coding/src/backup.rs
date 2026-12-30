//! Backups: a folder on the PC with all of the coding as text, which can be restored, an image of
//! the flash for an expert's recovery, and a log of the changes made after it.
//!
//! The image has the data of the raw partition that the firmware's block manager NBA uses, without
//! the out-of-band bytes, so it isn't a full backup. It has the unit's identifiers, so a backup is
//! private.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nac_coding_link::zones::{self, Zone};
use nac_coding_link::{SUPPORTED_FIRMWARE, Zones, hex};
use sha2::{Digest, Sha256};

use crate::layout::Layout;
use crate::message::{Message, Result};
use crate::setting::parse_hex;

const FLASH_FILE: &str = "flash.bin";
/// Written last, so a folder without it isn't a complete backup.
const CODING_FILE: &str = "coding.txt";
const LOG_FILE: &str = "changes.log";

/// Puts the coding and the flash's image into a new folder in `backups` and returns it.
pub fn create(backups: &Path, layout: &Layout, zones: &Zones, flash: &[u8]) -> Result<PathBuf> {
    let folder = new_folder(backups, "")?;
    let text = to_text(layout, zones, &hex(&Sha256::digest(flash)));
    let result = store(&folder.join(FLASH_FILE), flash)
        .and_then(|()| store(&folder.join(CODING_FILE), text.as_bytes()));
    if result.is_err() {
        // Half a backup would only look like one.
        let _ = fs::remove_dir_all(&folder);
    }
    result.map(|()| folder)
}

/// A folder for the log of changes made without a backup.
pub fn create_log_only(backups: &Path) -> Result<PathBuf> {
    new_folder(backups, "-no-backup")
}

fn new_folder(backups: &Path, suffix: &str) -> Result<PathBuf> {
    fs::create_dir_all(backups).map_err(Message::at(backups))?;
    let backups = std::path::absolute(backups).map_err(Message::at(backups))?;
    let name = format!("{}{suffix}", timestamp(SystemTime::now()));
    let mut folder = backups.join(&name);
    // Never an older one, even if that was made in the same second.
    for number in 2.. {
        match fs::create_dir(&folder) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                folder = backups.join(format!("{name}-{number}"));
            }
            result => return result.map(|()| folder.clone()).map_err(Message::at(&folder)),
        }
    }
    unreachable!("some number is free")
}

/// Writes a new file, has it on the disk before returning, and checks it.
fn store(path: &Path, content: &[u8]) -> Result<()> {
    let written = File::create_new(path).and_then(|mut file| {
        file.write_all(content)?;
        file.sync_all()
    });
    written.map_err(Message::at(path))?;
    if fs::read(path).map_err(Message::at(path))? != content {
        return Err(Message::new(format!("{}: wasn't stored correctly", path.display())));
    }
    Ok(())
}

fn to_text(layout: &Layout, zones: &Zones, flash_hash: &str) -> String {
    let mut text = format!(
        "# The coding of a NAC, saved by nac-coding. To put it back:\n\
         #   nac-coding restore <this file or its folder>\n\
         # Only the lines without a # count; the others say what is in them.\n\
         # {FLASH_FILE} is for an expert's recovery, not a full backup: the data of the unit's raw\n\
         # NBA partition without its OOB bytes, SHA-256 {flash_hash}.\n\
         # Keep this folder private: {FLASH_FILE} has the unit's identifiers.\n\
         \n\
         firmware = {SUPPORTED_FIRMWARE}\n"
    );
    for (zone, bytes) in zones {
        let _ = writeln!(text, "\nzone {zone:04X} = {}", hex(bytes));
        for setting in layout.settings.iter().filter(|setting| setting.field.zone == *zone) {
            let value = setting.describe(&setting.field.get(zones));
            let _ = writeln!(text, "#   {}, {}: {value}", setting.id, setting.title());
        }
    }
    text
}

/// Reads the coding from a backup: its folder, or the file in it.
pub fn load(path: &Path) -> Result<Zones> {
    let path = if path.is_dir() { path.join(CODING_FILE) } else { path.to_owned() };
    let text = fs::read_to_string(&path).map_err(Message::at(&path))?;
    parse(&text).map_err(|problem| Message::new(format!("{}: {problem}", path.display())))
}

fn parse(text: &str) -> std::result::Result<Zones, String> {
    let mut lines =
        text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    let firmware = lines.next().and_then(|line| line.strip_prefix("firmware = "));
    if firmware != Some(SUPPORTED_FIRMWARE) {
        return Err(format!("not a backup of firmware {SUPPORTED_FIRMWARE}"));
    }
    let mut found = Zones::new();
    for line in lines {
        let (zone, bytes) = parse_zone(line).ok_or_else(|| format!("\"{line}\" isn't a zone"))?;
        if found.insert(zone.id, bytes).is_some() {
            return Err(format!("zone {:04X} is there twice", zone.id));
        }
    }
    match zones::ALL.iter().find(|zone| !found.contains_key(&zone.id)) {
        Some(missing) => Err(format!("incomplete, zone {:04X} is missing", missing.id)),
        None => Ok(found),
    }
}

fn parse_zone(line: &str) -> Option<(Zone, Vec<u8>)> {
    let (id, hex) = line.strip_prefix("zone ")?.split_once(" = ")?;
    let zone = zones::find(u16::from_str_radix(id, 16).ok()?)?;
    let bytes = parse_hex(hex).filter(|bytes| bytes.len() == zone.len)?;
    Some((zone, bytes))
}

/// Adds lines to the log in `folder`, all or none, and has them on the disk before returning.
pub fn log(folder: &Path, lines: &[String]) -> Result<()> {
    let path = folder.join(LOG_FILE);
    let time = timestamp(SystemTime::now());
    let text: String =
        lines.iter().map(|line| format!("{time} {}\n", line.replace(['\r', '\n'], " "))).collect();
    let add = || {
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        let before = file.metadata()?.len();
        let added = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
        if added.is_err() {
            // A file that is open for appending can't be shortened on Windows.
            let _ =
                OpenOptions::new().write(true).open(&path).and_then(|file| file.set_len(before));
        }
        added
    };
    add().map_err(Message::at(&path))
}

/// The time in UTC, fit for a file name, e.g. `2026-12-28_19-07-42Z`.
fn timestamp(time: SystemTime) -> String {
    let seconds = time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (day, second) = (seconds / 86_400, seconds % 86_400);
    // Counted in eras of 400 years from 1 March 0000, so that leap days are at the end of a year.
    let day = day + 719_468;
    let (era, day_of_era) = (day / 146_097, day % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day_of_month = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day_of_month:02}_{:02}-{:02}-{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::testing::{self, TestFolder};

    #[test]
    fn a_backup_has_the_flashs_image_and_can_be_read_again() {
        let backups = TestFolder::new();
        let folder =
            create(backups.path(), &testing::layout(), &testing::zones(), b"flash").unwrap();
        assert_eq!(fs::read(folder.join(FLASH_FILE)).unwrap(), b"flash");
        assert_eq!(load(&folder), Ok(testing::zones()));
        assert_eq!(load(&folder.join(CODING_FILE)), Ok(testing::zones()));

        let text = fs::read_to_string(folder.join(CODING_FILE)).unwrap();
        assert!(text.contains("zone 2114 = 1000\n"));
        assert!(text.contains("#   BZ3, Embedded Web Browser Function: Off\n"));
        assert!(text.contains("not a full backup") && text.contains("private"));
    }

    #[test]
    fn every_backup_gets_a_folder_of_its_own() {
        let backups = TestFolder::new();
        let folders: std::collections::BTreeSet<_> =
            (0..4).map(|_| create_log_only(backups.path()).unwrap()).collect();
        assert_eq!((folders.len(), backups.entries().len()), (4, 4));
    }

    #[test]
    fn only_a_complete_coding_of_the_known_firmware_is_accepted() {
        let good = to_text(&testing::layout(), &testing::zones(), "");
        assert_eq!(parse(&good), Ok(testing::zones()));
        assert_eq!(parse(&good.replace('\n', "\r\n")), Ok(testing::zones()));
        for (from, to) in [
            ("firmware = 21.08.90.52", "firmware = 21.08.90.53"),
            ("firmware = 21.08.90.52\n", ""),
            ("zone 2114 = 1000", ""),
            ("zone 2114 = 1000", "zone 2114 = 10"),
            ("zone 2114 = 1000", "zone 2114 = 10x0"),
            ("zone 2114 = 1000", "zone 2114 = 1000\nzone 2114 = 1000"),
            ("zone 2114 = 1000", "zone 2199 = 1000"),
        ] {
            assert!(good.contains(from), "{from}");
            assert!(parse(&good.replacen(from, to, 1)).is_err(), "{from} -> {to}");
        }
    }

    #[test]
    fn times_are_written_in_utc() {
        let at = |seconds| timestamp(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(0), "1970-01-01_00-00-00Z");
        assert_eq!(at(951_782_399), "2000-02-28_23-59-59Z");
        assert_eq!(at(951_782_400), "2000-02-29_00-00-00Z");
        assert_eq!(at(1_798_484_862), "2026-12-28_19-07-42Z");
        assert_eq!(at(1_798_761_600), "2027-01-01_00-00-00Z");
    }
}
