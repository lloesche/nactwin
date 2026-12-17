//! The serial console: a terminal on the head unit's debug UART, shown on the laptop in the
//! cockpit as if it were plugged into the unit with a serial cable.
//!
//! The emulator serves the guest's console UART (`ttymxc0` on the unit) as a raw TCP stream.
//! - [`SerialLink`] (`link`): the connection, kept up for the machine's whole life, so nothing
//!   printed since the kernel's first line is missed, whether the console is in view or not;
//! - [`Terminal`] (`terminal`): the screen the stream draws (`vt100`), with scrollback and
//!   selections;
//! - `keys`, `palette`: the keyboard as an xterm sends it, and the colours it shows;
//! - [`ConsoleView`] (`view`): the terminal drawn into the space it is given (the laptop's
//!   screen, or the whole cockpit when enlarged).
//!
//! The terminal takes the size of that space. As on a real serial line, the guest isn't told:
//! programs that need the size learn it from `stty rows <r> cols <c>`.

mod keys;
mod link;
mod palette;
mod terminal;
mod view;

pub use link::SerialLink;
pub use terminal::{GridSize, Terminal};
pub use view::ConsoleView;
