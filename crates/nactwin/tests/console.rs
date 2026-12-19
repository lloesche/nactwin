//! The serial console end to end, without a window: a fake emulator serves a boot's console
//! output, the terminal shows it, and typing on the cockpit's laptop reaches the guest.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};
use nactwin::bsi::Bsi;
use nactwin::console::{GridSize, SerialLink, Terminal};
use nactwin::dashboard::{Dashboard, Displays, Fit, UpperDisplay};
use nactwin::events;

/// What a console prints while the unit boots, in the shape of the real thing: kernel lines,
/// coloured service status, a clear screen and the shell's prompt.
const BOOT: &[u8] = b"[    0.000000] Booting Linux on physical CPU 0x0\r\n\
[    0.000000] Linux version 6.6.0 (builder) #1 SMP\r\n\
[    1.234567] Run /init as init process\r\n\
nac-init: prepared in 2.5s, starting /usr/bin/early-init\r\n\
[  \x1b[32mOK\x1b[0m  ] Started Serial Getty on ttymxc0.\r\n\
\x1b[H\x1b[J\
root@nac:~# ";

#[test]
fn a_boot_stream_draws_the_prompt_with_history_above() {
    let mut terminal = Terminal::new(GridSize::new(3, 60));
    // In pieces, as it arrives from the line, split inside escape sequences.
    for piece in BOOT.chunks(7) {
        terminal.feed(piece);
    }
    let screen = terminal.screen();
    assert_eq!(screen.contents().trim_end(), "root@nac:~#");
    assert_eq!(screen.cursor_position(), (0, 12));
    assert!(terminal.screen().scrollback_len() >= 3, "the boot log is in the scrollback");
    terminal.scroll(10);
    assert!(terminal.screen().contents().contains("Booting Linux"));
}

#[test]
fn typing_on_the_laptop_reaches_the_guest() {
    let emulator = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = emulator.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let link = SerialLink::spawn(addr, Some(TcpStream::connect(addr).unwrap()), move || {
        let _ = tx.send(());
    });
    let (mut guest, _) = emulator.accept().unwrap();
    guest.write_all(BOOT).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !link.terminal().screen().contents().contains("root@nac:~#") {
        assert!(Instant::now() < deadline, "the boot output didn't arrive");
        let _ = rx.recv_timeout(Duration::from_millis(50));
    }

    // The console is on the laptop in the cockpit, which takes the keyboard once clicked.
    let ctx = egui::Context::default();
    let mut dashboard = Dashboard::new(&ctx, true);
    let (input, _) = events::channel();
    let vehicle = Bsi::default();
    let displays = Displays { touchscreen: None, cluster_map: None };
    let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(1600.0, 900.0));
    let mut frame = |events: Vec<Event>| {
        let raw = RawInput { screen_rect: Some(screen), events, ..Default::default() };
        let mut output = ctx.run_ui(raw, |ui| {
            dashboard.show(
                ui,
                screen,
                &displays,
                vehicle.can(),
                None,
                UpperDisplay::PreStart,
                &input,
                Some(&link),
                Instant::now(),
            )
        });
        // Nothing renders here, so the frame's texture uploads are dropped on purpose.
        output.textures_delta.clear();
    };
    frame(vec![]);
    frame(vec![]);
    let size = link.terminal().size();
    assert!(size.cols > 70 && size.rows > 20, "the grid fills the laptop's screen: {size:?}");

    // The laptop's screen, from the artwork's scene into the window.
    let at = Fit::cockpit(screen, 1.0).pos(Pos2::new(486.0, 1126.0));
    let click = |pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    frame(vec![Event::PointerMoved(at), click(true)]);
    frame(vec![click(false)]);

    let key = |key| Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    frame(vec![Event::Text("uname".into()), key(Key::Enter), Event::Copy]);
    let mut typed = [0; 7];
    guest.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    guest.read_exact(&mut typed).unwrap();
    assert_eq!(&typed, b"uname\r\x03");
}
