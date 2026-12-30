//! The state of the text interface, and what keys and the worker's news do to it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nac_coding_link::Zones;
use nac_image::factory::CodingGroup;
use ratatui::crossterm::event::KeyCode;

use super::worker::{News, Request};
use nac_ssh::HOTSPOT;

use crate::cli::Options;
use crate::layout::Layout;
use crate::plan::Plan;
use crate::session::Permissions;
use crate::setting::Setting;
use crate::ssh::Address;
use crate::{review, text};

pub const QUIT: KeyCode = KeyCode::Char('q');
/// Goes from the settings to the page with all changes.
pub const REVIEW: KeyCode = KeyCode::Char('c');

/// How many lines Page Up and Page Down move.
const PAGE: usize = 10;

/// What a key asks the program to do.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Quit,
    Ask(Request),
}

/// How far a text is scrolled that may be longer than its place on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scroll {
    /// The first line that is shown.
    pub line: usize,
    /// What `line` is at the text's end, as it was drawn last.
    end: usize,
    /// Whether the text's end has been on the screen.
    end_seen: bool,
}

impl Scroll {
    fn press(&mut self, key: KeyCode) {
        self.line = moved(self.line, self.end + 1, key);
    }

    fn shown(&mut self, end: usize) {
        self.end = end;
        self.line = self.line.min(end);
        self.end_seen |= self.line == end;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    /// The disclaimer and the choice of the unit's address, by its number.
    Start { address: usize },
    /// The unit is worked with. During a change the program can't be left.
    Busy { text: String, percent: Option<u16>, changing: bool },
    /// The settings; with `in_groups`, the arrow keys choose the group.
    Settings { in_groups: bool },
    /// The values of the chosen setting, one of them chosen.
    Values { value: usize },
    /// All changes and their dangers, and what is typed of the confirmation.
    Review { dangers: Vec<String>, scroll: Scroll, typed: String },
    /// What came of it, or why it can't be done.
    Result { title: &'static str, text: String, scroll: Scroll },
}

impl Page {
    fn result(title: &'static str, text: String) -> Self {
        Self::Result { title, text, scroll: Scroll::default() }
    }
}

/// What was read from the unit.
#[derive(Debug)]
pub struct Coding {
    pub layout: Layout,
    pub zones: Zones,
    /// The groups that have settings.
    pub groups: Vec<CodingGroup>,
}

#[derive(Debug)]
pub struct App {
    pub page: Page,
    pub permissions: Permissions,
    pub backups: PathBuf,
    /// The addresses to choose from, with a description.
    pub addresses: Vec<(Address, &'static str)>,
    /// Known once a unit is connected.
    pub coding: Option<Coding>,
    /// The new values chosen so far, by the setting's index.
    pub edits: BTreeMap<usize, Vec<u8>>,
    /// The chosen group, and the chosen setting in it.
    pub group: usize,
    pub row: usize,
    /// Why the last key did nothing.
    pub notice: Option<String>,
}

impl App {
    pub fn new(options: &Options, backups: &Path) -> Self {
        let known = |host: &str| Address { host: host.to_owned(), port: options.port };
        let addresses = if options.host.is_some() {
            vec![(options.address(), "as given with --host")]
        } else {
            vec![
                (known(HOTSPOT), "the unit's own hotspot"),
                (known("192.168.4.2"), "the network of an open-my-nac board"),
            ]
        };
        Self {
            page: Page::Start { address: 0 },
            permissions: options.permissions,
            backups: backups.to_owned(),
            addresses,
            coding: None,
            edits: BTreeMap::new(),
            group: 0,
            row: 0,
            notice: None,
        }
    }

    /// The indices of the chosen group's settings.
    pub fn rows(&self) -> Vec<usize> {
        let Some(coding) = &self.coding else { return Vec::new() };
        let settings = coding.layout.settings.iter().enumerate();
        settings
            .filter(|(_, setting)| Some(&setting.group()) == coding.groups.get(self.group))
            .map(|(index, _)| index)
            .collect()
    }

    /// The chosen setting and its index.
    pub fn selected(&self) -> Option<(usize, &Setting)> {
        let index = *self.rows().get(self.row)?;
        Some((index, &self.coding.as_ref()?.layout.settings[index]))
    }

    /// The value a setting has on the unit.
    pub fn current(&self, setting: &Setting) -> Vec<u8> {
        self.coding.as_ref().map(|coding| setting.field.get(&coding.zones)).unwrap_or_default()
    }

    /// The chosen setting's values, with the one the unit has even if it isn't documented.
    pub fn values(&self) -> Vec<Vec<u8>> {
        let Some((_, setting)) = self.selected() else { return Vec::new() };
        let mut values = setting.choices();
        let current = self.current(setting);
        if !values.is_empty() && !values.contains(&current) {
            values.push(current);
        }
        values
    }

    /// Why a setting can't be changed here, if so.
    pub fn locked(&self, setting: &Setting) -> Option<String> {
        if let Some(danger) = review::danger(setting).filter(|_| !self.permissions.dangerous) {
            return Some(format!("needs the option --dangerous: {danger}"));
        }
        setting.choices().is_empty().then(|| "can be changed only on the command line".to_owned())
    }

    /// All changes chosen so far.
    pub fn plan(&self) -> Plan {
        let Some(coding) = &self.coding else { return Plan::default() };
        let edits = self.edits.iter().map(|(setting, value)| (*setting, &value[..]));
        Plan::of_edits(&coding.layout, &coding.zones, edits)
    }

    /// Whether the unit is being changed.
    pub fn is_changing(&self) -> bool {
        matches!(self.page, Page::Busy { changing: true, .. })
    }

    /// Takes in that the page was drawn, and where the end of its text is, if it has one that can
    /// be scrolled.
    pub fn shown(&mut self, end: Option<usize>) {
        if let (Page::Review { scroll, .. } | Page::Result { scroll, .. }, Some(end)) =
            (&mut self.page, end)
        {
            scroll.shown(end);
        }
    }

    /// Quits, unless the unit is being changed.
    pub fn leave(&mut self) -> Option<Action> {
        if self.is_changing() {
            self.notice = Some("The unit is being worked on; please wait.".to_owned());
            return None;
        }
        Some(Action::Quit)
    }

    /// Handles a pressed key.
    pub fn press(&mut self, key: KeyCode) -> Option<Action> {
        self.notice = None;
        let typing = matches!(self.page, Page::Review { .. });
        if key == QUIT && !typing {
            return self.leave();
        }
        match &mut self.page {
            Page::Start { address } => {
                if key == KeyCode::Enter {
                    let (address, _) = self.addresses[*address].clone();
                    let text = format!("Connecting to {address}");
                    self.page = Page::Busy { text, percent: None, changing: false };
                    return Some(Action::Ask(Request::Connect(address)));
                }
                *address = moved(*address, self.addresses.len(), key);
            }
            Page::Busy { .. } => {}
            Page::Settings { in_groups } => {
                let in_groups = *in_groups;
                return self.press_in_settings(in_groups, key);
            }
            Page::Values { value } => {
                let value = *value;
                self.press_in_values(value, key);
            }
            Page::Review { .. } => return self.press_in_review(key),
            Page::Result { scroll, .. } => {
                if !matches!(key, KeyCode::Enter | KeyCode::Esc) {
                    scroll.press(key);
                } else if self.coding.is_some() {
                    self.page = Page::Settings { in_groups: false };
                } else {
                    self.page = Page::Start { address: 0 };
                }
            }
        }
        None
    }

    fn press_in_settings(&mut self, in_groups: bool, key: KeyCode) -> Option<Action> {
        match key {
            KeyCode::Tab => self.page = Page::Settings { in_groups: !in_groups },
            KeyCode::Left | KeyCode::Esc => self.page = Page::Settings { in_groups: true },
            KeyCode::Right => self.page = Page::Settings { in_groups: false },
            REVIEW => {
                let plan = self.plan();
                if plan.is_empty() {
                    self.notice = Some("Nothing is changed so far.".to_owned());
                    return None;
                }
                let text = "Checking the change".to_owned();
                self.page = Page::Busy { text, percent: None, changing: false };
                return Some(Action::Ask(Request::Prepare(plan)));
            }
            KeyCode::Enter if in_groups => self.page = Page::Settings { in_groups: false },
            KeyCode::Enter => self.open_values(),
            _ if in_groups => {
                let groups = self.coding.as_ref().map_or(0, |coding| coding.groups.len());
                let group = moved(self.group, groups, key);
                if group != self.group {
                    (self.group, self.row) = (group, 0);
                }
            }
            _ => self.row = moved(self.row, self.rows().len(), key),
        }
        None
    }

    fn open_values(&mut self) {
        let Some((index, setting)) = self.selected() else { return };
        if let Some(why) = self.locked(setting) {
            let text = format!("{} {why}.", setting.title());
            self.page = Page::result("This setting is locked", text);
            return;
        }
        let chosen = self.edits.get(&index).cloned().unwrap_or_else(|| self.current(setting));
        let value = self.values().iter().position(|value| *value == chosen).unwrap_or(0);
        self.page = Page::Values { value };
    }

    fn press_in_values(&mut self, value: usize, key: KeyCode) {
        let values = self.values();
        match key {
            KeyCode::Esc => self.page = Page::Settings { in_groups: false },
            KeyCode::Enter => {
                if let Some((index, setting)) = self.selected() {
                    let is_current = values[value] == self.current(setting);
                    if is_current {
                        self.edits.remove(&index);
                    } else {
                        self.edits.insert(index, values[value].clone());
                    }
                }
                self.page = Page::Settings { in_groups: false };
            }
            _ => self.page = Page::Values { value: moved(value, values.len(), key) },
        }
    }

    fn press_in_review(&mut self, key: KeyCode) -> Option<Action> {
        let Page::Review { scroll, typed, .. } = &mut self.page else { return None };
        match key {
            KeyCode::Esc => self.page = Page::Settings { in_groups: false },
            KeyCode::Backspace => {
                typed.pop();
            }
            KeyCode::Char(c) if typed.len() < text::CONFIRMATION.len() => typed.push(c),
            KeyCode::Enter if !scroll.end_seen => {
                self.notice = Some("Scroll to the end of the changes first.".to_owned());
            }
            KeyCode::Enter if typed.eq_ignore_ascii_case(text::CONFIRMATION) => {
                let text = "Starting".to_owned();
                self.page = Page::Busy { text, percent: None, changing: true };
                return Some(Action::Ask(Request::Apply));
            }
            KeyCode::Enter => {
                self.notice =
                    Some(format!("Type {} first, or Esc to go back.", text::CONFIRMATION));
            }
            _ => scroll.press(key),
        }
        None
    }

    /// The changes to confirm, line by line. The dangers come first, so that they are seen without
    /// scrolling.
    pub fn changes(&self) -> Vec<String> {
        let (Some(coding), Page::Review { dangers, .. }) = (&self.coding, &self.page) else {
            return Vec::new();
        };
        let dangers = dangers.iter().map(|danger| format!("DANGEROUS: {danger}"));
        dangers.chain(text::changes(&coding.layout, &self.plan())).collect()
    }

    /// Takes in what the worker says.
    pub fn receive(&mut self, news: News) {
        match news {
            News::Connected { layout, zones } => {
                let mut groups: Vec<_> = layout.settings.iter().map(Setting::group).collect();
                groups.dedup();
                self.coding = Some(Coding { layout, zones, groups });
                self.edits.clear();
                (self.group, self.row) = (0, 0);
                self.page = Page::Settings { in_groups: true };
            }
            News::Progress { text: new, percent: now } => {
                if let Page::Busy { text, percent, .. } = &mut self.page {
                    (*text, *percent) = (new, now);
                }
            }
            News::Prepared { dangers } => {
                self.page =
                    Page::Review { dangers, scroll: Scroll::default(), typed: String::new() };
            }
            News::Changed { zones, changed } => {
                self.edits.clear();
                self.set_zones(Some(zones));
                let text = format!("{}\n\n{}", text::log_notice(&changed), text::AFTERWARDS);
                self.page = Page::result("Done", text);
            }
            News::Unknown { problem } => {
                self.set_zones(None);
                self.page = Page::result("The result isn't known", problem);
            }
            News::Failed { problem, zones } => {
                self.set_zones(zones);
                self.page = Page::result("That didn't work", problem);
            }
        }
    }

    /// Takes in the coding that was just read; edits that it has already are done. Without it, the
    /// unit has to be connected again.
    fn set_zones(&mut self, zones: Option<Zones>) {
        match (zones, &mut self.coding) {
            (Some(zones), Some(Coding { layout, zones: known, .. })) => {
                self.edits
                    .retain(|index, value| layout.settings[*index].field.get(&zones) != *value);
                *known = zones;
            }
            (Some(_), None) => {}
            (None, _) => {
                self.coding = None;
                self.edits.clear();
            }
        }
    }
}

/// The position in a list of `len` entries after a key was pressed.
fn moved(position: usize, len: usize, key: KeyCode) -> usize {
    let last = len.saturating_sub(1);
    match key {
        KeyCode::Up => position.saturating_sub(1),
        KeyCode::Down => (position + 1).min(last),
        KeyCode::PageUp => position.saturating_sub(PAGE),
        KeyCode::PageDown => (position + PAGE).min(last),
        KeyCode::Home => 0,
        KeyCode::End => last,
        _ => position,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::session::Changed;
    use crate::testing;

    fn new(dangerous: bool) -> App {
        let permissions = Permissions { dangerous, no_backup: false };
        App::new(&Options { permissions, ..Options::default() }, Path::new("backups"))
    }

    /// An app that has just connected to the fake unit.
    pub fn connected(dangerous: bool) -> App {
        let mut app = new(dangerous);
        app.press(KeyCode::Enter);
        app.receive(News::Connected { layout: testing::layout(), zones: testing::zones() });
        app
    }

    /// Goes to a setting with the arrow keys, as a user would.
    pub fn go_to(app: &mut App, name: &str) {
        let coding = app.coding.as_ref().unwrap();
        let index = coding.layout.find(name).unwrap();
        let group = coding.layout.settings[index].group();
        let group = coding.groups.iter().position(|other| *other == group).unwrap();
        press(app, &[KeyCode::Left, KeyCode::Home]);
        press(app, &vec![KeyCode::Down; group]);
        let row = app.rows().iter().position(|row| *row == index).unwrap();
        press(app, &[KeyCode::Right]);
        press(app, &vec![KeyCode::Down; row]);
        assert_eq!(app.selected().unwrap().0, index);
    }

    pub fn press(app: &mut App, keys: &[KeyCode]) {
        for key in keys {
            assert_eq!(app.press(*key), None, "{key:?}");
        }
    }

    pub fn type_in(app: &mut App, text: &str) {
        press(app, &text.chars().map(KeyCode::Char).collect::<Vec<_>>());
    }

    /// Goes to the page with all changes, as if the unit's flash said that they have `dangers`.
    pub fn review(app: &mut App, dangers: &[&str]) -> Plan {
        let Some(Action::Ask(Request::Prepare(plan))) = app.press(REVIEW) else {
            panic!("{:?}", app.page)
        };
        assert!(matches!(app.page, Page::Busy { changing: false, .. }), "{:?}", app.page);
        let dangers = dangers.iter().map(|danger| (*danger).to_owned()).collect();
        app.receive(News::Prepared { dangers });
        plan
    }

    #[test]
    fn the_unit_is_chosen_from_a_list_unless_it_is_given() {
        let mut app = new(false);
        press(&mut app, &[KeyCode::Down]);
        let second = Address { host: "192.168.4.2".to_owned(), port: 22 };
        assert_eq!(app.press(KeyCode::Enter), Some(Action::Ask(Request::Connect(second))));

        let options = Options { host: Some("127.0.0.1".into()), port: 2222, ..Options::default() };
        let mut app = App::new(&options, Path::new("backups"));
        assert_eq!(app.addresses.len(), 1);
        assert_eq!(
            app.press(KeyCode::Enter),
            Some(Action::Ask(Request::Connect(options.address())))
        );
    }

    #[test]
    fn a_change_goes_through_values_and_review_to_the_worker() {
        let mut app = connected(false);
        press(&mut app, &[REVIEW]);
        assert!(app.notice.is_some(), "nothing to review yet");

        go_to(&mut app, "BZ3");
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.page, Page::Values { value: 0 }, "the current value is chosen");
        press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
        let plan = review(&mut app, &[]);
        assert_eq!(plan.zones.len(), 1);
        assert_eq!(plan.zones[0].new, [0x90, 0]);
        app.shown(Some(0));
        press(&mut app, &[KeyCode::Enter]);
        assert!(matches!(app.page, Page::Review { .. }), "not without the confirmation");
        type_in(&mut app, "yes");
        assert_eq!(app.press(KeyCode::Enter), Some(Action::Ask(Request::Apply)));

        assert_eq!(app.press(QUIT), None, "not in the middle of a change");
        let mut zones = testing::zones();
        zones.insert(0x2114, vec![0x90, 0]);
        let changed = Changed { folder: "backups/1".into(), log_problem: None };
        app.receive(News::Changed { zones, changed });
        press(&mut app, &[KeyCode::Enter]);
        assert!(app.edits.is_empty());
        let (_, browser) = app.selected().unwrap();
        assert_eq!(app.current(browser), [1]);
    }

    #[test]
    fn choosing_the_units_value_again_takes_the_change_back() {
        let mut app = connected(false);
        go_to(&mut app, "BZ3");
        press(&mut app, &[KeyCode::Enter, KeyCode::Down, KeyCode::Enter]);
        assert_eq!(app.edits.len(), 1);
        press(&mut app, &[KeyCode::Enter, KeyCode::Up, KeyCode::Enter]);
        assert!(app.edits.is_empty());
    }

    #[test]
    fn dangerous_settings_open_only_with_the_option() {
        let mut app = connected(false);
        go_to(&mut app, "DME");
        press(&mut app, &[KeyCode::Enter]);
        assert!(locked_because(&app).contains("--dangerous: tells the unit what car"));
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.page, Page::Settings { in_groups: false });
        assert_eq!(app.selected().unwrap().1.id, "DME");

        let mut app = connected(true);
        go_to(&mut app, "DME");
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.page, Page::Values { value: 0 });

        go_to_block(&mut app);
    }

    /// What the page says about a locked setting.
    fn locked_because(app: &App) -> &str {
        match &app.page {
            Page::Result { title: "This setting is locked", text, .. } => text,
            page => panic!("{page:?}"),
        }
    }

    fn go_to_block(app: &mut App) {
        press(app, &[KeyCode::Esc]);
        go_to(app, "ERG_OVIP_VISIOPARK_TELE");
        press(app, &[KeyCode::Enter]);
        assert!(locked_because(app).contains("command line"));
    }

    #[test]
    fn a_value_without_a_meaning_is_shown_and_can_stay() {
        let mut app = connected(false);
        app.coding.as_mut().unwrap().zones.get_mut(&0x2125).unwrap()[0] = 3;
        go_to(&mut app, "DUP");
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.page, Page::Values { value: 3 });
        press(&mut app, &[KeyCode::Enter]);
        assert!(app.edits.is_empty());
    }

    #[test]
    fn after_a_lost_connection_it_starts_again() {
        let mut app = connected(false);
        app.receive(News::Failed { problem: "gone".to_owned(), zones: None });
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.page, Page::Start { address: 0 });

        let mut app = connected(false);
        app.receive(News::Unknown { problem: "lost".to_owned() });
        assert!(matches!(app.page, Page::Result { title: "The result isn't known", .. }));
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.page, Page::Start { address: 0 });

        let mut app = connected(false);
        app.receive(News::Failed { problem: "refused".into(), zones: Some(testing::zones()) });
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.page, Page::Settings { in_groups: false });
    }

    #[test]
    fn after_a_partly_failed_change_only_the_missing_edits_stay() {
        let mut app = connected(false);
        for name in ["BZ3", "DZR"] {
            go_to(&mut app, name);
            press(&mut app, &[KeyCode::Enter, KeyCode::Down, KeyCode::Enter]);
        }
        assert_eq!(app.edits.len(), 2);
        let mut zones = testing::zones();
        zones.insert(0x2114, vec![0x90, 0]);
        app.receive(News::Failed { problem: "refused".into(), zones: Some(zones) });
        let missing = app.coding.as_ref().unwrap().layout.find("DZR").unwrap();
        assert_eq!(app.edits, BTreeMap::from([(missing, vec![1])]));
    }

    #[test]
    fn ctrl_c_leaves_every_page_except_during_a_change() {
        let mut app = connected(false);
        let busy = |changing| Page::Busy { text: String::new(), percent: None, changing };
        for page in [
            Page::Start { address: 0 },
            busy(false),
            Page::Settings { in_groups: false },
            Page::Values { value: 0 },
            Page::Review { dangers: Vec::new(), scroll: Scroll::default(), typed: String::new() },
            Page::result("Done", String::new()),
        ] {
            app.page = page;
            assert_eq!(app.leave(), Some(Action::Quit), "{:?}", app.page);
        }
        app.page = busy(true);
        assert_eq!(app.leave(), None);
        assert!(app.notice.is_some());
    }

    #[test]
    fn q_can_be_typed_on_the_review_page_and_quits_elsewhere() {
        let mut app = connected(false);
        go_to(&mut app, "BZ3");
        press(&mut app, &[KeyCode::Enter, KeyCode::Down, KeyCode::Enter]);
        review(&mut app, &[]);
        press(&mut app, &[QUIT]);
        assert!(matches!(&app.page, Page::Review { typed, .. } if typed == "q"));
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!(app.press(QUIT), Some(Action::Quit));
    }
}
