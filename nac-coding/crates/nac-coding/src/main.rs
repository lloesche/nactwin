//! `nac-coding`: changes the coding of a real NAC head unit from a PC over SSH.
//!
//! - [`layout`] and [`setting`]: the settings in the coding, from the unit's own tables and the
//!   emulator's catalogue; [`review`] says which of them are open to everyone.
//! - [`plan`], [`stored`], [`backup`] and [`session`]: what a change does, whether the unit's flash
//!   agrees, and doing it safely.
//! - [`cli`] and [`commands`]: the command line; [`tui`]: the text interface. Both work through
//!   [`session`], so the safeguards are the same.
//! - [`ssh`]: the connection to the unit and the agent on it.

mod backup;
mod cli;
mod commands;
mod layout;
mod message;
mod plan;
mod review;
mod session;
mod setting;
mod ssh;
mod stored;
#[cfg(test)]
mod testing;
mod text;
mod tui;

use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::ExitCode;

use cli::Command;
use commands::Console;

/// Where backups go: a folder in the one the program is started in, so the user chooses.
const BACKUPS: &str = "nac-coding-backups";

fn main() -> ExitCode {
    let (command, options) = match cli::parse(std::env::args().skip(1)) {
        Ok(parsed) => parsed,
        Err(problem) => {
            eprintln!("nac-coding: {problem}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    let backups = Path::new(BACKUPS);
    let result = match command {
        Command::Help => {
            println!("{}\n\n{}", cli::USAGE, text::wrapped(text::DISCLAIMER));
            Ok(())
        }
        Command::Version => {
            println!("nac-coding {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Tui => tui::run(&options, backups),
        Command::Unit(command) => {
            let (stdin, stdout) = (io::stdin(), io::stdout());
            let mut console = Console {
                interactive: stdin.is_terminal() && stdout.is_terminal(),
                input: &mut stdin.lock(),
                output: &mut stdout.lock(),
            };
            let connect = || ssh::connect(&options.address());
            commands::run(command, &options, connect, backups, &mut console)
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("nac-coding: {problem}");
            ExitCode::FAILURE
        }
    }
}
