//! Terminal colours: the 16 ANSI colours, xterm's 256-colour palette and direct RGB, and how a
//! cell's attributes (bold, dim, inverse) turn them into the colours it is drawn in.

use eframe::egui::Color32;

/// Default text and background: the laptop screen's dark blue-black.
pub const FOREGROUND: Color32 = Color32::from_rgb(204, 204, 204);
pub const BACKGROUND: Color32 = Color32::from_rgb(9, 14, 21);

/// The 16 ANSI colours: normal, then bright.
const ANSI: [Color32; 16] = [
    Color32::from_rgb(12, 12, 14),
    Color32::from_rgb(205, 49, 49),
    Color32::from_rgb(13, 188, 121),
    Color32::from_rgb(229, 229, 16),
    Color32::from_rgb(36, 114, 200),
    Color32::from_rgb(188, 63, 188),
    Color32::from_rgb(17, 168, 205),
    Color32::from_rgb(204, 204, 204),
    Color32::from_rgb(102, 102, 102),
    Color32::from_rgb(241, 76, 76),
    Color32::from_rgb(35, 209, 139),
    Color32::from_rgb(245, 245, 67),
    Color32::from_rgb(59, 142, 234),
    Color32::from_rgb(214, 112, 214),
    Color32::from_rgb(41, 184, 219),
    Color32::from_rgb(242, 242, 242),
];

/// The colour of palette entry `index`: the ANSI colours, a 6×6×6 cube, then 24 greys.
pub fn indexed(index: u8) -> Color32 {
    match index {
        0..=15 => ANSI[usize::from(index)],
        16..=231 => {
            let cube = index - 16;
            let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            Color32::from_rgb(level(cube / 36), level(cube / 6 % 6), level(cube % 6))
        }
        232..=255 => {
            let grey = 8 + 10 * (index - 232);
            Color32::from_gray(grey)
        }
    }
}

/// How a cell is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub foreground: Color32,
    /// `None`: the terminal's background.
    pub background: Option<Color32>,
    pub underline: bool,
}

impl Style {
    pub fn of(cell: &vt100::Cell) -> Self {
        let mut foreground = match cell.fgcolor() {
            // Bold text in one of the 8 normal colours is drawn bright, as terminals do.
            vt100::Color::Idx(index) if cell.bold() && index < 8 => indexed(index + 8),
            color => color_or(color, FOREGROUND),
        };
        let mut background = match cell.bgcolor() {
            vt100::Color::Default => None,
            color => Some(color_or(color, BACKGROUND)),
        };
        if cell.inverse() {
            let swapped = background.unwrap_or(BACKGROUND);
            background = Some(foreground);
            foreground = swapped;
        }
        if cell.dim() {
            foreground = foreground.lerp_to_gamma(background.unwrap_or(BACKGROUND), 0.4);
        }
        Self { foreground, background, underline: cell.underline() }
    }
}

fn color_or(color: vt100::Color, default: Color32) -> Color32 {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Idx(index) => indexed(index),
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(bytes: &[u8]) -> Style {
        let mut parser = vt100::Parser::default();
        parser.process(bytes);
        Style::of(parser.screen().cell(0, 0).unwrap())
    }

    #[test]
    fn palette() {
        assert_eq!(indexed(1), ANSI[1]);
        assert_eq!(indexed(16), Color32::BLACK);
        assert_eq!(indexed(231), Color32::WHITE);
        assert_eq!(indexed(196), Color32::from_rgb(255, 0, 0));
        assert_eq!(indexed(232), Color32::from_gray(8));
        assert_eq!(indexed(255), Color32::from_gray(238));
    }

    #[test]
    fn cell_styles() {
        let plain = style(b"x");
        assert_eq!(plain, Style { foreground: FOREGROUND, background: None, underline: false });
        assert_eq!(style(b"\x1b[31mx").foreground, ANSI[1]);
        assert_eq!(style(b"\x1b[1;31mx").foreground, ANSI[9], "bold is bright");
        assert_eq!(style(b"\x1b[38;2;1;2;3mx").foreground, Color32::from_rgb(1, 2, 3));
        assert_eq!(style(b"\x1b[44mx").background, Some(ANSI[4]));
        assert!(style(b"\x1b[4mx").underline);
        let inverse = style(b"\x1b[7mx");
        assert_eq!((inverse.foreground, inverse.background), (BACKGROUND, Some(FOREGROUND)));
        assert_ne!(style(b"\x1b[2mx").foreground, FOREGROUND, "dim is darker");
    }
}
