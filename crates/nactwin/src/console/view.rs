//! The terminal, drawn: the character grid in a monospace font, filling the space it is given,
//! with the keyboard going to the guest once clicked (until a press elsewhere), mouse-wheel
//! scrollback and selection for copying.

use eframe::egui::{
    self, Align2, Color32, EventFilter, FontId, Id, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, Ui, Vec2, vec2,
};

use super::keys::{self, Action, Modes};
use super::link::SerialLink;
use super::palette::{self, Style};
use super::terminal::{GridSize, Point, Selection, Terminal};
use crate::net::Status;

/// The status line's height and font size, relative to the terminal's font size.
const STATUS_HEIGHT: f32 = 1.6;
const STATUS_FONT: f32 = 0.85;
const SELECTION: Color32 = Color32::from_rgba_premultiplied(40, 80, 140, 110);
const CURSOR: Color32 = Color32::from_rgb(220, 220, 220);
/// The frame round the terminal while it has the keyboard.
const FOCUS_FRAME: Color32 = Color32::from_rgb(64, 130, 190);

/// The view's state between frames.
#[derive(Default)]
pub struct ConsoleView {
    selection: Option<Selection>,
    /// Whether the guest showed its alternate screen (full-screen programs) last frame.
    alternate_screen: bool,
    /// Mouse-wheel scrolling not yet worth a whole line.
    scroll_remainder: f32,
}

impl ConsoleView {
    /// Draws the terminal into `area` with its text at `font_size` points, and takes in its
    /// input: a click gives it the keyboard, a press anywhere else takes it away.
    pub fn show(&mut self, ui: &mut Ui, area: Rect, link: &SerialLink, font_size: f32) {
        // Whole half points, so the font's glyphs are rendered for a few sizes only.
        let font = FontId::monospace((font_size * 2.0).round().max(8.0) / 2.0);
        let status_height = font.size * STATUS_HEIGHT;
        let (screen_rect, status_rect) = area.split_top_bottom_at_y(area.max.y - status_height);
        let cell = cell_size(ui.ctx(), &font);
        let size = GridSize::new(
            (screen_rect.height() / cell.y).floor() as u16,
            (screen_rect.width() / cell.x).floor() as u16,
        );

        let id = Id::unique("serial-console-screen");
        let response = ui.interact(screen_rect, id, Sense::click_and_drag());
        let pressed_elsewhere = ui.input(|i| {
            i.pointer.primary_pressed()
                && i.pointer.interact_pos().is_some_and(|p| !area.contains(p))
        });
        if response.clicked() || response.drag_started() {
            response.request_focus();
        } else if pressed_elsewhere {
            response.surrender_focus();
        }
        let filter =
            EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
        ui.memory_mut(|m| m.set_focus_lock_filter(id, filter));
        let has_focus = response.has_focus();

        let mut terminal = link.terminal();
        terminal.resize(size);
        // The alternate screen has no scrollback, so line numbers there don't name the text a
        // selection was made on.
        let alternate_screen = terminal.screen().alternate_screen();
        if alternate_screen != self.alternate_screen {
            self.alternate_screen = alternate_screen;
            self.selection = None;
        }
        let grid = Grid { origin: screen_rect.min, cell, size, font: font.clone() };
        if has_focus {
            self.keyboard(ui, link, &mut terminal, size);
        }
        self.mouse(ui, &response, &grid, &mut terminal);
        if has_focus {
            response.on_hover_cursor(egui::CursorIcon::Text);
        }

        let painter = ui.painter_at(area);
        painter.rect_filled(area, 0.0, palette::BACKGROUND);
        draw_screen(&painter, &grid, &terminal, self.selection.as_ref(), has_focus);
        let status = status_text(link, &terminal);
        drop(terminal);
        painter.rect_filled(status_rect, 0.0, Color32::from_rgb(22, 23, 27));
        painter.text(
            status_rect.left_center() + vec2(font.size * 0.6, 0.0),
            Align2::LEFT_CENTER,
            status,
            FontId::proportional(font.size * STATUS_FONT),
            Color32::from_gray(150),
        );
        if has_focus {
            let frame = Stroke::new((font.size / 8.0).max(1.0), FOCUS_FRAME);
            painter.rect_stroke(area, 0.0, frame, StrokeKind::Inside);
        }
    }

    fn keyboard(&mut self, ui: &Ui, link: &SerialLink, terminal: &mut Terminal, size: GridSize) {
        let modes = Modes::of(terminal.screen());
        let events = ui.input(|i| i.events.clone());
        for action in keys::translate(&events, modes) {
            let selection = self.selection.filter(|s| !s.is_empty());
            match action {
                Action::Send(bytes) => {
                    terminal.scroll_to_bottom();
                    link.send(&bytes);
                }
                Action::Copy => {
                    if let Some(selection) = selection {
                        ui.ctx().copy_text(terminal.text(&selection));
                    }
                }
                // As in Windows Terminal, the selection goes once copied, so that the same keys
                // then reach the guest.
                Action::CopyOrSend(_) if let Some(selection) = selection => {
                    ui.ctx().copy_text(terminal.text(&selection));
                    self.selection = None;
                }
                Action::CopyOrSend(bytes) => {
                    terminal.scroll_to_bottom();
                    link.send(&bytes);
                }
                Action::ScrollPages(pages) => {
                    let page = size.rows.saturating_sub(1).max(1);
                    terminal.scroll(pages * page as isize);
                }
            }
        }
    }

    /// Selection by a press and drag that start on the screen, scrollback by the mouse wheel
    /// over it.
    fn mouse(&mut self, ui: &Ui, response: &Response, grid: &Grid, terminal: &mut Terminal) {
        let (pressed, wheel) =
            ui.input(|i| (i.pointer.primary_pressed(), i.smooth_scroll_delta().y));
        let held_here =
            response.interact_pointer_pos().filter(|_| response.is_pointer_button_down_on());
        if let Some(pointer) = held_here {
            let at = grid.point(terminal, pointer);
            match &mut self.selection {
                Some(selection) if !pressed => selection.head = at,
                _ => self.selection = Some(Selection { anchor: at, head: at }),
            }
        }
        if response.contains_pointer() && wheel != 0.0 {
            self.scroll_remainder += wheel / grid.cell.y;
            let lines = self.scroll_remainder.trunc();
            self.scroll_remainder -= lines;
            terminal.scroll(lines as isize);
        }
    }
}

/// Where the grid's cells are on the screen, and their font.
struct Grid {
    origin: Pos2,
    cell: Vec2,
    size: GridSize,
    font: FontId,
}

impl Grid {
    fn cell_rect(&self, row: u16, col: u16, width: u16) -> Rect {
        let min = self.origin + vec2(f32::from(col) * self.cell.x, f32::from(row) * self.cell.y);
        Rect::from_min_size(min, vec2(f32::from(width) * self.cell.x, self.cell.y))
    }

    /// The point at `pos`, between columns: the boundary nearest to it.
    fn point(&self, terminal: &Terminal, pos: Pos2) -> Point {
        let offset = pos - self.origin;
        let last_row = self.size.rows.saturating_sub(1);
        let row = (offset.y / self.cell.y).floor().clamp(0.0, f32::from(last_row)) as u16;
        let col = (offset.x / self.cell.x).round().clamp(0.0, f32::from(self.size.cols)) as u16;
        terminal.point(row, col)
    }
}

fn cell_size(ctx: &egui::Context, font: &FontId) -> Vec2 {
    ctx.fonts_mut(|fonts| vec2(fonts.glyph_width(font, 'M'), fonts.row_height(font)))
}

/// Draws the visible rows: backgrounds, text in runs of one style, selection and cursor.
fn draw_screen(
    painter: &egui::Painter,
    grid: &Grid,
    terminal: &Terminal,
    selection: Option<&Selection>,
    focused: bool,
) {
    let font = &grid.font;
    let screen = terminal.screen();
    for row in 0..grid.size.rows {
        let mut run = String::new();
        let mut run_start = 0;
        let mut run_style = None;
        let flush = |run: &mut String, start: u16, style: Option<Style>| {
            if let Some(style) = style.filter(|_| !run.trim_end().is_empty()) {
                let pos = grid.cell_rect(row, start, 1).min;
                painter.text(pos, Align2::LEFT_TOP, run.as_str(), font.clone(), style.foreground);
            }
            run.clear();
        };
        let mut col = 0;
        while col < grid.size.cols {
            let Some(cell) = screen.cell(row, col) else { break };
            let width = if cell.is_wide() { 2 } else { 1 };
            let style = Style::of(cell);
            let rect = grid.cell_rect(row, col, width);
            if let Some(background) = style.background {
                painter.rect_filled(rect, 0.0, background);
            }
            if style.underline {
                let y = rect.bottom() - 1.5;
                painter.hline(rect.x_range(), y, Stroke::new(1.0, style.foreground));
            }
            if selection.is_some_and(|s| s.contains(terminal.point(row, col))) {
                painter.rect_filled(rect, 0.0, SELECTION);
            }
            // A wide character gets a run of its own, so the grid stays aligned after it.
            if Some(style) != run_style || width > 1 {
                flush(&mut run, run_start, run_style);
                run_start = col;
                run_style = Some(style);
            }
            match cell.contents() {
                "" => run.push(' '),
                text => run.push_str(text),
            }
            if width > 1 {
                flush(&mut run, run_start, run_style);
                run_style = None;
            }
            col += width;
        }
        flush(&mut run, run_start, run_style);
    }

    // The cursor, where the live screen is in view.
    let (row, col) = screen.cursor_position();
    let row = usize::from(row) + terminal.scrollback();
    if screen.hide_cursor() || row >= usize::from(grid.size.rows) {
        return;
    }
    let rect = grid.cell_rect(row as u16, col.min(grid.size.cols - 1), 1);
    if focused {
        painter.rect_filled(rect, 0.0, CURSOR);
        if let Some(cell) = screen.cell(row as u16, col).filter(|c| c.has_contents()) {
            painter.text(
                rect.min,
                Align2::LEFT_TOP,
                cell.contents(),
                font.clone(),
                palette::BACKGROUND,
            );
        }
    } else {
        painter.rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0, CURSOR), StrokeKind::Inside);
    }
}

fn status_text(link: &SerialLink, terminal: &Terminal) -> String {
    let size = terminal.size();
    let connection = match link.status() {
        Status::Connected => format!("connected to {}", link.addr()),
        Status::Connecting { attempt, .. } => {
            format!("connecting to {} (attempt {attempt})", link.addr())
        }
        Status::Closed => "disconnected: the machine is off".to_owned(),
    };
    let mut text = format!(
        "{connection}  ·  {}×{} (the guest isn't told: stty rows {} cols {})  ·  \
         Ctrl+Shift+C copies, Ctrl+V pastes",
        size.cols, size.rows, size.rows, size.cols
    );
    if terminal.scrollback() > 0 {
        text.push_str(&format!("  ·  {} lines back", terminal.scrollback()));
    }
    text
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use eframe::egui::{Event, Modifiers, PointerButton, RawInput, pos2};

    use super::*;

    #[test]
    fn a_selection_is_made_on_the_screen_and_kept_by_drags_elsewhere() {
        let guest = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = SerialLink::spawn(guest.local_addr().unwrap(), None, || {});
        let ctx = egui::Context::default();
        let mut view = ConsoleView::default();
        let window = Rect::from_min_max(Pos2::ZERO, pos2(1600.0, 900.0));
        let console = Rect::from_min_max(Pos2::ZERO, pos2(800.0, 400.0));
        let mut frame = |events: Vec<Event>| {
            let raw = RawInput { screen_rect: Some(window), events, ..Default::default() };
            let mut output = ctx.run_ui(raw, |ui| view.show(ui, console, &link, 14.0));
            output.textures_delta.clear();
            view.selection
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let mut drag = |from, to| {
            frame(vec![Event::PointerMoved(from)]);
            frame(vec![button(from, true)]);
            frame(vec![Event::PointerMoved(to)]);
            frame(vec![button(to, false)])
        };

        let selection = drag(pos2(50.0, 20.0), pos2(300.0, 60.0)).expect("a selection");
        assert_ne!(selection.anchor, selection.head);
        let after = drag(pos2(1000.0, 500.0), pos2(1200.0, 700.0));
        assert_eq!(after, Some(selection), "a drag elsewhere leaves it");
        let new = drag(pos2(100.0, 100.0), pos2(120.0, 100.0)).unwrap();
        assert_ne!(new, selection, "a drag on the screen makes a new one");
    }
}
