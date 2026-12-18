//! The factory's script for `ups-loader` (`install.txt`).
//!
//! `ups-loader` reads it as text: carriage returns count as blanks, a line is a command and its
//! words separated by blanks, empty lines and lines starting with `#` are skipped, and the
//! first line must start with [`HEADER`]. Its commands install images through the image I/O
//! service (`WRITE_IIO_IMAGE`), the persistence's resource tables (`INSTALL_RCT_FILE`, a file
//! fetched to `/tmp/rct.tar.gz` and installed with `persadmin_tool -c install -p`), packages,
//! files and shell commands, set the operating mode in the early persistence (`SET_APPMODE`) and
//! flush (`SYNC`); the first that fails ends the run.
//!
//! The real factory's script isn't part of the firmware. The emulated factory's installs what
//! the unit needs before an update can run on it and the firmware update carries: the
//! persistence's resource tables and default data, the same package of them the update's
//! registry package installs. The images the factory would write are the host's to install
//! (see `nac-image`), and the operating mode stays as the emulator's host bootloader keeps it.

/// The script's name on the server.
pub const SCRIPT_NAME: &str = "install.txt";

/// What the script's first line starts with: the version of `ups-loader`'s format.
pub const HEADER: &str = "UPSLoader-1.0";

/// The emulated factory's script, installing the resource tables of the file `rct` (on the
/// server).
pub fn install_script(rct: &str) -> String {
    format!(
        "{HEADER}\n\
         # nac-emu factory: the persistence's resource tables and default data, then a flush\n\
         INSTALL_RCT_FILE {rct}\n\
         SYNC\n"
    )
}

/// The commands of a script as `ups-loader` reads them: carriage returns count as blanks, the
/// first line is checked, each other command split into its words.
#[cfg(test)]
fn commands(script: &str) -> Option<Vec<Vec<String>>> {
    let script = script.replace('\r', " ");
    let mut lines = script.split('\n').map(|line| line.trim_matches(' '));
    lines.next().filter(|first| first.starts_with(HEADER))?;
    Some(
        lines
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                line.split(' ').filter(|word| !word.is_empty()).map(str::to_owned).collect()
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_installs_the_resource_tables_and_flushes() {
        let script = install_script("PSA_NAC_WAVE2_ALL_ResourceInstallation.tar.gz");
        assert_eq!(
            commands(&script).unwrap(),
            [
                vec!["INSTALL_RCT_FILE", "PSA_NAC_WAVE2_ALL_ResourceInstallation.tar.gz"],
                vec!["SYNC"]
            ]
        );
    }

    #[test]
    fn a_script_of_another_format_is_refused() {
        assert_eq!(commands("UPSLoader-2.0\nSYNC\n"), None);
        assert_eq!(commands("UPSLoader-1.0\r\n\r\n# x\r\nSYNC\r\n").unwrap(), [vec!["SYNC"]]);
    }
}
