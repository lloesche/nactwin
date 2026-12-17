//! The keyboard, as a terminal sends it: egui's input events translated into the bytes an xterm
//! sends down the line.
//!
//! egui turns some shortcuts into clipboard events before they reach a widget, without saying
//! which keys were pressed: Ctrl+C arrives as [`Event::Copy`] and Ctrl+X as [`Event::Cut`], and
//! on Windows so do Ctrl+Insert and Shift+Delete. As in Windows Terminal, these copy the
//! selection when there is one, and otherwise send the control codes Ctrl+C and Ctrl+X are
//! (Ctrl+C interrupts the guest's program). Ctrl+Shift+C always copies; pasting is
//! [`Event::Paste`] (Ctrl+V, Shift+Insert).
//!
//! Alt is Meta, as in xterm with `metaSendsEscape`: Alt+key sends ESC before the key (readline's
//! word commands), except on macOS, where Option types characters.

use eframe::egui::{Event, Key, Modifiers};

/// What a key press asks the terminal to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send these bytes to the guest.
    Send(Vec<u8>),
    /// Copy the selection to the clipboard.
    Copy,
    /// Copy the selection if there is one, otherwise send these bytes.
    CopyOrSend(Vec<u8>),
    /// Scroll the view by pages: back (positive) or forward (negative).
    ScrollPages(isize),
}

/// Modes the guest's programs set, which change what some keys send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    /// Cursor keys send `ESC O x` instead of `ESC [ x` (DECCKM, e.g. set by full-screen editors).
    pub application_cursor: bool,
    /// Pasted text is wrapped in `ESC [200~` … `ESC [201~`.
    pub bracketed_paste: bool,
}

impl Modes {
    pub fn of(screen: &vt100::Screen) -> Self {
        Self {
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
        }
    }
}

const ESC: u8 = 0x1b;

/// What a frame's input events ask the terminal to do, in order.
pub fn translate(events: &[Event], modes: Modes) -> Vec<Action> {
    // Text comes without modifiers, after the key event that typed it.
    let mut meta = false;
    events
        .iter()
        .filter_map(|event| {
            if let Event::Key { modifiers, .. } = event {
                meta = is_meta(*modifiers);
            }
            translate_event(event, modes, meta)
        })
        .collect()
}

/// Whether Alt acts as Meta. Ctrl+Alt is AltGr on many keyboards: its characters arrive as text.
fn is_meta(modifiers: Modifiers) -> bool {
    modifiers.alt && !modifiers.ctrl && !cfg!(target_os = "macos")
}

fn translate_event(event: &Event, modes: Modes, meta: bool) -> Option<Action> {
    match event {
        // Printable text; egui sends none while Ctrl is held.
        Event::Text(text) => Some(Action::Send(with_meta(meta, text.as_bytes()))),
        Event::Paste(text) => Some(Action::Send(paste(text, modes))),
        Event::Copy => Some(Action::CopyOrSend(vec![control(b'C')])),
        Event::Cut => Some(Action::CopyOrSend(vec![control(b'X')])),
        Event::Key { key, pressed: true, modifiers, .. } => key_press(*key, *modifiers, modes),
        _ => None,
    }
}

/// `bytes`, after ESC when Meta is held.
fn with_meta(meta: bool, bytes: &[u8]) -> Vec<u8> {
    if meta { [&[ESC], bytes].concat() } else { bytes.to_vec() }
}

fn key_press(key: Key, modifiers: Modifiers, modes: Modes) -> Option<Action> {
    let send = |bytes: &[u8]| Some(Action::Send(with_meta(is_meta(modifiers), bytes)));
    let ctrl = modifiers.ctrl && !modifiers.alt;
    if ctrl && modifiers.shift && key == Key::C {
        return Some(Action::Copy);
    }
    if modifiers.shift && !ctrl {
        match key {
            Key::PageUp => return Some(Action::ScrollPages(1)),
            Key::PageDown => return Some(Action::ScrollPages(-1)),
            _ => {}
        }
    }
    if ctrl && let Some(code) = control_code(key) {
        return send(&[code]);
    }
    match key {
        Key::Enter => send(b"\r"),
        Key::Backspace => send(&[0x7f]),
        Key::Tab if modifiers.shift => Some(Action::Send(b"\x1b[Z".to_vec())),
        Key::Tab => send(b"\t"),
        Key::Escape => send(&[ESC]),
        // These carry their modifiers in the sequence.
        _ => special_key(key, modifiers, modes).map(Action::Send),
    }
}

/// The control code Ctrl and `key` make: Ctrl+A … Ctrl+Z, Ctrl+Space, Ctrl+[ \ ] and Ctrl+/
/// (or Ctrl+_, readline's undo).
fn control_code(key: Key) -> Option<u8> {
    match key {
        Key::Space => Some(0),
        Key::OpenBracket => Some(ESC),
        Key::Backslash => Some(0x1c),
        Key::CloseBracket => Some(0x1d),
        Key::Slash | Key::Minus => Some(0x1f),
        _ => match key.name().as_bytes() {
            [letter @ b'A'..=b'Z'] => Some(control(*letter)),
            _ => None,
        },
    }
}

const fn control(letter: u8) -> u8 {
    letter & 0x1f
}

/// Cursor, editing and function keys, xterm style. With modifiers they carry xterm's modifier
/// parameter (`ESC [1;5D` is Ctrl+Left).
fn special_key(key: Key, modifiers: Modifiers, modes: Modes) -> Option<Vec<u8>> {
    // Keys sent as `ESC [ x` (or `ESC O x` in application cursor mode).
    let letter = match key {
        Key::ArrowUp => Some(b'A'),
        Key::ArrowDown => Some(b'B'),
        Key::ArrowRight => Some(b'C'),
        Key::ArrowLeft => Some(b'D'),
        Key::Home => Some(b'H'),
        Key::End => Some(b'F'),
        Key::F1 => Some(b'P'),
        Key::F2 => Some(b'Q'),
        Key::F3 => Some(b'R'),
        Key::F4 => Some(b'S'),
        _ => None,
    };
    // Keys sent as `ESC [ n ~`.
    let number = match key {
        Key::Insert => Some(2),
        Key::Delete => Some(3),
        Key::PageUp => Some(5),
        Key::PageDown => Some(6),
        Key::F5 => Some(15),
        Key::F6 => Some(17),
        Key::F7 => Some(18),
        Key::F8 => Some(19),
        Key::F9 => Some(20),
        Key::F10 => Some(21),
        Key::F11 => Some(23),
        Key::F12 => Some(24),
        _ => None,
    };
    let modifier =
        1 + u8::from(modifiers.shift) + 2 * u8::from(modifiers.alt) + 4 * u8::from(modifiers.ctrl);
    let function_key = matches!(key, Key::F1 | Key::F2 | Key::F3 | Key::F4);
    match (letter, number) {
        (Some(letter), _) if modifier > 1 => {
            Some(format!("\x1b[1;{modifier}{}", char::from(letter)).into_bytes())
        }
        (Some(letter), _) if modes.application_cursor || function_key => {
            Some(vec![ESC, b'O', letter])
        }
        (Some(letter), _) => Some(vec![ESC, b'[', letter]),
        (None, Some(number)) if modifier > 1 => {
            Some(format!("\x1b[{number};{modifier}~").into_bytes())
        }
        (None, Some(number)) => Some(format!("\x1b[{number}~").into_bytes()),
        (None, None) => None,
    }
}

/// Pasted text as typed: line breaks as Enter. Bracketed, the text loses its ESC characters:
/// one could end the bracket early and have the rest taken as typed commands.
fn paste(text: &str, modes: Modes) -> Vec<u8> {
    let typed = text.replace("\r\n", "\r").replace('\n', "\r");
    if modes.bracketed_paste {
        let typed = typed.replace(char::from(ESC), "");
        format!("\x1b[200~{typed}\x1b[201~").into_bytes()
    } else {
        typed.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// What one event asks for.
    fn action(event: Event, modes: Modes) -> Option<Action> {
        let mut actions = translate(&[event], modes);
        assert!(actions.len() <= 1);
        actions.pop()
    }

    fn sends(event: Event) -> Vec<u8> {
        sends_in(event, Modes::default())
    }

    fn sends_in(event: Event, modes: Modes) -> Vec<u8> {
        match action(event.clone(), modes) {
            Some(Action::Send(bytes)) => bytes,
            other => panic!("{event:?}: {other:?}"),
        }
    }

    const NONE: Modifiers = Modifiers::NONE;
    const CTRL: Modifiers = Modifiers::CTRL;
    const ALT: Modifiers = Modifiers::ALT;

    #[test]
    fn text_and_editing_keys() {
        assert_eq!(sends(Event::Text("ls -l ä".into())), "ls -l ä".as_bytes());
        assert_eq!(sends(press(Key::Enter, NONE)), b"\r");
        assert_eq!(sends(press(Key::Backspace, NONE)), [0x7f]);
        assert_eq!(sends(press(Key::Tab, NONE)), b"\t");
        assert_eq!(sends(press(Key::Tab, Modifiers::SHIFT)), b"\x1b[Z");
        assert_eq!(sends(press(Key::Escape, NONE)), [0x1b]);
        assert_eq!(sends(press(Key::Delete, NONE)), b"\x1b[3~");
        assert_eq!(sends(press(Key::PageUp, NONE)), b"\x1b[5~");
        assert_eq!(sends(press(Key::F5, NONE)), b"\x1b[15~");
        assert_eq!(sends(press(Key::F1, NONE)), b"\x1bOP");
    }

    #[test]
    fn letters_typed_come_as_text_not_as_keys() {
        assert_eq!(action(press(Key::A, NONE), Modes::default()), None);
        assert_eq!(action(press(Key::Space, NONE), Modes::default()), None);
        let release = Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: NONE,
        };
        assert_eq!(action(release, Modes::default()), None);
    }

    #[test]
    fn control_codes() {
        assert_eq!(sends(press(Key::D, CTRL)), [0x04]);
        assert_eq!(sends(press(Key::Z, CTRL)), [0x1a]);
        assert_eq!(sends(press(Key::Space, CTRL)), [0x00]);
        assert_eq!(sends(press(Key::OpenBracket, CTRL)), [0x1b]);
        assert_eq!(sends(press(Key::Slash, CTRL)), [0x1f]);
        assert_eq!(sends(press(Key::Minus, CTRL | Modifiers::SHIFT)), [0x1f], "Ctrl+_");
        // AltGr (Ctrl+Alt) characters come as text; the key itself sends nothing.
        assert_eq!(action(press(Key::Q, CTRL | ALT), Modes::default()), None);
    }

    #[test]
    fn clipboard_shortcuts_copy_a_selection_or_are_control_codes() {
        // Ctrl+C (or Ctrl+Insert on Windows) and Ctrl+X (or Shift+Delete).
        let copy = action(Event::Copy, Modes::default());
        assert_eq!(copy, Some(Action::CopyOrSend(vec![0x03])), "Ctrl+C interrupts");
        assert_eq!(action(Event::Cut, Modes::default()), Some(Action::CopyOrSend(vec![0x18])));
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn alt_is_meta() {
        // Alt+B (readline's backward-word): the key event, then its text.
        let actions = translate(&[press(Key::B, ALT), Event::Text("b".into())], Modes::default());
        assert_eq!(actions, [Action::Send(b"\x1bb".to_vec())]);
        assert_eq!(sends(press(Key::Backspace, ALT)), b"\x1b\x7f");
        // Text typed afterwards without Alt is plain again.
        let actions = translate(
            &[press(Key::B, ALT), press(Key::C, NONE), Event::Text("c".into())],
            Modes::default(),
        );
        assert_eq!(actions, [Action::Send(b"c".to_vec())]);
        // AltGr characters are no Meta.
        let altgr =
            translate(&[press(Key::Q, CTRL | ALT), Event::Text("@".into())], Modes::default());
        assert_eq!(altgr, [Action::Send(b"@".to_vec())]);
    }

    #[test]
    fn cursor_keys_follow_the_mode_and_carry_modifiers() {
        assert_eq!(sends(press(Key::ArrowUp, NONE)), b"\x1b[A");
        assert_eq!(sends(press(Key::Home, NONE)), b"\x1b[H");
        let application = Modes { application_cursor: true, ..Modes::default() };
        assert_eq!(sends_in(press(Key::ArrowUp, NONE), application), b"\x1bOA");
        assert_eq!(sends(press(Key::ArrowLeft, CTRL)), b"\x1b[1;5D");
        assert_eq!(sends(press(Key::Delete, ALT)), b"\x1b[3;3~");
    }

    #[test]
    fn terminal_shortcuts() {
        let ctrl_shift = CTRL | Modifiers::SHIFT;
        assert_eq!(action(press(Key::C, ctrl_shift), Modes::default()), Some(Action::Copy));
        let page_up = action(press(Key::PageUp, Modifiers::SHIFT), Modes::default());
        assert_eq!(page_up, Some(Action::ScrollPages(1)));
    }

    #[test]
    fn pasting_types_line_breaks_as_enter() {
        assert_eq!(sends(Event::Paste("a\nb\r\nc".into())), b"a\rb\rc");
        let bracketed = Modes { bracketed_paste: true, ..Modes::default() };
        assert_eq!(sends_in(Event::Paste("x\n".into()), bracketed), b"\x1b[200~x\r\x1b[201~");
        // Pasted text can't end the bracket itself.
        let sneaky = sends_in(Event::Paste("a\x1b[201~rm -rf /".into()), bracketed);
        assert_eq!(sneaky, b"\x1b[200~a[201~rm -rf /\x1b[201~");
    }
}
