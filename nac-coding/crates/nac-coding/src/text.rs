//! Texts that the command line and the text interface share.

use std::path::Path;

use crate::layout::Layout;
use crate::plan::Plan;
use crate::session::{Changed, Progress};

pub const DISCLAIMER: &str = "\
AT YOUR OWN RISK. A wrong coding can switch off functions of the head unit or the car, and there is \
no warranty and nobody who repairs it for you. Use this only on your own car, parked, with the \
ignition on and a charged battery, and with no diagnostic tool connected. Don't switch the ignition \
off and don't leave the unit's network until the program is done.";

/// What the user types to confirm a change.
pub const CONFIRMATION: &str = "yes";

/// What to do after a change so that it takes effect.
pub const AFTERWARDS: &str = "\
The unit uses most settings only after its next real start: switch the ignition off, lock the car, \
and leave it until the screens have been dark for some minutes. The web portal's icon (BZ3 and EHT) \
follows within a minute, or else after that start too.";

/// What to do if the connection was lost during a change.
pub const RESULT_UNKNOWN: &str = "\
The result isn't known: the unit may have made the change or not. Connect again and look at the \
settings. If the program then says at a change that the unit is in diagnosis mode, switch the \
ignition off and lock the car until the screen has been dark for five minutes.";

/// Where the log of a change is that was made, or what is wrong with it.
pub fn log_notice(changed: &Changed) -> String {
    let folder = changed.folder.display();
    match &changed.log_problem {
        None => format!("The log is in {folder}."),
        Some(problem) => format!(
            "The change was made, but the log in {folder} doesn't say so, as it couldn't be \
             written: {problem}"
        ),
    }
}

/// The changes of `plan`, a line or two each: setting, old and new value.
pub fn changes(layout: &Layout, plan: &Plan) -> Vec<String> {
    let mut lines = Vec::new();
    for change in &plan.settings {
        let setting = &layout.settings[change.setting];
        lines.push(format!("{}, {}", setting.id, setting.title()));
        lines.push(format!(
            "    {}  ->  {}",
            setting.describe(&change.old),
            setting.describe(&change.new)
        ));
    }
    for zone in &plan.unnamed {
        lines.push(format!("Bits of zone {zone:04X} that belong to no known setting"));
    }
    lines
}

/// What happens before the first change.
pub fn backup_notice(no_backup: bool, backups: &Path) -> String {
    let backups = std::path::absolute(backups).unwrap_or_else(|_| backups.to_owned());
    if no_backup {
        "NO BACKUP is kept (--no-backup). If something goes wrong, there is no way back.".to_owned()
    } else {
        format!(
            "Before the first change, a backup goes into {}: the coding, for \"restore\", and an \
             image of flash data for an expert's recovery. Keep it private: the image has the \
             unit's identifiers.",
            backups.display()
        )
    }
}

/// Breaks a text into lines for a terminal of 80 columns.
pub fn wrapped(text: &str) -> String {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("there is always one");
        if line.is_empty() {
            line.push_str(word);
        } else if line.chars().count() + 1 + word.chars().count() < 80 {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(word.to_owned());
        }
    }
    lines.join("\n")
}

pub fn progress(progress: &Progress) -> String {
    match progress {
        Progress::Flash(done) => {
            format!(
                "Reading the unit's flash: {} of {} MiB",
                done >> 20,
                nac_coding_link::FLASH_LEN >> 20
            )
        }
        Progress::BackedUp(folder) => format!("The backup is in {}", folder.display()),
        Progress::Writing { zones } => format!("Changing the coding: {zones} zone(s)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_keeps_all_words() {
        let wrapped = wrapped(DISCLAIMER);
        assert!(wrapped.lines().count() > 3 && wrapped.lines().all(|line| line.len() < 80));
        assert_eq!(wrapped.replace('\n', " "), DISCLAIMER);
    }
}
