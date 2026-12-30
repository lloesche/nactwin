//! Working with one unit, with every safeguard: nothing else in the program writes to a unit.

use std::path::{Path, PathBuf};

use nac_coding_link::{Error, FLASH_LEN, Unit, Zones, hex};

use crate::backup;
use crate::layout::Layout;
use crate::message::{Message, Result};
use crate::plan::Plan;
use crate::stored::StoredCoding;
use crate::text;

/// What the user allowed with options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    /// Changes that need `--dangerous`.
    pub dangerous: bool,
    /// Changes without keeping a backup.
    pub no_backup: bool,
}

/// How far a change has come.
#[derive(Debug, PartialEq, Eq)]
pub enum Progress<'a> {
    /// So many bytes of the flash have been read.
    Flash(u64),
    /// The backup is complete, in this folder.
    BackedUp(&'a Path),
    /// The unit makes the change, which writes so many zones.
    Writing { zones: usize },
}

/// A change that was compared with the unit's flash, for the user to confirm.
#[derive(Debug)]
pub struct Prepared {
    plan: Plan,
    dangers: Vec<String>,
    /// The flash before the change, for the backup.
    flash: Vec<u8>,
}

impl Prepared {
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// Everything that is dangerous about the change; only `--dangerous` lets it get this far.
    pub fn dangers(&self) -> &[String] {
        &self.dangers
    }
}

/// What came of a change that the unit didn't report as failed.
#[derive(Debug)]
pub enum Outcome {
    Changed(Changed),
    /// The connection was lost before the unit answered, so it may have made the change or not. The
    /// message says so and what to do.
    Unknown(Message),
}

/// A change that was made.
#[derive(Debug)]
pub struct Changed {
    /// The folder with the backup and the log.
    pub folder: PathBuf,
    /// Why the log doesn't say that the change was made, if so.
    pub log_problem: Option<Message>,
}

#[derive(Debug)]
pub struct Session<'a, U> {
    unit: U,
    permissions: Permissions,
    backups: &'a Path,
    layout: Layout,
    zones: Zones,
    /// The folder of this session's backup and log, from the first change on.
    folder: Option<PathBuf>,
}

impl<'a, U: Unit> Session<'a, U> {
    /// Reads what the unit is and its coding. Backups go into a new folder in `backups`.
    pub fn open(mut unit: U, permissions: Permissions, backups: &'a Path) -> Result<Self> {
        let layout = Layout::new(&unit.info()?)?;
        let zones = unit.read_zones()?;
        Ok(Self { unit, permissions, backups, layout, zones, folder: None })
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The unit's coding as it was last read.
    pub fn zones(&self) -> &Zones {
        &self.zones
    }

    /// Makes a backup and returns its folder.
    pub fn back_up(&mut self, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf> {
        self.refresh()?;
        let flash = self.read_flash(progress)?;
        self.store_backup(&flash, progress)
    }

    fn read_flash(&mut self, progress: &mut dyn FnMut(Progress)) -> Result<Vec<u8>> {
        let mut flash = Vec::with_capacity(FLASH_LEN as usize);
        let mut reported = None;
        self.unit.read_flash(&mut |piece| {
            flash.extend_from_slice(piece);
            // Once for each MiB is enough.
            let done = flash.len() as u64;
            if reported.replace(done >> 20) != Some(done >> 20) {
                progress(Progress::Flash(done));
            }
            Ok(())
        })?;
        if flash.len() as u64 != FLASH_LEN {
            return Err(Message::new(format!(
                "the unit's flash has {} bytes instead of {FLASH_LEN}; nothing was changed",
                flash.len()
            )));
        }
        Ok(flash)
    }

    fn store_backup(&self, flash: &[u8], progress: &mut dyn FnMut(Progress)) -> Result<PathBuf> {
        let folder = backup::create(self.backups, &self.layout, &self.zones, flash)?;
        progress(Progress::BackedUp(&folder));
        Ok(folder)
    }

    fn permit(&self, dangers: &[String]) -> Result<()> {
        if self.permissions.dangerous || dangers.is_empty() {
            return Ok(());
        }
        let dangers: String = dangers.iter().map(|danger| format!("\n  {danger}")).collect();
        Err(Message::new(format!("this needs the option --dangerous:{dangers}")))
    }

    /// Reads the coding again to find out whether `plan` still fits, and the flash to find out
    /// whether it changes nothing else, and what is dangerous about it. Fails if the user's options
    /// don't allow that. Nothing is changed yet.
    pub fn prepare(&mut self, plan: Plan, progress: &mut dyn FnMut(Progress)) -> Result<Prepared> {
        let mut dangers = plan.dangers(&self.layout);
        self.permit(&dangers)?;
        self.refresh()?;
        if let Some(change) =
            plan.zones.iter().find(|change| self.zones[&change.zone] != change.old)
        {
            return Err(Message::new(format!(
                "the coding was changed by something else meanwhile (zone {:04X} has {} now); \
                 nothing was changed. Look at the settings again",
                change.zone,
                hex(&self.zones[&change.zone])
            )));
        }
        let flash = self.read_flash(progress)?;
        let stored = StoredCoding::parse(&flash)?.check(&self.layout, &self.zones, &plan.zones)?;
        self.permit(&stored)?;
        dangers.extend(stored);
        Ok(Prepared { plan, dangers, flash })
    }

    /// Makes a change that the user has confirmed, after a backup if it is the session's first.
    /// After an error or an unknown outcome, [`Self::zones`] may be out of date.
    pub fn apply(
        &mut self,
        change: Prepared,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Outcome> {
        let folder = self.keep_records(&change, progress).map_err(|problem| {
            Message::new(format!(
                "nothing was changed, as the backup or the log couldn't be written: {problem}"
            ))
        })?;
        let plan = change.plan;
        progress(Progress::Writing { zones: plan.zones.len() });
        let result = self.unit.write_zones(&plan.zones);
        let logged = backup::log(
            &folder,
            &[match &result {
                Ok(()) => "changed all of it".to_owned(),
                Err(Error::Connection(err)) => format!("RESULT UNKNOWN, connection lost: {err}"),
                Err(err) => format!("FAILED: {err}"),
            }],
        );
        let log = match &logged {
            Ok(()) => format!("The log is in {}", folder.display()),
            Err(problem) => format!("The log couldn't be written: {problem}"),
        };
        match result {
            Ok(()) => {
                let new = plan.zones.into_iter().map(|change| (change.zone, change.new));
                self.zones.extend(new);
                Ok(Outcome::Changed(Changed { folder, log_problem: logged.err() }))
            }
            Err(Error::Connection(err)) => Ok(Outcome::Unknown(Message::new(format!(
                "The connection was lost during the change: {err}\n{} {log}",
                text::RESULT_UNKNOWN
            )))),
            Err(err) => Err(Message::new(format!(
                "the change failed. Look at the settings again before you go on. {log}\n{err}"
            ))),
        }
    }

    /// Makes the backup if this is the session's first change, and logs what will be changed.
    /// Returns the folder with both.
    fn keep_records(
        &mut self,
        change: &Prepared,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<PathBuf> {
        let Prepared { plan, dangers, flash } = change;
        let folder = match &self.folder {
            Some(folder) => folder.clone(),
            None if self.permissions.no_backup => backup::create_log_only(self.backups)?,
            None => self.store_backup(flash, progress)?,
        };
        self.folder = Some(folder.clone());

        let dangers = dangers.iter().map(|danger| format!("DANGEROUS {danger}"));
        let changes = plan.zones.iter().map(|change| {
            format!(
                "changing zone {:04X} from {} to {}{}",
                change.zone,
                hex(&change.old),
                hex(&change.new),
                self.describe(plan, change.zone)
            )
        });
        backup::log(&folder, &dangers.chain(changes).collect::<Vec<_>>())?;
        Ok(folder)
    }

    /// Reads the coding again.
    pub fn refresh(&mut self) -> Result<()> {
        self.zones = self.unit.read_zones()?;
        Ok(())
    }

    /// The settings that `plan` changes in a zone, for the log.
    fn describe(&self, plan: &Plan, zone: u16) -> String {
        plan.settings
            .iter()
            .map(|change| (&self.layout.settings[change.setting], change))
            .filter(|(setting, _)| setting.field.zone == zone)
            .map(|(setting, change)| {
                let (old, new) = (setting.describe(&change.old), setting.describe(&change.new));
                format!("; {}: {old} -> {new}", setting.id)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, io, thread};

    use nac_coding_link::{Client, serve};

    use super::*;
    use crate::testing::{FakeUnit, TestFolder};

    const NORMAL: Permissions = Permissions { dangerous: false, no_backup: false };

    fn plan<U: Unit>(session: &Session<U>, edits: &[(&str, u8)]) -> Plan {
        let edits: Vec<_> = edits
            .iter()
            .map(|(name, value)| (session.layout().find(name).unwrap(), [*value]))
            .collect();
        let edits = edits.iter().map(|(setting, value)| (*setting, &value[..]));
        Plan::of_edits(session.layout(), session.zones(), edits)
    }

    /// Prepares and makes a change; returns the folder with the log.
    fn change<U: Unit>(
        session: &mut Session<U>,
        plan: &Plan,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<PathBuf> {
        let prepared = session.prepare(plan.clone(), progress)?;
        match session.apply(prepared, progress)? {
            Outcome::Changed(Changed { folder, log_problem }) => {
                assert_eq!(log_problem, None);
                Ok(folder)
            }
            Outcome::Unknown(problem) => panic!("{problem}"),
        }
    }

    #[test]
    fn the_first_change_makes_a_backup_and_every_change_is_logged() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let mut backed_up = 0;
        let mut progress = |progress: Progress| {
            backed_up += usize::from(matches!(progress, Progress::BackedUp(_)));
        };

        let on = plan(&session, &[("BZ3", 1)]);
        let folder = change(&mut session, &on, &mut progress).unwrap();
        let more = plan(&session, &[("DZR", 1)]);
        assert_eq!(change(&mut session, &more, &mut progress).unwrap(), folder);

        assert_eq!(backed_up, 1);
        assert_eq!(backup::load(&folder).unwrap(), crate::testing::zones(), "as it was before");
        let log = fs::read_to_string(folder.join("changes.log")).unwrap();
        assert!(log.contains("changing zone 2114 from 1000 to 9000; BZ3: Off -> On\n"), "{log}");
        assert_eq!(log.lines().count(), 4);
        assert_eq!(unit.written, [0x2114, 0x2108]);
        assert_eq!(unit.flash_reads, 2, "the flash is looked at before every change");
        assert_eq!(unit.zones[&0x2114], [0x90, 0]);
    }

    #[test]
    fn without_a_backup_nothing_is_written() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit { flash_len: 1000, ..FakeUnit::default() };
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let on = plan(&session, &[("BZ3", 1)]);
        assert!(change(&mut session, &on, &mut |_| {}).is_err());
        assert!(session.back_up(&mut |_| {}).is_err());
        assert!(backups.entries().is_empty(), "half a backup is none");
        assert_eq!(unit.write_requests, 0);
    }

    #[test]
    fn a_failure_before_the_write_says_that_nothing_was_changed() {
        let folder = TestFolder::new();
        // A file where the backups' folder would be.
        let backups = folder.path().join("file");
        fs::write(&backups, "").unwrap();
        let mut unit = FakeUnit::default();
        let mut session = Session::open(&mut unit, NORMAL, &backups).unwrap();
        let on = plan(&session, &[("BZ3", 1)]);
        let problem = change(&mut session, &on, &mut |_| {}).unwrap_err().to_string();
        assert!(problem.starts_with("nothing was changed"), "{problem}");
        assert_eq!(unit.write_requests, 0);

        // The backup works, but the log doesn't any more.
        let backups = TestFolder::new();
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let log = change(&mut session, &on, &mut |_| {}).unwrap().join("changes.log");
        let before = fs::read_to_string(&log).unwrap();
        let set_read_only = |read_only| {
            let mut permissions = fs::metadata(&log).unwrap().permissions();
            permissions.set_readonly(read_only);
            fs::set_permissions(&log, permissions).unwrap();
        };
        set_read_only(true);
        let more = plan(&session, &[("DZR", 1), ("DUP", 1)]);
        let result = change(&mut session, &more, &mut |_| {});
        set_read_only(false);
        let problem = result.unwrap_err().to_string();
        assert!(problem.starts_with("nothing was changed"), "{problem}");
        assert_eq!(fs::read_to_string(&log).unwrap(), before);
        assert_eq!(unit.write_requests, 1);
    }

    #[test]
    fn a_plan_for_another_coding_is_refused_before_the_flash_is_read() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let on = plan(&session, &[("BZ3", 1)]);
        session.unit.zones.insert(0x2114, vec![0x30, 0]);
        let problem = session.prepare(on, &mut |_| {}).unwrap_err().to_string();
        assert!(problem.contains("zone 2114 has 3000 now"), "{problem}");
        assert!(problem.contains("nothing was changed"), "{problem}");
        assert_eq!(session.zones()[&0x2114], [0x30, 0], "what was read is known");
        assert_eq!((unit.flash_reads, unit.write_requests), (0, 0));
    }

    #[test]
    fn the_backup_is_left_out_only_if_the_user_says_so_and_the_log_never() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let permissions = Permissions { no_backup: true, ..NORMAL };
        let mut session = Session::open(&mut unit, permissions, backups.path()).unwrap();
        let on = plan(&session, &[("BZ3", 1)]);
        let folder = change(&mut session, &on, &mut |_| {}).unwrap();
        assert_eq!((unit.flash_reads, &unit.written[..]), (1, &[0x2114][..]));
        assert!(folder.join("changes.log").exists());
        assert!(backup::load(&folder).is_err());
    }

    #[test]
    fn dangerous_changes_need_the_option() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let brand = plan(&session, &[("BZ3", 1), ("DME", 1)]);
        let problem = change(&mut session, &brand, &mut |_| {}).unwrap_err().to_string();
        assert!(problem.contains("--dangerous") && problem.contains("DME"), "{problem}");
        assert!(unit.written.is_empty() && unit.flash_reads == 0);

        let permissions = Permissions { dangerous: true, no_backup: true };
        let mut session = Session::open(&mut unit, permissions, backups.path()).unwrap();
        change(&mut session, &brand, &mut |_| {}).unwrap();
        assert_eq!(unit.written.len(), 2);
    }

    #[test]
    fn a_change_that_would_silently_change_more_is_refused_in_any_case() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit::default();
        let browser = nac_image::factory::catalog::lookup("ERG_OVIP_EHT_BTEL_CONF_WEB_PORTAL_001");
        unit.keys.insert(browser.unwrap().id, vec![0]);
        for permissions in [NORMAL, Permissions { dangerous: true, no_backup: true }] {
            let mut session = Session::open(&mut unit, permissions, backups.path()).unwrap();
            let on = plan(&session, &[("BZ3", 1)]);
            let problem = change(&mut session, &on, &mut |_| {}).unwrap_err().to_string();
            assert!(problem.contains("two copies differ") && problem.contains("EHT"), "{problem}");
        }
        assert_eq!(unit.write_requests, 0);
        assert!(backups.entries().is_empty());
    }

    #[test]
    fn a_unit_that_was_never_coded_needs_the_option() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit { keys: Default::default(), ..FakeUnit::default() };
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let on = plan(&session, &[("BZ3", 1)]);
        let problem = change(&mut session, &on, &mut |_| {}).unwrap_err().to_string();
        assert!(problem.contains("--dangerous") && problem.contains("never"), "{problem}");
        assert_eq!(unit.write_requests, 0);

        let permissions = Permissions { dangerous: true, no_backup: true };
        let mut session = Session::open(&mut unit, permissions, backups.path()).unwrap();
        let prepared = session.prepare(on, &mut |_| {}).unwrap();
        assert!(prepared.dangers()[0].contains("zone 2114"), "{:?}", prepared.dangers());
        assert!(backups.entries().is_empty(), "nothing is done before the confirmation");
        let Outcome::Changed(Changed { folder, .. }) =
            session.apply(prepared, &mut |_| {}).unwrap()
        else {
            panic!("the connection isn't lost")
        };
        let log = fs::read_to_string(folder.join("changes.log")).unwrap();
        assert!(log.contains("DANGEROUS zone 2114"), "{log}");
        assert_eq!(unit.written, [0x2114]);
    }

    #[test]
    fn a_failure_is_said_and_logged() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit { refuses: Some(0x2114), ..FakeUnit::default() };
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let changes = plan(&session, &[("BZ3", 1), ("DZR", 1), ("DUP", 1)]);
        let problem = change(&mut session, &changes, &mut |_| {}).unwrap_err().to_string();
        assert!(problem.contains("refused zone 2114"), "{problem}");
        assert!(problem.find("Look at the settings") < problem.find("refused"), "advice first");
        session.refresh().unwrap();
        assert_eq!(session.zones()[&0x2108][6], 0x20, "what was changed is known");
        assert_eq!((unit.write_requests, &unit.written[..]), (1, &[0x2108][..]));
        assert_eq!(unit.zone_reads, 3, "at first, before the change and after it");
        let log = fs::read_to_string(backups.entries()[0].join("changes.log")).unwrap();
        assert!(log.contains("FAILED: the coding service refused zone 2114"));
    }

    #[test]
    fn after_a_lost_connection_the_result_is_unknown() {
        let backups = TestFolder::new();
        let mut unit = FakeUnit { loses_connection: true, ..FakeUnit::default() };
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let on = plan(&session, &[("BZ3", 1)]);
        let prepared = session.prepare(on, &mut |_| {}).unwrap();
        let Outcome::Unknown(problem) = session.apply(prepared, &mut |_| {}).unwrap() else {
            panic!("the unit didn't answer")
        };
        let problem = problem.to_string();
        assert!(problem.contains(text::RESULT_UNKNOWN), "{problem}");
        assert!(!problem.contains("failed"), "{problem}");
        let log = fs::read_to_string(backups.entries()[0].join("changes.log")).unwrap();
        assert!(log.contains("RESULT UNKNOWN") && !log.contains("changed all"), "{log}");
    }

    #[test]
    fn a_change_whose_last_log_line_is_missing_is_still_made() {
        let backups = TestFolder::new();
        let mut unit =
            FakeUnit { breaks_logs_in: Some(backups.path().into()), ..FakeUnit::default() };
        let mut session = Session::open(&mut unit, NORMAL, backups.path()).unwrap();
        let on = plan(&session, &[("BZ3", 1)]);
        let prepared = session.prepare(on, &mut |_| {}).unwrap();
        let Outcome::Changed(changed) = session.apply(prepared, &mut |_| {}).unwrap() else {
            panic!("the connection isn't lost")
        };
        assert!(changed.log_problem.is_some());
        assert_eq!(session.zones()[&0x2114], [0x90, 0]);
        assert_eq!(unit.written, [0x2114]);
    }

    /// The whole way: the link's client, two pipes, the link's server and the unit.
    #[test]
    fn works_over_the_link() {
        let backups = TestFolder::new();
        let (requests, to_unit) = io::pipe().unwrap();
        let (answers, to_client) = io::pipe().unwrap();
        let unit = thread::spawn(move || {
            let mut unit = FakeUnit::default();
            serve(&mut unit, requests, to_client).unwrap();
            unit
        });
        let client = Client::new(answers, to_unit);
        let mut session = Session::open(client, NORMAL, backups.path()).unwrap();
        let on = plan(&session, &[("BZ3", 1)]);
        let folder = change(&mut session, &on, &mut |_| {}).unwrap();
        session.refresh().unwrap();
        assert_eq!(session.zones()[&0x2114], [0x90, 0]);
        assert!(backup::load(&folder).is_ok());
        drop(session);
        assert_eq!(unit.join().unwrap().written, [0x2114]);
    }
}
