//! The terminal: what the console's byte stream draws, as a grid of cells with scrollback.
//!
//! The stream is parsed by the `vt100` crate (an xterm-compatible subset). This adds what a
//! terminal window needs on top: a view that stays put while scrolled back and output arrives,
//! and selections that stay on their text as it scrolls.

use std::num::NonZeroU16;

/// Lines kept above the screen.
pub const SCROLLBACK_LINES: usize = 10_000;

/// The size of the character grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    pub rows: u16,
    pub cols: u16,
}

impl GridSize {
    /// The size before a window gives it another: as wide as the kernel's longest lines.
    pub const DEFAULT: Self = Self { rows: 36, cols: 120 };

    /// At least one row and one column.
    pub fn new(rows: u16, cols: u16) -> Self {
        Self { rows: rows.max(1), cols: cols.max(1) }
    }
}

/// A place in the terminal's output: `line` counts every line since the start, scrollback and
/// screen alike, so a point keeps naming the same text while the output scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub line: u64,
    pub col: u16,
}

/// The text between two points, as dragged with the mouse (in either direction).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Point,
    pub head: Point,
}

impl Selection {
    /// The start (inclusive) and end (exclusive) in reading order.
    pub fn ordered(&self) -> (Point, Point) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    pub fn contains(&self, point: Point) -> bool {
        let (start, end) = self.ordered();
        start <= point && point < end
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// Counts the lines that fall off the top of the scrollback.
#[derive(Default)]
struct Discarded(u64);

impl vt100::Callbacks for Discarded {
    fn on_scroll(&mut self, _: vt100::capture::RowContents<'_>, alternate_screen: bool) {
        if !alternate_screen {
            self.0 += 1;
        }
    }
}

pub struct Terminal {
    parser: vt100::Parser<Discarded>,
}

impl Default for Terminal {
    fn default() -> Self {
        Self::new(GridSize::DEFAULT)
    }
}

impl Terminal {
    pub fn new(size: GridSize) -> Self {
        let (rows, cols) = dimensions(size);
        Self {
            parser: vt100::Parser::new_with_callbacks(rows, cols, SCROLLBACK_LINES, Discarded(0)),
        }
    }

    /// Takes in output from the guest. A view scrolled back stays on the lines it shows.
    pub fn feed(&mut self, bytes: &[u8]) {
        let offset = self.scrollback();
        let before = self.first_line_on_screen();
        self.parser.process(bytes);
        if offset > 0 {
            let scrolled = self.first_line_on_screen().saturating_sub(before);
            self.set_scrollback(
                offset.saturating_add(usize::try_from(scrolled).unwrap_or(usize::MAX)),
            );
        }
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn size(&self) -> GridSize {
        let (rows, cols) = self.screen().size();
        GridSize { rows: rows.get(), cols: cols.get() }
    }

    /// Changes the grid size; lines are cut or padded, not re-wrapped.
    pub fn resize(&mut self, size: GridSize) {
        if size != self.size() {
            let (rows, cols) = dimensions(size);
            self.parser.set_size(rows, cols);
        }
    }

    /// How many lines the view is scrolled back from the live screen.
    pub fn scrollback(&self) -> usize {
        self.screen().scrollback()
    }

    /// Scrolls the view back (positive) or forward (negative) by `lines`, within the scrollback.
    pub fn scroll(&mut self, lines: isize) {
        let offset = self.scrollback().saturating_add_signed(lines);
        self.set_scrollback(offset);
    }

    /// Back to the live screen.
    pub fn scroll_to_bottom(&mut self) {
        self.set_scrollback(0);
    }

    fn set_scrollback(&mut self, offset: usize) {
        self.parser.screen_mut().set_scrollback(offset);
    }

    /// The line number of the live screen's first row.
    fn first_line_on_screen(&self) -> u64 {
        self.parser.callbacks().0 + self.screen().scrollback_len() as u64
    }

    /// The point a row and column of the view stand for.
    pub fn point(&self, row: u16, col: u16) -> Point {
        let top = self.first_line_on_screen() - self.scrollback() as u64;
        Point { line: top + u64::from(row), col }
    }

    /// The selected text, lines ending in newlines unless they wrap into the next one.
    pub fn text(&mut self, selection: &Selection) -> String {
        let (start, end) = selection.ordered();
        let offset = self.scrollback();
        let oldest = self.parser.callbacks().0;
        let last = self.first_line_on_screen() + u64::from(self.size().rows) - 1;
        let mut text = String::new();
        for line in start.line.max(oldest)..=end.line.min(last) {
            // Bring the line into view to read it.
            let lines_above_screen = self.first_line_on_screen().saturating_sub(line);
            self.set_scrollback(lines_above_screen as usize);
            let row = u16::try_from(line - self.point(0, 0).line).unwrap_or(0);
            let screen = self.screen();
            let cols = screen.size().1.get();
            let from = if line == start.line { start.col.min(cols) } else { 0 };
            let to = if line == end.line { end.col.min(cols) } else { cols };
            let contents = screen.rows(from, to.saturating_sub(from)).nth(usize::from(row));
            let contents = contents.unwrap_or_default();
            // Blank cells at the end of a line are no text; within a selection they are.
            text.push_str(if to == cols { contents.trim_end() } else { &contents });
            if line != end.line && !screen.row_wrapped(row) {
                text.push('\n');
            }
        }
        self.set_scrollback(offset);
        text
    }
}

fn dimensions(size: GridSize) -> (NonZeroU16, NonZeroU16) {
    let size = GridSize::new(size.rows, size.cols);
    (NonZeroU16::new(size.rows).expect("rows"), NonZeroU16::new(size.cols).expect("cols"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(rows: u16, cols: u16) -> Terminal {
        Terminal::new(GridSize::new(rows, cols))
    }

    fn row(terminal: &Terminal, row: u16) -> String {
        terminal.screen().rows(0, terminal.size().cols).nth(usize::from(row)).unwrap()
    }

    fn lines(count: usize) -> Vec<u8> {
        (0..count).map(|n| format!("line {n}\r\n")).collect::<String>().into_bytes()
    }

    #[test]
    fn draws_text_and_colours() {
        let mut t = terminal(4, 20);
        t.feed(b"plain \x1b[1;31mred\x1b[0m\r\nnext");
        assert_eq!(row(&t, 0), "plain red");
        assert_eq!(row(&t, 1), "next");
        let cell = t.screen().cell(0, 6).unwrap();
        assert_eq!((cell.fgcolor(), cell.bold()), (vt100::Color::Idx(1), true));
        assert_eq!(t.screen().cursor_position(), (1, 4));
    }

    #[test]
    fn a_view_scrolled_back_stays_on_its_lines() {
        let mut t = terminal(3, 20);
        t.feed(&lines(10));
        t.scroll(2);
        assert_eq!(row(&t, 0), "line 6");
        t.feed(&lines(2));
        assert_eq!(row(&t, 0), "line 6", "still showing the same lines");
        t.scroll_to_bottom();
        assert_eq!(row(&t, 0), "line 0", "the second batch");
        t.scroll(-5);
        assert_eq!(t.scrollback(), 0);
        t.scroll(1_000_000);
        assert_eq!(row(&t, 0), "line 0");
    }

    #[test]
    fn selections_follow_their_text_and_copy_across_lines() {
        let mut t = terminal(3, 20);
        t.feed(&lines(5)); // screen: line 3, line 4, ""
        let selection = Selection { anchor: t.point(1, 5), head: t.point(0, 2) };
        assert_eq!(t.text(&selection), "ne 3\nline ");
        t.feed(&lines(2)); // scrolled by two
        assert_eq!(t.point(0, 0).line, selection.anchor.line + 1);
        assert_eq!(t.text(&selection), "ne 3\nline ", "the same text, now in the scrollback");
        assert_eq!(t.scrollback(), 0, "copying doesn't move the view");
        assert!(selection.contains(Point { line: selection.head.line + 1, col: 0 }));
        assert!(!selection.contains(selection.anchor));
    }

    #[test]
    fn wrapped_lines_copy_as_one() {
        let mut t = terminal(3, 5);
        t.feed(b"abcdefgh\r\nxy");
        let all = Selection { anchor: t.point(0, 0), head: t.point(2, 5) };
        assert_eq!(t.text(&all), "abcdefgh\nxy");
    }

    #[test]
    fn resizes_but_never_to_nothing() {
        let mut t = terminal(3, 5);
        t.resize(GridSize { rows: 0, cols: 0 });
        assert_eq!(t.size(), GridSize { rows: 1, cols: 1 });
        t.resize(GridSize::DEFAULT);
        assert_eq!(t.size(), GridSize::DEFAULT);
    }
}
