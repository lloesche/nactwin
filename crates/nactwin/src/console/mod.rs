//! The serial console: a terminal window on the head unit's debug UART, as if a laptop were
//! plugged into the unit with a serial cable.
//!
//! The emulator serves the guest's console UART (`ttymxc0` on the unit) as a raw TCP stream.
//! - [`SerialLink`] (`link`): the connection, kept up for the machine's whole life, so nothing
//!   printed since the kernel's first line is missed, whether the window is open or not;
//! - [`Terminal`] (`terminal`): the screen the stream draws (`vt100`), with scrollback and
//!   selections;
//! - `keys`, `palette`: the keyboard as an xterm sends it, and the colours it shows;
//! - [`ConsoleWindow`] (`view`): the terminal drawn, in a native window of its own.
//!
//! The terminal takes the size of its window. As on a real serial line, the guest isn't told:
//! programs that need the size learn it from `stty rows <r> cols <c>`.

mod keys;
mod link;
mod palette;
mod terminal;
mod view;

use eframe::egui::{self, ViewportBuilder, ViewportClass, ViewportId};

pub use link::SerialLink;
pub use terminal::{GridSize, Terminal};
use view::ConsoleView;

/// The window's title: the unit's name for the UART.
const TITLE: &str = "nactwin — serial console (ttymxc0)";

/// The console window: open or not, and the view's state.
#[derive(Default)]
pub struct ConsoleWindow {
    open: bool,
    view: ConsoleView,
}

impl ConsoleWindow {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    /// Shows the window while it is open: a native window where the platform has them,
    /// otherwise a window inside the main one. `extra` runs inside it after the terminal, e.g.
    /// to take a screenshot of it.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        link: &SerialLink,
        mut extra: impl FnMut(&egui::Context),
    ) {
        if !self.open {
            return;
        }
        let builder = ViewportBuilder::default()
            .with_title(TITLE)
            .with_app_id("nactwin-console")
            .with_inner_size(ConsoleView::size_for(ctx, GridSize::DEFAULT))
            .with_min_inner_size([320.0, 160.0]);
        let id = ViewportId::from_hash_of("nactwin-serial-console");
        let view = &mut self.view;
        let close = ctx.show_viewport_immediate(id, builder, |ui, class| {
            let own_window = class != ViewportClass::EmbeddedWindow;
            let frame = egui::Frame::new().fill(palette::BACKGROUND);
            egui::CentralPanel::no_frame()
                .frame(frame)
                .show(ui, |ui| view.show(ui, link, own_window));
            extra(ui.ctx());
            own_window && ui.input(|i| i.viewport().close_requested())
        });
        if close {
            self.open = false;
        }
    }
}
