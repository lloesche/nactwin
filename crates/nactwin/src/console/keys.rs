//! The keyboard, as a terminal sends it: egui's input events translated into the bytes an xterm
//! sends down the line.
//!
//! egui turns some shortcuts into clipboard events before they reach a widget: Ctrl+C arrives as
//! [`Event::Copy`] and Ctrl+X as [`Event::Cut`], which a terminal sends as the control codes
//! they are (Ctrl+C interrupts the guest's program). Copying is Ctrl+Shift+C instead; pasting is
//! [`Event::Paste`] (Ctrl+V, Shift+Insert).

use eframe::egui::{Event, Key, Modifiers};

/// What a key press asks the terminal to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send these bytes to the guest.
    Send(Vec<u8>),
    /// Copy the selection to the clipboard.
    Copy,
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

/// What `event` asks the terminal to do, if anything.
pub fn translate(event: &Event, modes: Modes) -> Option<Action> {
    let send = |bytes: &[u8]| Some(Action::Send(bytes.to_vec()));
    match event {
        // Printable text; egui sends none while Ctrl is held.
        Event::Text(text) => send(text.as_bytes()),
        Event::Paste(text) => Some(Action::Send(paste(text, modes))),
        Event::Copy => send(&[control(b'C')]),
        Event::Cut => send(&[control(b'X')]),
        Event::Key { key, pressed: true, modifiers, .. } => key_press(*key, *modifiers, modes),
        _ => None,
    }
}

fn key_press(key: Key, modifiers: Modifiers, modes: Modes) -> Option<Action> {
    let send = |bytes: &[u8]| Some(Action::Send(bytes.to_vec()));
    // Ctrl+Alt is AltGr on many keyboards: its characters arrive as text.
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
        Key::Tab if modifiers.shift => send(b"\x1b[Z"),
        Key::Tab => send(b"\t"),
        Key::Escape => send(&[ESC]),
        _ => special_key(key, modifiers, modes).map(Action::Send),
    }
}

/// The control code Ctrl and `key` make: Ctrl+A … Ctrl+Z, Ctrl+Space and Ctrl+[ \ ].
fn control_code(key: Key) -> Option<u8> {
    match key {
        Key::Space => Some(0),
        Key::OpenBracket => Some(ESC),
        Key::Backslash => Some(0x1c),
        Key::CloseBracket => Some(0x1d),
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

/// Pasted text as typed: line breaks as Enter.
fn paste(text: &str, modes: Modes) -> Vec<u8> {
    let typed = text.replace("\r\n", "\r").replace('\n', "\r");
    if modes.bracketed_paste {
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

    fn sends(event: Event) -> Vec<u8> {
        sends_in(event, Modes::default())
    }

    fn sends_in(event: Event, modes: Modes) -> Vec<u8> {
        match translate(&event, modes) {
            Some(Action::Send(bytes)) => bytes,
            other => panic!("{event:?}: {other:?}"),
        }
    }

    const NONE: Modifiers = Modifiers::NONE;
    const CTRL: Modifiers = Modifiers::CTRL;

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
        assert_eq!(translate(&press(Key::A, NONE), Modes::default()), None);
        assert_eq!(translate(&press(Key::Space, NONE), Modes::default()), None);
        let release = Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: NONE,
        };
        assert_eq!(translate(&release, Modes::default()), None);
    }

    #[test]
    fn control_codes() {
        assert_eq!(sends(Event::Copy), [0x03], "Ctrl+C interrupts");
        assert_eq!(sends(Event::Cut), [0x18]);
        assert_eq!(sends(press(Key::D, CTRL)), [0x04]);
        assert_eq!(sends(press(Key::Z, CTRL)), [0x1a]);
        assert_eq!(sends(press(Key::Space, CTRL)), [0x00]);
        assert_eq!(sends(press(Key::OpenBracket, CTRL)), [0x1b]);
        // AltGr (Ctrl+Alt) characters come as text; the key itself sends nothing.
        assert_eq!(translate(&press(Key::Q, CTRL | Modifiers::ALT), Modes::default()), None);
    }

    #[test]
    fn cursor_keys_follow_the_mode_and_carry_modifiers() {
        assert_eq!(sends(press(Key::ArrowUp, NONE)), b"\x1b[A");
        assert_eq!(sends(press(Key::Home, NONE)), b"\x1b[H");
        let application = Modes { application_cursor: true, ..Modes::default() };
        assert_eq!(sends_in(press(Key::ArrowUp, NONE), application), b"\x1bOA");
        assert_eq!(sends(press(Key::ArrowLeft, CTRL)), b"\x1b[1;5D");
        assert_eq!(sends(press(Key::Delete, Modifiers::ALT)), b"\x1b[3;3~");
    }

    #[test]
    fn terminal_shortcuts() {
        let ctrl_shift = CTRL | Modifiers::SHIFT;
        assert_eq!(translate(&press(Key::C, ctrl_shift), Modes::default()), Some(Action::Copy));
        let page_up = translate(&press(Key::PageUp, Modifiers::SHIFT), Modes::default());
        assert_eq!(page_up, Some(Action::ScrollPages(1)));
    }

    #[test]
    fn pasting_types_line_breaks_as_enter() {
        assert_eq!(sends(Event::Paste("a\nb\r\nc".into())), b"a\rb\rc");
        let bracketed = Modes { bracketed_paste: true, ..Modes::default() };
        assert_eq!(sends_in(Event::Paste("x\n".into()), bracketed), b"\x1b[200~x\r\x1b[201~");
    }
}
