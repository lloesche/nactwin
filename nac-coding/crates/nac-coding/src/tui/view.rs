//! Draws the text interface.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Gauge, List, ListItem, ListState, Paragraph, Wrap};

use super::app::{App, Coding, Page, Scroll};
use crate::setting::Setting;
use crate::{review, text};

const TITLE: Style = Style::new().add_modifier(Modifier::BOLD);
const DIMMED: Style = Style::new().add_modifier(Modifier::DIM);
const CHOSEN: Style = Style::new().add_modifier(Modifier::REVERSED);
const CHANGED: Style = Style::new().fg(Color::Green).add_modifier(Modifier::BOLD);
const WARNING: Style = Style::new().fg(Color::Yellow);
const DANGER: Style = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);

/// Draws the page. If it has a text that can be scrolled, returns how far that is at its end.
pub fn draw(frame: &mut Frame, app: &App) -> Option<usize> {
    let [header, body, footer] =
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1), Constraint::Length(1)])
            .areas(frame.area());
    draw_header(frame, header, app);
    draw_footer(frame, footer, app);
    match &app.page {
        Page::Start { address } => draw_start(frame, body, app, *address),
        Page::Busy { text, percent, .. } => draw_busy(frame, body, text, *percent),
        Page::Settings { in_groups } => draw_settings(frame, body, app, *in_groups),
        Page::Values { value } => {
            draw_settings(frame, body, app, false);
            draw_values(frame, body, app, *value);
        }
        Page::Review { scroll, typed, .. } => return draw_review(frame, body, app, scroll, typed),
        Page::Result { title, text, scroll } => {
            return draw_scrolled(frame, body, title, paragraph(text.as_str()), scroll);
        }
    }
    None
}

fn paragraph<'a>(text: impl Into<ratatui::text::Text<'a>>) -> Paragraph<'a> {
    Paragraph::new(text).wrap(Wrap { trim: false })
}

/// Draws a text that may be longer than its place, and says so if there is more below. Returns how
/// far it is scrolled at its end, unless there is no place for any of it.
fn draw_scrolled(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    text: Paragraph,
    scroll: &Scroll,
) -> Option<usize> {
    let mut block = Block::bordered().title(title);
    let inner = block.inner(area);
    if inner.is_empty() {
        frame.render_widget(block, area);
        return None;
    }
    let end = text.line_count(inner.width).saturating_sub(inner.height.into());
    let line = scroll.line.min(end);
    if line < end {
        let more = format!("{} more line(s) below", end - line);
        block = block.title_bottom(Line::styled(more, WARNING));
    }
    let line = u16::try_from(line).unwrap_or(u16::MAX);
    frame.render_widget(text.block(block).scroll((line, 0)), area);
    Some(end)
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![Span::styled("nac-coding", TITLE)];
    if app.permissions.dangerous {
        spans.push(Span::styled("  DANGEROUS changes allowed", DANGER));
    }
    if app.permissions.no_backup {
        spans.push(Span::styled("  NO BACKUP", DANGER));
    }
    frame.render_widget(Line::from(spans), area);
}

/// Why the last key did nothing, or else what the keys do.
fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let line = match (&app.notice, &app.page) {
        (Some(notice), _) => Line::styled(notice.as_str(), WARNING),
        (None, Page::Start { .. }) => Line::raw("Up/Down choose  Enter connect  q quit"),
        (None, Page::Busy { changing: true, .. }) => {
            Line::raw("Leave the ignition on and stay near the car")
        }
        (None, Page::Busy { .. }) => Line::raw("q quit"),
        (None, Page::Settings { .. }) => Line::raw(format!(
            "Arrows/Tab move  Enter change  c continue with {} change(s)  q quit",
            app.edits.len()
        )),
        (None, Page::Values { .. }) => Line::raw("Up/Down choose  Enter take it  Esc back"),
        (None, Page::Review { .. }) => Line::raw("Up/Down scroll  Enter go on  Esc back"),
        (None, Page::Result { .. }) => Line::raw("Up/Down scroll  Enter go on  q quit"),
    };
    frame.render_widget(line, area);
}

fn draw_start(frame: &mut Frame, area: Rect, app: &App, address: usize) {
    let [disclaimer, addresses] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(app.addresses.len() as u16 + 2)])
            .areas(area);
    let block = Block::bordered().title("Read this first");
    frame.render_widget(paragraph(text::DISCLAIMER).style(WARNING).block(block), disclaimer);
    let items = app.addresses.iter().map(|(address, what)| format!("{address}  ({what})"));
    draw_list(frame, addresses, "Where is the unit?", items.map(ListItem::new), address, true);
}

fn draw_list<'a>(
    frame: &mut Frame,
    area: Rect,
    title: &'a str,
    items: impl Iterator<Item = ListItem<'a>>,
    chosen: usize,
    focused: bool,
) {
    let block = Block::bordered().title(title);
    let highlight = if focused { CHOSEN } else { TITLE };
    let list = List::new(items).block(block).highlight_style(highlight).highlight_symbol("> ");
    frame.render_stateful_widget(list, area, &mut ListState::default().with_selected(Some(chosen)));
}

fn draw_busy(frame: &mut Frame, area: Rect, text: &str, percent: Option<u16>) {
    let [message, bar, _] =
        Layout::vertical([Constraint::Length(4), Constraint::Length(1), Constraint::Fill(1)])
            .areas(area);
    frame.render_widget(paragraph(format!("\n{text} ...")), message);
    if let Some(percent) = percent {
        frame.render_widget(Gauge::default().percent(percent.min(100)), bar);
    }
}

fn draw_settings(frame: &mut Frame, area: Rect, app: &App, in_groups: bool) {
    let Some(Coding { groups, .. }) = &app.coding else { return };
    let [lists, details] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(9)]).areas(area);
    let [left, right] =
        Layout::horizontal([Constraint::Length(28), Constraint::Fill(1)]).areas(lists);
    let names = groups.iter().map(|group| ListItem::new(group.label_en()));
    draw_list(frame, left, "Topics", names, app.group, in_groups);
    let rows = app.rows();
    // What the border and the highlighted line's arrow leave.
    let width = right.width.saturating_sub(4).into();
    let settings = rows.iter().map(|index| setting_item(app, *index, width));
    draw_list(frame, right, "Settings (! is dangerous)", settings, app.row, !in_groups);
    draw_details(frame, details, app);
}

/// A mark if the setting is dangerous, its name and value, the new value if one is chosen, and at
/// the end of the line, `width` columns long, its code.
fn setting_item(app: &App, index: usize, width: usize) -> ListItem<'_> {
    let Some(coding) = &app.coding else { return ListItem::new("") };
    let setting = &coding.layout.settings[index];
    let style = if app.locked(setting).is_some() { DIMMED } else { Style::new() };
    let value = setting.describe(&app.current(setting));
    let mark = if review::danger(setting).is_some() { "! " } else { "  " };
    let mut line = Line::from(vec![
        Span::styled(mark, DANGER),
        Span::styled(format!("{}: {value}", setting.title()), style),
    ]);
    if let Some(new) = app.edits.get(&index) {
        line.push_span(Span::styled(format!("  ->  {}", setting.describe(new)), CHANGED));
    }
    if let Some(code) = setting.code() {
        let gap = width.saturating_sub(line.width() + code.len()).max(2);
        line.push_span(Span::styled(format!("{:gap$}{code}", ""), DIMMED));
    }
    ListItem::new(line)
}

fn draw_details(frame: &mut Frame, area: Rect, app: &App) {
    let Some((_, setting)) = app.selected() else { return };
    let mut lines = vec![Line::raw(setting.summary())];
    if let Some(locked) = app.locked(setting) {
        lines.push(Line::styled(format!("This setting {locked}."), WARNING));
    } else if let Some(danger) = review::danger(setting) {
        lines.push(Line::styled(format!("DANGEROUS: {danger}."), DANGER));
    }
    lines.push(Line::styled(full_names(setting), DIMMED));
    let block = Block::bordered().title(setting.title());
    frame.render_widget(paragraph(lines).block(block), area);
}

fn full_names(setting: &Setting) -> String {
    let names: Vec<_> = setting.names.iter().map(|name| name.resource.as_str()).collect();
    format!("Zone {:04X}, {}", setting.field.zone, names.join(", "))
}

fn draw_values(frame: &mut Frame, area: Rect, app: &App, chosen: usize) {
    let Some((_, setting)) = app.selected() else { return };
    let current = app.current(setting);
    let values = app.values();
    let height = (values.len() as u16).saturating_add(2).min(area.height);
    let width = (area.width * 3 / 4).max(40).min(area.width);
    let area = area.centered(Constraint::Length(width), Constraint::Length(height));
    let items = values.iter().map(|value| {
        let mark = if *value == current { "  (now)" } else { "" };
        ListItem::new(format!("{}{mark}", setting.describe(value)))
    });
    frame.render_widget(Clear, area);
    draw_list(frame, area, setting.title(), items, chosen, true);
}

fn draw_review(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    scroll: &Scroll,
    typed: &str,
) -> Option<usize> {
    let backup = text::backup_notice(app.permissions.no_backup, &app.backups);
    let notes = paragraph(vec![
        Line::styled(text::DISCLAIMER, WARNING),
        Line::styled(backup, if app.permissions.no_backup { DANGER } else { Style::new() }),
    ]);
    let confirmation = format!("Type {} to go on: {typed}_", text::CONFIRMATION);
    // The notes have their height on 80 columns.
    let [changes, below, last] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(10), Constraint::Length(1)])
            .areas(area);
    let lines = app.changes().into_iter().map(|line| {
        let style = if line.starts_with("DANGEROUS") { DANGER } else { Style::new() };
        Line::styled(line, style)
    });
    let title = format!("{} setting(s) will be changed", app.plan().settings.len());
    frame.render_widget(notes, below);
    frame.render_widget(Line::styled(confirmation, TITLE), last);
    draw_scrolled(frame, changes, &title, paragraph(lines.collect::<Vec<_>>()), scroll)
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::crossterm::event::KeyCode;

    use super::super::app::Action;
    use super::super::app::tests::{connected, go_to, press, review, type_in};
    use super::super::worker::{News, Request};
    use super::*;
    use crate::cli::Options;

    fn render(app: &App) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(100, 34)).unwrap();
        terminal.draw(|frame| _ = draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// Draws the page and lets the app know, as the program does.
    fn show(app: &mut App) -> String {
        let mut end = None;
        let mut terminal = Terminal::new(TestBackend::new(100, 34)).unwrap();
        terminal.draw(|frame| end = draw(frame, app)).unwrap();
        app.shown(end);
        screen(app)
    }

    /// The screen as text, with lines that were wrapped joined again.
    fn screen(app: &App) -> String {
        let buffer = render(app);
        let width = buffer.area.width as usize;
        let cells: Vec<&str> = buffer.content.iter().map(|cell| cell.symbol()).collect();
        let lines: Vec<String> = cells
            .chunks(width)
            .map(|line| line.concat().trim_matches([' ', '│']).to_owned())
            .collect();
        lines.join(" ")
    }

    /// The settings in the list, line by line, without the border and the arrow.
    fn listed(app: &App) -> Vec<String> {
        let buffer = render(app);
        let width = buffer.area.width as usize;
        let list = buffer.content.chunks(width).skip(2).map(|row| &row[31..width - 1]);
        let lines = list.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>());
        lines.take_while(|line| !line.starts_with('─')).collect()
    }

    /// Whether `text`, which is on the screen, is dimmed.
    fn is_dimmed(app: &App, text: &str) -> bool {
        let buffer = render(app);
        let cells = &buffer.content;
        let length = text.chars().count();
        let found = cells
            .windows(length)
            .find(|cells| cells.iter().map(|cell| cell.symbol()).collect::<String>() == text);
        let found = found.unwrap_or_else(|| panic!("{text} isn't on the screen"));
        found.iter().all(|cell| cell.modifier.contains(Modifier::DIM))
    }

    #[test]
    fn it_starts_with_the_disclaimer_and_the_addresses() {
        let screen = screen(&App::new(&Options::default(), "backups".as_ref()));
        assert!(screen.contains("AT YOUR OWN RISK"));
        assert!(screen.contains("the unit's network until the program is done."), "{screen}");
        assert!(screen.contains("> 172.31.254.1, port 22  (the unit's own hotspot)"));
        assert!(screen.contains("192.168.4.2"));
    }

    #[test]
    fn dangerous_settings_are_dimmed_and_say_why() {
        let mut app = connected(false);
        go_to(&mut app, "DZK");
        let text = screen(&app);
        assert!(text.contains("! Driver Restriction While Driving: Off"), "{text}");
        assert!(text.contains("needs the option --dangerous: a safety restriction while driving"));
        assert!(is_dimmed(&app, "Driver Restriction While Driving: Off"));
        go_to(&mut app, "BZ3");
        assert!(!is_dimmed(&app, "Embedded Web Browser Function: Off"));
        assert!(!screen(&app).contains("! Embedded Web Browser"));

        let mut app = connected(true);
        go_to(&mut app, "DZK");
        assert!(!is_dimmed(&app, "Driver Restriction While Driving: Off"));
        let text = screen(&app);
        assert!(text.contains("! Driver Restriction While Driving"), "{text}");
        assert!(
            text.contains("DANGEROUS: a safety restriction") && text.contains("changes allowed")
        );
    }

    #[test]
    fn a_setting_has_its_name_and_value_first_and_its_code_last() {
        let mut app = connected(false);
        go_to(&mut app, "BZ3");
        assert!(is_dimmed(&app, "BZ3"));
        let lines = listed(&app);
        let browser = lines.iter().find(|line| line.contains("Embedded Web Browser")).unwrap();
        assert!(browser.starts_with("  Embedded Web Browser Function: Off  "), "{lines:#?}");
        assert!(browser.ends_with("  BZ3"), "{lines:#?}");

        // Its code isn't its own, so on the command line it has its resource name.
        let resource = "ERG_OVIP_DMH_BTEL_DG_CPAS_PUSH_POS_000";
        go_to(&mut app, resource);
        let title = app.selected().unwrap().1.title();
        let lines = listed(&app);
        let line = lines.iter().find(|line| line.contains(title)).unwrap();
        assert!(line.starts_with(&format!("! {title}: ")), "{lines:#?}");
        assert!(line.ends_with("  DMH"), "{lines:#?}");
        assert!(lines.iter().all(|line| !line.contains("ERG_")), "{lines:#?}");
        assert!(screen(&app).contains(resource), "it is on the page below");
    }

    #[test]
    fn a_locked_setting_says_why_when_it_is_chosen() {
        let mut app = connected(false);
        go_to(&mut app, "DZK");
        press(&mut app, &[KeyCode::Enter]);
        let text = screen(&app);
        let why = "Driver Restriction While Driving needs the option --dangerous: a safety";
        assert!(text.contains("This setting is locked") && text.contains(why), "{text}");
    }

    #[test]
    fn values_are_a_list_and_the_change_is_shown() {
        let mut app = connected(false);
        go_to(&mut app, "BZ3");
        press(&mut app, &[KeyCode::Enter]);
        let text = screen(&app);
        assert!(text.contains("> Off  (now)"), "{text}");
        press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
        assert!(screen(&app).contains("Off  ->  On"));
        assert!(screen(&app).contains("continue with 1 change(s)"));
    }

    #[test]
    fn the_review_has_changes_disclaimer_backup_and_confirmation_on_one_page() {
        let mut app = connected(false);
        go_to(&mut app, "BZ3");
        press(&mut app, &[KeyCode::Enter, KeyCode::Down, KeyCode::Enter]);
        review(&mut app, &["zone 2114: it was never fully coded"]);
        type_in(&mut app, "ye");
        let text = screen(&app);
        for part in [
            "DANGEROUS: zone 2114: it was never fully coded",
            "BZ3, Embedded Web Browser",
            "Off  ->  On",
            "AT YOUR OWN RISK",
            "a backup goes into",
            "Type yes to go on: ye_",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        app.permissions.no_backup = true;
        assert!(screen(&app).contains("NO BACKUP is kept"));
    }

    #[test]
    fn a_long_review_says_so_and_is_confirmed_only_after_its_end() {
        let mut app = connected(true);
        for (index, setting) in app.coding.as_ref().unwrap().layout.settings.iter().enumerate() {
            if let Some(new) =
                setting.choices().into_iter().find(|new| *new != app.current(setting))
            {
                app.edits.insert(index, new);
            }
        }
        let count = app.edits.len();
        review(&mut app, &[]);
        let text = show(&mut app);
        assert!(text.contains(&format!("{count} setting(s) will be changed")), "{text}");
        assert!(text.contains("more line(s) below"), "{text}");
        type_in(&mut app, "yes");
        press(&mut app, &[KeyCode::Enter]);
        assert!(app.notice.as_ref().unwrap().contains("Scroll to the end"));

        press(&mut app, &[KeyCode::End]);
        press(&mut app, &[KeyCode::Enter]);
        assert!(app.notice.is_some(), "the end isn't on the screen yet");
        let text = show(&mut app);
        assert!(!text.contains("more line(s) below"), "{text}");
        assert!(text.contains(app.changes().last().unwrap().trim()), "{text}");
        assert_eq!(app.press(KeyCode::Enter), Some(Action::Ask(Request::Apply)));
    }

    #[test]
    fn a_review_without_room_for_the_changes_shows_no_end() {
        let mut app = connected(false);
        go_to(&mut app, "BZ3");
        press(&mut app, &[KeyCode::Enter, KeyCode::Down, KeyCode::Enter]);
        review(&mut app, &[]);
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal.draw(|frame| assert_eq!(draw(frame, &app), None)).unwrap();
    }

    #[test]
    fn a_long_result_scrolls() {
        let mut app = connected(false);
        let problem: String = (0..50).map(|line| format!("line {line};\n")).collect();
        app.receive(News::Failed { problem, zones: None });
        let text = show(&mut app);
        assert!(text.contains("line 0;") && !text.contains("line 49;"), "{text}");
        assert!(text.contains("more line(s) below"), "{text}");
        press(&mut app, &[KeyCode::End]);
        let text = show(&mut app);
        assert!(!text.contains("line 0;") && text.contains("line 49;"), "{text}");
    }

    #[test]
    fn progress_and_result_are_shown() {
        let mut app = connected(false);
        app.page = Page::Busy { text: String::new(), percent: None, changing: true };
        app.receive(News::Progress { text: "Backing up".to_owned(), percent: Some(50) });
        let text = screen(&app);
        assert!(text.contains("Backing up ...") && text.contains("50%"), "{text}");
        app.receive(News::Failed { problem: "zone 2114 refused".to_owned(), zones: None });
        assert!(screen(&app).contains("zone 2114 refused"));
    }

    #[test]
    fn a_small_terminal_is_no_problem() {
        let mut app = connected(true);
        go_to(&mut app, "DRK");
        for page in [
            app.page.clone(),
            Page::Values { value: 200 },
            Page::Review { dangers: Vec::new(), scroll: Scroll::default(), typed: String::new() },
            Page::Start { address: 1 },
        ] {
            app.page = page;
            for size in [(1, 1), (20, 5), (80, 24)] {
                let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
                terminal.draw(|frame| _ = draw(frame, &app)).unwrap();
            }
        }
    }
}
