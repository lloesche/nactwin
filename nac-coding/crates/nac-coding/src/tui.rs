//! The text interface.
//!
//! [`app`] has its state and what each key does, [`view`] draws it. The unit is worked with in a
//! thread of its own ([`worker`]), so the screen stays alive meanwhile.

mod app;
mod view;
mod worker;

use std::io::{self, IsTerminal, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::cli::Options;
use crate::message::{Message, Result};
use crate::text;
use app::{Action, App, Page};
use worker::{News, Request};

/// How long a key is waited for before the worker's news are looked at.
const PAUSE: Duration = Duration::from_millis(50);

pub fn run(options: &Options, backups: &Path) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(Message::new("choosing from lists takes a terminal; see --help for commands"));
    }
    let (requests, from_app) = mpsc::channel();
    let (to_app, news) = mpsc::channel();
    let permissions = options.permissions;
    let folder = backups.to_owned();
    thread::spawn(move || worker::run(&from_app, &to_app, permissions, &folder));

    let mut app = App::new(options, backups);
    let mut terminal = ratatui::try_init()?;
    // Even if this program has a fault: the unit's work isn't to be cut off for it.
    let ended = panic::catch_unwind(AssertUnwindSafe(|| {
        interact(&mut terminal, &mut app, &requests, &news)
    }));
    ratatui::restore();
    // Where the interface was may be why it ended.
    finish(&mut app, &news, &mut io::stderr());
    ended.unwrap_or_else(|fault| panic::resume_unwind(fault))
}

/// Shows `app` and passes keys, requests and news on until the user quits or something fails.
fn interact(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    requests: &Sender<Request>,
    news: &Receiver<News>,
) -> Result<()> {
    loop {
        let mut end = None;
        terminal.draw(|frame| end = view::draw(frame, app))?;
        app.shown(end);
        match news.try_recv() {
            Ok(news) => {
                app.receive(news);
                continue;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                return Err(Message::new("the connection's thread ended unexpectedly"));
            }
        }
        let action = match next_key()? {
            Some(key) if is_interrupt(&key) => app.leave(),
            Some(key) => app.press(key.code),
            None => None,
        };
        match action {
            Some(Action::Quit) => return Ok(()),
            Some(Action::Ask(request)) => {
                // It fails only without the worker, which is noticed above.
                let _ = requests.send(request);
            }
            None => {}
        }
    }
}

/// Waits for the end of a change that is still being made, and writes what came of it. An output
/// that doesn't work is no reason not to wait.
fn finish(app: &mut App, news: &Receiver<News>, output: &mut dyn Write) {
    if !app.is_changing() {
        return;
    }
    let _ = writeln!(output, "The unit is still being changed. Please wait for the result.");
    while app.is_changing() {
        let Ok(news) = news.recv() else {
            let _ = writeln!(output, "{}", text::RESULT_UNKNOWN);
            return;
        };
        app.receive(news);
    }
    if let Page::Result { title, text, .. } = &app.page {
        let _ = writeln!(output, "{title}\n{text}");
    }
}

/// The next key that is pressed, if one is in time.
fn next_key() -> io::Result<Option<KeyEvent>> {
    if !event::poll(PAUSE)? {
        return Ok(None);
    }
    Ok(match event::read()? {
        Event::Key(key) if key.kind != KeyEventKind::Release => Some(key),
        _ => None,
    })
}

/// Whether it is Ctrl+C.
fn is_interrupt(key: &KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

#[cfg(test)]
mod tests {
    use super::app::tests::connected;
    use super::*;
    use crate::session::Changed;

    /// Ends the text interface with a change being made or not, and `news` to come; returns what is
    /// written.
    fn finish_with(changing: bool, news: Vec<News>) -> String {
        let mut app = connected(false);
        app.page = Page::Busy { text: String::new(), percent: None, changing };
        let (to_app, from_worker) = mpsc::channel();
        let worker = thread::spawn(move || {
            for news in news {
                thread::sleep(Duration::from_millis(20));
                to_app.send(news).unwrap();
            }
        });
        let mut output = Vec::new();
        finish(&mut app, &from_worker, &mut output);
        worker.join().unwrap();
        String::from_utf8(output).unwrap()
    }

    fn progress() -> News {
        News::Progress { text: "Changing".to_owned(), percent: None }
    }

    #[test]
    fn only_ctrl_c_is_an_interrupt() {
        let key = |code, modifiers| KeyEvent::new(KeyCode::Char(code), modifiers);
        assert!(is_interrupt(&key('c', KeyModifiers::CONTROL)));
        assert!(!is_interrupt(&key('c', KeyModifiers::NONE)));
        assert!(!is_interrupt(&key('q', KeyModifiers::CONTROL)));
    }

    #[test]
    fn a_change_is_waited_for_and_its_result_is_written() {
        let zones = crate::testing::zones();
        let changed = Changed { folder: "backups/1".into(), log_problem: None };
        let changed = News::Changed { zones, changed };
        let output = finish_with(true, vec![progress(), changed]);
        assert!(output.contains("Done\nThe log is in backups/1."), "{output}");

        let failed = News::Failed { problem: "zone 2114 refused".to_owned(), zones: None };
        let output = finish_with(true, vec![progress(), failed]);
        assert!(output.contains("That didn't work\nzone 2114 refused"), "{output}");
    }

    #[test]
    fn a_change_without_a_result_is_said() {
        assert!(finish_with(true, vec![progress()]).contains(text::RESULT_UNKNOWN));
    }

    #[test]
    fn without_a_change_there_is_nothing_to_wait_for() {
        assert_eq!(finish_with(false, Vec::new()), "");
    }
}
