//! The update's install script, `Firmware/FirmwareList.ini`, and the package files it names.
//!
//! The script gives each fragment of the update an update script, chosen by the unit's hardware
//! and project codes, and runs the fragments in its order; `nac_image::medium` describes what
//! they do. [`FirmwareList::steps`] reads the steps of those that work with files, for the
//! emulated unit's codes ([`UNIT`]): what the update medium holds.
//!
//! The script is stored plain in the update, like the repositories' package indexes; the
//! packages themselves are enveloped. Both are found here: [`UpdatePackage::firmware_list`] and
//! [`UpdatePackage::repository_file`].

use nac_image::medium::{InvalidWord, Step, absolute_path, plain_name, word};

use crate::error::{Error, Result};
use crate::package::UpdatePackage;

/// The script's path below the media root.
const FIRMWARE_LIST: &str = "Firmware/FirmwareList.ini";

impl UpdatePackage {
    /// The update's install script: `None` for a package without one (a map update). It is
    /// stored plain, so it is read without a key, and verified against `HashList.ini`.
    pub fn firmware_list(&self) -> Result<Option<FirmwareList>> {
        let path = format!("SWL/{}/{FIRMWARE_LIST}", self.info().media_id);
        if self.member(&path).is_none() {
            return Ok(None);
        }
        let payload = self.payload(&path)?;
        if payload.stored_size() > Self::MAX_METADATA_LEN {
            let reason = format!("{} bytes", payload.stored_size());
            return Err(Error::malformed("FirmwareList.ini", reason));
        }
        let text = String::from_utf8(payload.decrypt_to_vec(None)?)
            .map_err(|_| Error::malformed("FirmwareList.ini", "not UTF-8"))?;
        Ok(Some(FirmwareList::parse(&text)))
    }

    /// The update system's steps for the emulated unit ([`FirmwareList::steps`] for [`UNIT`]),
    /// from the script a firmware update must have.
    pub fn unit_steps(&self) -> Result<Vec<ScriptStep>> {
        let list =
            self.firmware_list()?.ok_or_else(|| Error::MissingMember(FIRMWARE_LIST.to_owned()))?;
        list.steps(UNIT).map_err(|err| Error::malformed("FirmwareList.ini", err.to_string()))
    }

    /// The path of the payload in the script's repository folder `folder`
    /// (`…/Firmware/AUTO/<folder>/`, not below it) whose file name passes `wanted`.
    pub fn repository_file(&self, folder: &str, wanted: impl Fn(&str) -> bool) -> Option<&str> {
        let folder = format!("/Firmware/AUTO/{folder}/");
        self.hash_list().iter().map(|(path, _)| path).find(|path| {
            path.find(&folder)
                .map(|at| &path[at + folder.len()..])
                .is_some_and(|file| !file.contains('/') && wanted(file))
        })
    }
}

/// What the update's script chooses a fragment's update script by: the unit's hardware and
/// project codes. Its patterns compare single positions (`.` matches any character, `*` a whole
/// code); where the emulated unit's code is unknown (`?`), a pattern naming that position
/// doesn't match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitCodes {
    pub hardware: &'static str,
    pub project: &'static str,
}

/// The emulated unit's codes: project `01` and, at the project code's position 18, the display
/// universe `01`, Essentiel, the HMI's default (the unit's brand coding isn't readable in the
/// emulator). Its hardware code isn't known: the scripts chosen by hardware install images
/// (the amplifier's, the tuner's, the GNSS receiver's firmware), which the emulated unit
/// doesn't take.
pub const UNIT: UnitCodes = UnitCodes { hardware: "", project: "01????????????????01" };

impl UnitCodes {
    /// Whether the codes match the patterns of a script's section name.
    fn matches(&self, hardware: &str, project: &str) -> bool {
        fn code(pattern: &str, value: &str) -> bool {
            pattern == "*"
                || pattern.chars().enumerate().all(|(i, wanted)| {
                    wanted == '.' || value.chars().nth(i).is_some_and(|have| have == wanted)
                })
        }
        code(hardware, self.hardware) && code(project, self.project)
    }
}

/// How specific a section's patterns are: the positions they name.
fn specificity(hardware: &str, project: &str) -> usize {
    [hardware, project].iter().map(|p| p.chars().filter(|c| !matches!(c, '.' | '*')).count()).sum()
}

/// A package to install, as the update's script names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// The repository's folder.
    pub repository: String,
    pub name: String,
}

/// A tarball to unpack, as the update's script names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tarball {
    /// The folder it is unpacked into.
    pub target: String,
    /// Its path on the update medium, below the media root (`SWL/<media id>/…`).
    pub path: String,
    /// Its size, as the script states it.
    pub size: u64,
}

impl Tarball {
    /// Its file name, which is its name below [`FILES`](nac_image::medium::FILES).
    pub fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// What can't be a step of the emulated update system.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScriptError {
    #[error(transparent)]
    InvalidWord(#[from] InvalidWord),
    #[error("fragment {fragment}: {command:?} isn't a command the update system runs")]
    UnknownCommand { fragment: String, command: String },
    #[error("fragment {fragment}: {command:?} without a local repository")]
    NoRepository { fragment: String, command: String },
    #[error("fragment {0}: an update script installing both images and files")]
    Mixed(String),
    #[error("fragment {0}: its scripts' links go round in a circle or nowhere")]
    BrokenLink(String),
    #[error("the update's script has nothing for the update system to run")]
    Empty,
}

/// A step as the update's script states it.
pub type ScriptStep = Step<Named, Tarball>;

/// What a command of a fragment's update script is.
enum Command {
    /// Something the update system does with files: a step.
    File,
    /// Installs or deletes an image, which the host does where the emulated unit has it.
    Image,
    /// Neither: the update system's mode (`NODE_APPMODE_SWL`), the script's end.
    Neutral,
    /// The fragment isn't installed on this unit.
    Skip,
}

fn command_kind(command: &str) -> Option<Command> {
    let verb = command.split_whitespace().next().unwrap_or_default();
    Some(match verb {
        "INSTALL_TAR_FROM_FILE"
        | "DELETE_FILE"
        | "DELETE_FOLDER"
        | "CREATE_LOCAL_REPO"
        | "INSTALL_PACKAGE"
        | "DROP_LOCAL_REPO"
        | "REMOVE_PACKAGE" => Command::File,
        "INSTALL_FRAGMENT"
        | "INSTALL_LARGE_NBX"
        | "SECURE_INSTALL_LARGE_NBX"
        | "INSTALL_NBX_FILE"
        | "SECURE_INSTALL_KERNELS"
        | "DELETE_IMAGE" => Command::Image,
        "NODE_APPMODE_SWL" | "FINISHED_ECU" => Command::Neutral,
        _ if verb.starts_with("_SKIP_INSTALL_FRAGM_") => Command::Skip,
        _ => return None,
    })
}

/// The update's install script, `FirmwareList.ini`: sections of `key = value` lines, a value
/// continued over the next lines while a line ends in `\`.
#[derive(Debug, Default)]
pub struct FirmwareList {
    /// Each section's name, its `Commands` (one a line) and its `Link`.
    sections: Vec<Section>,
}

#[derive(Debug, Default)]
struct Section {
    name: String,
    commands: Vec<String>,
    link: Option<String>,
}

impl FirmwareList {
    pub fn parse(text: &str) -> Self {
        let mut list = FirmwareList::default();
        let mut lines = text.lines().map(str::trim);
        while let Some(line) = lines.next() {
            if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                list.sections.push(Section { name: section.to_owned(), ..Section::default() });
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let mut parts = vec![value.trim().to_owned()];
            while parts.last().is_some_and(|part| part.ends_with('\\')) {
                let Some(next) = lines.next() else { break };
                parts.push(next.to_owned());
            }
            let Some(section) = list.sections.last_mut() else { continue };
            match key.trim() {
                "Commands" => section.commands.extend(
                    parts
                        .iter()
                        .map(|part| part.trim_end_matches('\\').trim().to_owned())
                        .filter(|command| !command.is_empty()),
                ),
                "Link" => section.link = Some(value.trim().to_owned()),
                _ => {}
            }
        }
        list
    }

    /// The update's order: its fragments and the control commands between them.
    pub fn ordering(&self) -> &[String] {
        self.section("OrderingScript").map_or(&[][..], |section| &section.commands[..])
    }

    /// Whether the update may install an older firmware than the unit's (`ALLOW_DOWNGRADES`).
    pub fn allows_downgrades(&self) -> bool {
        self.ordering().iter().any(|command| command == "ALLOW_DOWNGRADES")
    }

    fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|section| section.name == name)
    }

    /// The update script `fragment` has for a unit of `codes`: the most specific section whose
    /// patterns the codes match, its links followed.
    fn script(&self, fragment: &str, codes: UnitCodes) -> Result<Option<&[String]>, ScriptError> {
        let prefix = format!("{fragment}/");
        let chosen = self
            .sections
            .iter()
            .filter_map(|section| {
                let patterns = section.name.strip_prefix(&prefix)?.strip_suffix("/UpdateScript")?;
                let (hardware, project) = patterns.split_once('/')?;
                codes.matches(hardware, project).then(|| (specificity(hardware, project), section))
            })
            .max_by_key(|(specificity, _)| *specificity)
            .map(|(_, section)| section);
        let Some(mut section) = chosen else { return Ok(None) };
        for _ in 0..self.sections.len() {
            match &section.link {
                None => return Ok(Some(&section.commands)),
                Some(link) => {
                    section = self
                        .section(link)
                        .ok_or_else(|| ScriptError::BrokenLink(fragment.to_owned()))?;
                }
            }
        }
        Err(ScriptError::BrokenLink(fragment.to_owned()))
    }

    /// The update system's steps for a unit of `codes`: the commands of the fragments' update
    /// scripts that work with files, in the order the update runs its fragments. Scripts that
    /// install images are left to the host, and commands that are neither (the update system's
    /// mode, the script's end) left out.
    pub fn steps(&self, codes: UnitCodes) -> Result<Vec<ScriptStep>, ScriptError> {
        let mut steps = Vec::new();
        for fragment in self.ordering() {
            let Some(script) = self.script(fragment, codes)? else { continue };
            let kinds: Vec<Command> = script
                .iter()
                .map(|command| {
                    command_kind(command).ok_or_else(|| ScriptError::UnknownCommand {
                        fragment: fragment.clone(),
                        command: command.clone(),
                    })
                })
                .collect::<Result<_, _>>()?;
            let files = kinds.iter().any(|kind| matches!(kind, Command::File));
            let images = kinds.iter().any(|kind| matches!(kind, Command::Image));
            let skipped = kinds.iter().any(|kind| matches!(kind, Command::Skip));
            match (files, images) {
                (true, true) => return Err(ScriptError::Mixed(fragment.clone())),
                (false, _) => continue,
                (true, false) if skipped => continue,
                (true, false) => {}
            }
            let mut repository = None;
            for command in script {
                let words: Vec<&str> = command.split_whitespace().collect();
                let step = match words.as_slice() {
                    ["DELETE_FOLDER", path] => Step::DeleteFolder(absolute_path(path)?),
                    ["DELETE_FILE", path] => Step::DeleteFile(absolute_path(path)?),
                    ["INSTALL_TAR_FROM_FILE", target, size, path] => {
                        let path = path.split_once("$(MEDIA_ROOT)/").map_or(*path, |(_, p)| p);
                        let size = size.parse().map_err(|_| InvalidWord(size.to_string()))?;
                        Step::Unpack(Tarball {
                            target: absolute_path(target)?,
                            path: word(path)?,
                            size,
                        })
                    }
                    ["CREATE_LOCAL_REPO", folder] => {
                        let folder = plain_name(folder.rsplit('/').next().unwrap_or(folder))?;
                        repository = Some(folder.clone());
                        Step::Repository(folder)
                    }
                    ["INSTALL_PACKAGE", _flags, package] => {
                        let repository =
                            repository.clone().ok_or_else(|| ScriptError::NoRepository {
                                fragment: fragment.clone(),
                                command: command.clone(),
                            })?;
                        Step::Install(Named { repository, name: plain_name(package)? })
                    }
                    ["DROP_LOCAL_REPO"] => {
                        repository = None;
                        Step::DropRepository
                    }
                    ["REMOVE_PACKAGE", _flags, pattern] => Step::Remove(word(pattern)?),
                    _ if matches!(command_kind(command), Some(Command::Neutral)) => continue,
                    _ => {
                        return Err(ScriptError::UnknownCommand {
                            fragment: fragment.clone(),
                            command: command.clone(),
                        });
                    }
                };
                steps.push(step);
            }
        }
        if steps.is_empty() {
            return Err(ScriptError::Empty);
        }
        Ok(steps)
    }
}

/// Whether `file` is named as the package file of package `name` in the update
/// (`<name>_<version>_<arch>.ipk`; package names have no `_`). Only finds the file: the
/// package's own control file says what it is.
pub fn is_package_file(file: &str, name: &str) -> bool {
    file.strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|rest| rest.ends_with(".ipk"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{TempDir, TestPackage};

    /// The shape of firmware 21.08.90.52's script, shortened.
    const LIST: &str = "[Common]\nFirmwareVersion = 1\n\
        [OrderingScript]\nCommands =  \\\nALLOW_SAMEGRADES \\\n1010107 \\\n101010e \\\n\
        START_PARALLEL_LOADING \\\n1010103 \\\n1010121 \\\nEND_PARALLEL_LOADING \\\n\
        1010192 \\\n1010193 \\\n101010f \\\nFINISHED_DOWNLOAD\n\
        [1010107/*/01..../UpdateScript]\nCommands =  \\\nINSTALL_FRAGMENT 0x1 2 $(M)/a.FRG \\\nFINISHED_ECU\n\
        [1010103/*/*/UpdateScript]\nCommands =  \\\nNODE_APPMODE_SWL \\\n\
        INSTALL_LARGE_NBX 0x633 3 $(MEDIA_ROOT)/SWL/1/rootfs.fsn \\\nFINISHED_ECU\n\
        [1010121/*/*/UpdateScript]\nCommands =  \\\nNODE_APPMODE_SWL \\\n\
        DELETE_FOLDER /mnt/mmc_ovip/media/datastore/radio \\\n\
        INSTALL_TAR_FROM_FILE /mnt/mmc_ovip 219 $(MEDIA_ROOT)/SWL/1/Firmware/AUTO/1010121/radio.tar.gz \\\n\
        FINISHED_ECU\n\
        [1010192/*/*/UpdateScript]\nCommands =  \\\n_SKIP_INSTALL_FRAGM_1010192_ \\\nFINISHED_ECU\n\
        [1010192/*/01................01......../UpdateScript]\nCommands =  \\\nNODE_APPMODE_SWL \\\n\
        INSTALL_TAR_FROM_FILE /mnt/mmc_ovip 17 $(MEDIA_ROOT)/SWL/1/ui-essentiel.tar.gz \\\nFINISHED_ECU\n\
        [1010192/*/02................01......../UpdateScript]\nLink = 1010192/*/01................01......../UpdateScript\n\
        [1010193/*/*/UpdateScript]\nCommands =  \\\n_SKIP_INSTALL_FRAGM_1010193_ \\\nFINISHED_ECU\n\
        [1010193/*/01................04......../UpdateScript]\nCommands =  \\\n\
        INSTALL_TAR_FROM_FILE /mnt/mmc_ovip 9 $(MEDIA_ROOT)/SWL/1/ui-toyota.tar.gz \\\nFINISHED_ECU\n\
        [101010e/*/*/UpdateScript]\nCommands =  \\\n\
        CREATE_LOCAL_REPO $(MEDIA_ROOT)/SWL/1/Firmware/AUTO/backup \\\n\
        INSTALL_PACKAGE 0x0 bt-backup  \\\nDROP_LOCAL_REPO \\\nREMOVE_PACKAGE 0x0 bt-backup \\\nFINISHED_ECU\n\
        [101010f/*/*/UpdateScript]\nCommands =  \\\nNODE_APPMODE_SWL \\\n\
        CREATE_LOCAL_REPO $(MEDIA_ROOT)/SWL/1/Firmware/AUTO/packages \\\n\
        INSTALL_PACKAGE 0x0 registry-swl  \\\nDROP_LOCAL_REPO \\\n\
        DELETE_FILE /Data/mnt-wt/x.db \\\nREMOVE_PACKAGE 0x0 ovip-patch-* \\\nFINISHED_ECU\n";

    fn named(repository: &str, name: &str) -> ScriptStep {
        Step::Install(Named { repository: repository.into(), name: name.into() })
    }

    fn tarball(target: &str, path: &str, size: u64) -> ScriptStep {
        Step::Unpack(Tarball { target: target.into(), path: path.into(), size })
    }

    #[test]
    fn the_steps_are_the_file_scripts_in_the_updates_order() {
        let steps = FirmwareList::parse(LIST).steps(UNIT).unwrap();
        assert_eq!(
            steps,
            [
                Step::Repository("backup".into()),
                named("backup", "bt-backup"),
                Step::DropRepository,
                Step::Remove("bt-backup".into()),
                Step::DeleteFolder("/mnt/mmc_ovip/media/datastore/radio".into()),
                tarball("/mnt/mmc_ovip", "SWL/1/Firmware/AUTO/1010121/radio.tar.gz", 219),
                tarball("/mnt/mmc_ovip", "SWL/1/ui-essentiel.tar.gz", 17),
                Step::Repository("packages".into()),
                named("packages", "registry-swl"),
                Step::DropRepository,
                Step::DeleteFile("/Data/mnt-wt/x.db".into()),
                Step::Remove("ovip-patch-*".into()),
            ]
        );
    }

    #[test]
    fn scripts_are_chosen_by_the_units_codes() {
        let list = FirmwareList::parse(LIST);
        let pixel = UnitCodes { hardware: "", project: "02????????????????01" };
        let toyota = UnitCodes { hardware: "", project: "01????????????????04" };
        let unpacked = |codes| -> Vec<String> {
            list.steps(codes)
                .unwrap()
                .into_iter()
                .filter_map(|step| match step {
                    Step::Unpack(tarball) => Some(tarball.file_name().to_owned()),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(unpacked(pixel), ["radio.tar.gz", "ui-essentiel.tar.gz"], "through the link");
        assert_eq!(unpacked(toyota), ["radio.tar.gz", "ui-toyota.tar.gz"]);
        assert!(UNIT.matches("*", "01......"));
        assert!(!UNIT.matches("01..B8", "*"), "an unknown hardware code");
    }

    #[test]
    fn scripts_must_be_what_the_update_system_runs() {
        let unknown = LIST.replace(
            "DROP_LOCAL_REPO \\\nREMOVE_PACKAGE 0x0 bt",
            "REBOOT \\\nREMOVE_PACKAGE 0x0 bt",
        );
        assert!(matches!(
            FirmwareList::parse(&unknown).steps(UNIT),
            Err(ScriptError::UnknownCommand { command, .. }) if command == "REBOOT"
        ));
        let mixed = LIST
            .replace("DELETE_FOLDER /mnt/mmc_ovip/media/datastore/radio", "DELETE_IMAGE 0 0x646");
        assert_eq!(
            FirmwareList::parse(&mixed).steps(UNIT),
            Err(ScriptError::Mixed("1010121".into()))
        );
        let escaping = LIST.replace("DELETE_FILE /Data/mnt-wt/x.db", "DELETE_FILE /var/../etc");
        assert!(FirmwareList::parse(&escaping).steps(UNIT).is_err());
        let none = "[OrderingScript]\nCommands = \\\n1010107\n";
        assert_eq!(FirmwareList::parse(none).steps(UNIT), Err(ScriptError::Empty));
    }

    #[test]
    fn the_ordering_says_whether_downgrades_are_allowed() {
        assert!(!FirmwareList::parse(LIST).allows_downgrades());
        let allowing = "[Common]\r\nX = 1\r\n[OrderingScript]\r\n\
                        Commands = ALLOW_DOWNGRADES \\\r\nSET_SESSION_STATE 2\r\n";
        let list = FirmwareList::parse(allowing);
        assert!(list.allows_downgrades());
        assert_eq!(list.ordering(), ["ALLOW_DOWNGRADES", "SET_SESSION_STATE 2"]);
        assert!(!FirmwareList::parse("no script").allows_downgrades());
    }

    #[test]
    fn package_files_are_named_after_their_package() {
        assert!(is_package_file(
            "ovip-int-version_21.08.90.52_NAC-r0_armv7a.ipk",
            "ovip-int-version"
        ));
        assert!(!is_package_file("ovip-int-version-extra_1.0_armv7a.ipk", "ovip-int-version"));
        assert!(!is_package_file("ovip-int-version_1.0_armv7a.tar", "ovip-int-version"));
    }

    #[test]
    fn the_script_is_read_plain_and_verified() {
        let dir = TempDir::new("script");
        let mut package = TestPackage::firmware(b"fs", 1);
        package.add("Firmware/FirmwareList.ini", LIST.as_bytes(), false);
        let opened = UpdatePackage::open(package.write(dir.path())).unwrap();
        let list = opened.firmware_list().unwrap().unwrap();
        assert_eq!(list.steps(UNIT).unwrap().len(), 12);
        assert!(!opened.allows_downgrades().unwrap());

        let dir = TempDir::new("script-tampered");
        package.files.last_mut().unwrap().1.push(b'\n');
        let opened = UpdatePackage::open(package.write(dir.path())).unwrap();
        assert!(matches!(opened.firmware_list(), Err(Error::HashMismatch { .. })));

        let dir = TempDir::new("script-none");
        let opened = UpdatePackage::open(TestPackage::map().write(dir.path())).unwrap();
        assert!(opened.firmware_list().unwrap().is_none());
        assert!(!opened.allows_downgrades().unwrap());
    }

    #[test]
    fn repository_files_are_found_in_their_folder_only() {
        let dir = TempDir::new("script-repository");
        let mut package = TestPackage::firmware(b"fs", 1);
        package.add("Firmware/AUTO/packages/a_1_arm.ipk", b"a", true);
        package.add("Firmware/AUTO/packages/sub/b_1_arm.ipk", b"b", true);
        let package = UpdatePackage::open(package.write(dir.path())).unwrap();
        let found = |name: &str| package.repository_file("packages", |f| is_package_file(f, name));
        assert_eq!(found("a"), Some("SWL/0001/Firmware/AUTO/packages/a_1_arm.ipk"));
        assert_eq!(found("b"), None, "below the folder");
        assert_eq!(package.repository_file("other", |_| true), None);
    }
}
