//! The commands of the command line.

use std::io::{BufRead, Write};
use std::path::Path;

use nac_coding_link::{FLASH_LEN, Unit, Zones};

use crate::cli::{Options, UnitCommand};
use crate::message::{Message, Result};
use crate::plan::Plan;
use crate::session::{Outcome, Progress, Session};
use crate::setting::Setting;
use crate::{backup, review, text};

/// In the list, settings with more values than this only say where to see them.
const MOST_CHOICES: usize = 8;

pub struct Console<'a> {
    pub input: &'a mut dyn BufRead,
    pub output: &'a mut dyn Write,
    /// Whether a person is there to read the question and to answer it.
    pub interactive: bool,
}

/// A command with everything from the PC that it takes.
enum Task {
    List,
    Get(Vec<String>),
    Set(Vec<(String, String)>),
    Backup,
    /// Puts this coding back.
    Restore(Zones),
}

impl Task {
    fn new(command: UnitCommand) -> Result<Self> {
        Ok(match command {
            UnitCommand::List => Self::List,
            UnitCommand::Get(names) => Self::Get(names),
            UnitCommand::Set(values) => Self::Set(values),
            UnitCommand::Backup => Self::Backup,
            UnitCommand::Restore(path) => Self::Restore(backup::load(&path)?),
        })
    }
}

pub fn run<U: Unit>(
    command: UnitCommand,
    options: &Options,
    connect: impl FnOnce() -> Result<U>,
    backups: &Path,
    console: &mut Console,
) -> Result<()> {
    // A file that can't be read is said before connecting.
    let task = Task::new(command)?;
    let mut session = Session::open(connect()?, options.permissions, backups)?;
    match task {
        Task::List => list(&session, console),
        Task::Get(names) => get(&session, &names, console),
        Task::Backup => {
            session.back_up(&mut |progress| show_progress(console.output, &progress)).map(drop)
        }
        Task::Set(values) => {
            let plan = plan(&session, &values)?;
            change(&mut session, plan, options, backups, console)
        }
        Task::Restore(zones) => {
            let plan = Plan::between(session.layout(), session.zones(), &zones);
            change(&mut session, plan, options, backups, console)
        }
    }
}

fn list<U: Unit>(session: &Session<U>, console: &mut Console) -> Result<()> {
    let mut group = None;
    for setting in &session.layout().settings {
        if group != Some(setting.group()) {
            group = Some(setting.group());
            writeln!(console.output, "\n{}\n", setting.group().label_en())?;
        }
        let value = setting.describe(&setting.field.get(session.zones()));
        writeln!(console.output, "{}, {}: {value}", setting.id, setting.title())?;
        let choices = if setting.has_named_values() && setting.choices().len() > MOST_CHOICES {
            format!("see \"nac-coding get {}\"", setting.id)
        } else {
            setting.describe_choices()
        };
        writeln!(console.output, "    values: {choices}")?;
        write_danger(setting, console)?;
    }
    Ok(())
}

fn write_danger(setting: &Setting, console: &mut Console) -> Result<()> {
    if let Some(danger) = review::danger(setting) {
        writeln!(console.output, "    needs --dangerous: {danger}")?;
    }
    Ok(())
}

fn get<U: Unit>(session: &Session<U>, names: &[String], console: &mut Console) -> Result<()> {
    let layout = session.layout();
    let found = names.iter().map(|name| layout.find(name)).collect::<Result<Vec<_>>>()?;
    for setting in found.into_iter().map(|index| &layout.settings[index]) {
        let current = setting.field.get(session.zones());
        writeln!(
            console.output,
            "{}, {}: {}\n    {}",
            setting.id,
            setting.title(),
            setting.describe(&current),
            setting.summary()
        )?;
        for name in &setting.names {
            writeln!(console.output, "    full name: {}", name.resource)?;
        }
        writeln!(console.output, "    coding zone: {:04X}", setting.field.zone)?;
        if setting.has_named_values() {
            writeln!(console.output, "    values:")?;
            for value in setting.choices() {
                let mark = if value == current { '*' } else { ' ' };
                writeln!(console.output, "    {mark} {}", setting.describe(&value))?;
            }
        } else {
            writeln!(console.output, "    values: {}", setting.describe_choices())?;
        }
        write_danger(setting, console)?;
    }
    Ok(())
}

fn plan<U: Unit>(session: &Session<U>, values: &[(String, String)]) -> Result<Plan> {
    let layout = session.layout();
    let mut edits: Vec<(usize, Vec<u8>)> = Vec::new();
    for (name, value) in values {
        let index = layout.find(name)?;
        if edits.iter().any(|(other, _)| *other == index) {
            return Err(Message::new(format!("{name} is there twice")));
        }
        edits.push((index, layout.settings[index].parse(value)?));
    }
    let edits = edits.iter().map(|(index, value)| (*index, &value[..]));
    Ok(Plan::of_edits(layout, session.zones(), edits))
}

fn change<U: Unit>(
    session: &mut Session<U>,
    plan: Plan,
    options: &Options,
    backups: &Path,
    console: &mut Console,
) -> Result<()> {
    if plan.is_empty() {
        writeln!(console.output, "Nothing to change: the unit has these values already.")?;
        return Ok(());
    }
    if !options.yes && !console.interactive {
        return Err(Message::new("nobody is here to confirm it; add --yes. Nothing was changed"));
    }
    let prepared =
        session.prepare(plan, &mut |progress| show_progress(console.output, &progress))?;
    writeln!(
        console.output,
        "{}\n\nThese settings will be changed:\n",
        text::wrapped(text::DISCLAIMER)
    )?;
    for line in text::changes(session.layout(), prepared.plan()) {
        writeln!(console.output, "  {line}")?;
    }
    for danger in prepared.dangers() {
        writeln!(console.output, "\n  DANGEROUS: {danger}")?;
    }
    let no_backup = options.permissions.no_backup;
    writeln!(console.output, "\n{}", text::backup_notice(no_backup, backups))?;
    if !options.yes {
        confirm(console)?;
    }

    match session.apply(prepared, &mut |progress| show_progress(console.output, &progress))? {
        Outcome::Changed(changed) => {
            // The change is made, also if this can't be shown.
            let _ = writeln!(
                console.output,
                "Done. {}\n{}",
                text::log_notice(&changed),
                text::wrapped(text::AFTERWARDS)
            );
            Ok(())
        }
        Outcome::Unknown(problem) => Err(problem),
    }
}

fn confirm(console: &mut Console) -> Result<()> {
    write!(console.output, "\nType {} to go on: ", text::CONFIRMATION)?;
    console.output.flush()?;
    let mut answer = String::new();
    console.input.read_line(&mut answer)?;
    if answer.trim().eq_ignore_ascii_case(text::CONFIRMATION) {
        Ok(())
    } else {
        Err(Message::new("not confirmed; nothing was changed"))
    }
}

/// The flash's progress stays on one line. An output that doesn't work any more is no reason to
/// stop in the middle of a change.
fn show_progress(output: &mut dyn Write, progress: &Progress) {
    let text = text::progress(progress);
    let _ = match progress {
        Progress::Flash(FLASH_LEN) => writeln!(output, "\r{text}"),
        Progress::Flash(_) => write!(output, "\r{text}"),
        Progress::BackedUp(_) | Progress::Writing { .. } => {
            writeln!(output, "{text}")
        }
    };
    let _ = output.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{self, Command};
    use crate::testing::{self, FakeUnit, TestFolder};

    /// Runs a command line against `unit` with what the user types; returns the output and the
    /// result.
    fn run_typing(
        unit: &mut FakeUnit,
        backups: &Path,
        arguments: &[&str],
        typed: Option<&str>,
    ) -> (String, Result<()>) {
        let arguments = arguments.iter().map(|argument| (*argument).to_owned());
        let (Command::Unit(command), options) = cli::parse(arguments).unwrap() else {
            panic!("no command for a unit")
        };
        let mut output = Vec::new();
        let mut console = Console {
            input: &mut typed.unwrap_or_default().as_bytes(),
            output: &mut output,
            interactive: typed.is_some(),
        };
        let result = run(command, &options, || Ok(unit), backups, &mut console);
        (String::from_utf8(output).unwrap(), result)
    }

    #[test]
    fn list_and_get_show_values_and_dangers() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let (list, result) = run_typing(&mut unit, backups.path(), &["list"], None);
        result.unwrap();
        assert!(list.contains("BZ3, Embedded Web Browser Function: Off\n    values: Off | On\n"));
        assert!(list.contains("DZK, Driver Restriction While Driving: Off\n"));
        assert!(list.contains("    needs --dangerous: a safety restriction while driving\n"));

        let (get, result) = run_typing(&mut unit, backups.path(), &["get", "dme"], None);
        result.unwrap();
        assert!(get.contains("    * Peugeot\n      Citroën\n"), "{get}");
        assert!(get.contains("full name: ERG_OVIP_DME_BTEL_DAT_DG_BRAND_CFG_000"));
        assert!(backups.entries().is_empty(), "reading needs no backup");
    }

    #[test]
    fn set_shows_everything_and_asks_first() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        for answer in ["\n", "", "y\n", "no\n"] {
            let (page, result) =
                run_typing(&mut unit, backups.path(), &["set", "BZ3=on"], Some(answer));
            assert!(result.is_err(), "{answer:?}");
            assert!(page.contains("AT YOUR OWN RISK"));
            assert!(
                page.contains("BZ3, Embedded Web Browser Function\n      Off  ->  On\n"),
                "{page}"
            );
            assert!(page.contains("a backup goes into"));
        }
        unit.flash_reads = 0;
        assert!(unit.written.is_empty() && backups.entries().is_empty());

        let (page, result) =
            run_typing(&mut unit, backups.path(), &["set", "BZ3=on"], Some("yes\n"));
        result.unwrap();
        assert_eq!((&unit.written[..], unit.flash_reads), (&[0x2114][..], 1));
        let folder = backups.entries().remove(0);
        assert!(page.contains(&format!("The backup is in {}", folder.display())), "{page}");
    }

    #[test]
    fn without_anybody_to_ask_it_ends_before_the_flash_is_read() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let (page, result) = run_typing(&mut unit, backups.path(), &["set", "BZ3=on"], None);
        assert!(result.unwrap_err().to_string().contains("add --yes. Nothing was changed"));
        assert_eq!(page, "");
        assert_eq!((unit.flash_reads, unit.write_requests), (0, 0));
    }

    #[test]
    fn yes_skips_the_question_and_no_backup_is_said() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let arguments = ["set", "BZ3=on", "--yes", "--no-backup"];
        let (page, result) = run_typing(&mut unit, backups.path(), &arguments, None);
        result.unwrap();
        assert!(page.contains("NO BACKUP"));
        assert_eq!((&unit.written[..], unit.flash_reads), (&[0x2114][..], 1));
        assert!(!backups.entries()[0].join("flash.bin").exists());

        let (page, result) = run_typing(&mut unit, backups.path(), &["set", "BZ3=on"], None);
        result.unwrap();
        assert!(page.starts_with("Nothing to change"));
    }

    #[test]
    fn dangerous_settings_need_the_option_even_with_yes() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let (_, result) = run_typing(&mut unit, backups.path(), &["set", "DME=DS", "--yes"], None);
        assert!(result.unwrap_err().to_string().contains("--dangerous"));
        assert!(unit.written.is_empty());

        let arguments = ["set", "DME=DS", "--yes", "--dangerous", "--no-backup"];
        let (page, result) = run_typing(&mut unit, backups.path(), &arguments, None);
        result.unwrap();
        assert!(page.contains("DANGEROUS: DME"));
        assert_eq!(unit.zones[&0x2108][2], 0x40);
    }

    #[test]
    fn a_unit_that_was_never_coded_is_said_before_the_question() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit { keys: Default::default(), ..FakeUnit::default() };
        let (page, result) =
            run_typing(&mut unit, backups.path(), &["set", "BZ3=on"], Some("yes\n"));
        assert!(result.unwrap_err().to_string().contains("--dangerous"));
        assert!(!page.contains("Type yes"), "{page}");

        let dangerous = ["set", "BZ3=on", "--dangerous"];
        let (page, result) = run_typing(&mut unit, backups.path(), &dangerous, Some("no\n"));
        assert!(result.is_err());
        let danger = page.find("DANGEROUS: zone 2114").unwrap();
        assert!(danger < page.find("Type yes").unwrap(), "{page}");
        assert!(unit.written.is_empty() && backups.entries().is_empty());

        let dangerous = ["set", "BZ3=on", "--dangerous", "--yes"];
        let (page, result) = run_typing(&mut unit, backups.path(), &dangerous, None);
        result.unwrap();
        assert!(page.contains("DANGEROUS: zone 2114"), "{page}");
        assert_eq!(unit.written, [0x2114]);
    }

    #[test]
    fn a_change_without_its_last_log_line_succeeds_with_a_note() {
        let backups = TestFolder::new();
        let mut unit =
            FakeUnit { breaks_logs_in: Some(backups.path().into()), ..FakeUnit::default() };
        let (page, result) =
            run_typing(&mut unit, backups.path(), &["set", "BZ3=on", "--yes"], None);
        result.unwrap();
        assert!(page.contains("Done. The change was made, but the log"), "{page}");
    }

    #[test]
    fn a_lost_connection_is_no_success() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit { loses_connection: true, ..FakeUnit::default() };
        let (page, result) =
            run_typing(&mut unit, backups.path(), &["set", "BZ3=on", "--yes"], None);
        assert!(result.unwrap_err().to_string().contains(text::RESULT_UNKNOWN));
        assert!(!page.contains("Done"), "{page}");
    }

    #[test]
    fn one_setting_twice_is_a_mistake() {
        let backups = TestFolder::new();
        let arguments = ["set", "BZ3=on", "ERG_OVIP_BZ3_BTEL_ATT_DG_INTERNET_000=off", "--yes"];
        let (_, result) = run_typing(&mut FakeUnit::default(), backups.path(), &arguments, None);
        assert!(result.unwrap_err().to_string().contains("twice"));
    }

    #[test]
    fn restore_brings_a_backup_back_with_the_same_checks() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        run_typing(&mut unit, backups.path(), &["backup"], None).1.unwrap();
        let backup = backups.entries().remove(0);
        let restore = ["restore", backup.to_str().unwrap(), "--yes", "--no-backup"];

        let change = ["set", "BZ3=on", "--yes", "--no-backup"];
        run_typing(&mut unit, backups.path(), &change, None).1.unwrap();
        let (page, result) = run_typing(&mut unit, backups.path(), &restore, None);
        result.unwrap();
        assert!(page.contains("On  ->  Off"));
        assert_eq!(unit.zones, testing::zones());

        // A backup of another car.
        unit.zones.get_mut(&0x2108).unwrap()[2] = 0x20;
        let (_, result) = run_typing(&mut unit, backups.path(), &restore, None);
        assert!(result.unwrap_err().to_string().contains("DME"));
        assert_eq!(unit.written, [0x2114, 0x2114]);
    }

    #[test]
    fn a_missing_backup_is_noticed_before_connecting() {
        let mut output = Vec::new();
        let mut console = Console { input: &mut &b""[..], output: &mut output, interactive: false };
        let connect = || -> Result<FakeUnit> { panic!("connected") };
        let command = UnitCommand::Restore("nowhere".into());
        let result = run(command, &Options::default(), connect, Path::new("backups"), &mut console);
        assert!(result.is_err());
    }
}
