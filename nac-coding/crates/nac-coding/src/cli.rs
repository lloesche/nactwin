//! The command line's arguments.

use std::path::PathBuf;

use crate::session::Permissions;
use crate::ssh::Address;

pub const USAGE: &str = "\
Changes the coding of a NAC head unit over SSH.

Usage: nac-coding [options]                        choose settings from lists
       nac-coding [options] <command>

Commands:
  list                       show all settings with their values
  get <setting>...           show some settings in detail
  set <setting>=<value>...   change settings
  backup                     only make a backup; keep it private
  restore <backup>           put the coding of a backup back

A setting is its PSA code (BZ3) or its full name, a value is one of those that \"list\" and \"get\"
show, or raw: 0x and hex digits. Put quotes around a value with spaces.

Options:
  --host <address>   the unit: 172.31.254.1 on its own hotspot (default for commands), 192.168.4.2
                     on an open-my-nac board's network
  --port <number>    its SSH port (default 22)
  --dangerous        allow changes that can mess something up
  --no-backup        change something without keeping a backup
  --yes              change something without asking
  --help, --version";

/// The unit's address on its own hotspot, from its firmware.
pub const HOTSPOT: &str = "172.31.254.1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Tui,
    Unit(UnitCommand),
    Help,
    Version,
}

/// A command that works with a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitCommand {
    List,
    Get(Vec<String>),
    /// Settings and their new values.
    Set(Vec<(String, String)>),
    Backup,
    Restore(PathBuf),
}

impl Command {
    /// Whether its only purpose is a change.
    fn is_change(&self) -> bool {
        matches!(self, Self::Unit(UnitCommand::Set(_) | UnitCommand::Restore(_)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub host: Option<String>,
    pub port: u16,
    pub permissions: Permissions,
    pub yes: bool,
}

impl Default for Options {
    fn default() -> Self {
        let permissions = Permissions { dangerous: false, no_backup: false };
        Self { host: None, port: 22, permissions, yes: false }
    }
}

impl Options {
    pub fn address(&self) -> Address {
        Address { host: self.host.clone().unwrap_or_else(|| HOTSPOT.to_owned()), port: self.port }
    }
}

pub fn parse(
    arguments: impl IntoIterator<Item = String>,
) -> std::result::Result<(Command, Options), String> {
    let mut options = Options::default();
    let mut words = Vec::new();
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let (name, attached) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (argument.as_str(), None),
        };
        let mut value = || {
            let value = attached.clone().or_else(|| arguments.next());
            value.ok_or_else(|| format!("{name} needs a value"))
        };
        match name {
            "--host" => options.host = Some(host(value()?)?),
            "--port" => {
                let port = value()?;
                options.port = port.parse().map_err(|_| format!("\"{port}\" isn't a port"))?;
            }
            _ if attached.is_some() => return Err(format!("unknown option {argument}")),
            "--dangerous" => options.permissions.dangerous = true,
            "--no-backup" => options.permissions.no_backup = true,
            "--yes" => options.yes = true,
            "--help" | "-h" => return Ok((Command::Help, options)),
            "--version" => return Ok((Command::Version, options)),
            _ if name.starts_with('-') => return Err(format!("unknown option {name}")),
            _ => words.push(argument),
        }
    }
    let command = command(&words)?;
    if options.yes && !command.is_change() {
        return Err("--yes is only for set and restore".to_owned());
    }
    if options.permissions.no_backup && command != Command::Tui && !command.is_change() {
        return Err("--no-backup is only for changing something".to_owned());
    }
    Ok((command, options))
}

/// `ssh` would take a name that starts with a dash as an option.
fn host(host: String) -> std::result::Result<String, String> {
    let is_good = !host.is_empty()
        && !host.starts_with('-')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-_:%".contains(c));
    if is_good { Ok(host) } else { Err(format!("\"{host}\" isn't an address")) }
}

fn command(words: &[String]) -> std::result::Result<Command, String> {
    match words.split_first() {
        Some((command, rest)) => unit_command(command, rest).map(Command::Unit),
        None => Ok(Command::Tui),
    }
}

fn unit_command(command: &str, rest: &[String]) -> std::result::Result<UnitCommand, String> {
    match (command, rest) {
        ("list", []) => Ok(UnitCommand::List),
        ("backup", []) => Ok(UnitCommand::Backup),
        ("get", [_, ..]) => Ok(UnitCommand::Get(rest.to_vec())),
        ("get", []) => Err("get needs a setting".to_owned()),
        ("set", [_, ..]) => {
            let assignment = |word: &String| {
                let (setting, value) = word
                    .split_once('=')
                    .ok_or_else(|| format!("\"{word}\" isn't <setting>=<value>"))?;
                Ok((setting.to_owned(), value.to_owned()))
            };
            rest.iter()
                .map(assignment)
                .collect::<std::result::Result<_, String>>()
                .map(UnitCommand::Set)
        }
        ("set", []) => Err("set needs <setting>=<value>".to_owned()),
        ("restore", [backup]) => Ok(UnitCommand::Restore(backup.into())),
        ("restore", _) => Err("restore needs one backup".to_owned()),
        ("list" | "backup", _) => Err(format!("{command} takes nothing else")),
        _ => Err(format!("unknown command {command}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> std::result::Result<(Command, Options), String> {
        super::parse(line.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn without_a_command_it_is_the_text_interface() {
        assert_eq!(parse(""), Ok((Command::Tui, Options::default())));
        let (command, options) =
            parse("--dangerous --no-backup --host 127.0.0.1 --port=2222").unwrap();
        assert_eq!(command, Command::Tui);
        assert_eq!(options.permissions, Permissions { dangerous: true, no_backup: true });
        assert_eq!(options.address(), Address { host: "127.0.0.1".to_owned(), port: 2222 });
    }

    #[test]
    fn commands_and_options_mix() {
        let (command, options) = parse("set BZ3=on --yes DUP=0x01 --host=nac").unwrap();
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            command,
            Command::Unit(UnitCommand::Set(vec![pair("BZ3", "on"), pair("DUP", "0x01")]))
        );
        assert!(options.yes && !options.permissions.dangerous);
        assert_eq!(options.address().host, "nac");
        assert_eq!(parse("list").unwrap().1.address().host, HOTSPOT);
        assert_eq!(
            parse("restore a/b").unwrap().0,
            Command::Unit(UnitCommand::Restore("a/b".into()))
        );
        assert_eq!(
            parse("get BZ3 DUP").unwrap().0,
            Command::Unit(UnitCommand::Get(vec!["BZ3".into(), "DUP".into()]))
        );
        assert_eq!(parse("backup").unwrap().0, Command::Unit(UnitCommand::Backup));
        assert_eq!(parse("list --help").unwrap().0, Command::Help);
    }

    #[test]
    fn mistakes_are_refused() {
        for line in [
            "frobnicate",
            "list all",
            "get",
            "set",
            "set BZ3",
            "restore",
            "restore a b",
            "--port x",
            "--port",
            "--host",
            "--host -oProxyCommand=x",
            "--host a;b",
            "--expert",
            "--dangerous=1",
            "list --yes",
            "--yes",
            "list --no-backup",
            "backup --no-backup",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }
}
