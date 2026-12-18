//! Pure parsers for guest shell diagnostic output (`/proc/loadavg`, `/proc/uptime`, systemd
//! failed units, active/failed `recovery@` handlers and HMI unit active states + `MainPID`).
//!
//! All parsing is defensive against arbitrary, truncated, ANSI-coloured or malformed guest
//! output: collections and token lengths are bounded, control sequences are stripped and
//! non-finite numbers are rejected. Console-level boot/restart/update/factory lines are parsed
//! canonically by [`nac_emu::Said`].

use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of distinct failed or recovery units tracked per probe or start.
pub const MAX_TRACKED_UNITS: usize = 256;
/// Maximum byte length accepted for a single systemd unit or recovery target name.
const MAX_UNIT_NAME_LEN: usize = 256;

/// The core HMI and compositor units checked to determine whether the HMI is running.
pub const REQUIRED_HMI_UNITS: &[&str] = &[
    "wayland.service",
    "ovip-sys-hmi-uifwkmasterprocess.service",
    "ovip-sys-hmi-uifwksurfacemanager.service",
    "ovip-core-ssw-application-framework.service",
];

/// Additional HMI units recorded in reports for visibility alongside [`REQUIRED_HMI_UNITS`].
pub const OBSERVED_HMI_UNITS: &[&str] = &[
    "wayland.service",
    "ovip-sys-hmi-uifwkmasterprocess.service",
    "ovip-sys-hmi-uifwkappprocess.service",
    "ovip-sys-hmi-systemapp.service",
    "ovip-sys-hmi-uifwksurfacemanager.service",
    "ovip-sys-audio-app.service",
    "ovip-core-ssw-application-framework.service",
];

/// Removes ANSI CSI escape sequences (such as `\x1b[1;31m` colour codes printed by systemd on a
/// TTY) from `text`.
pub fn strip_ansi(text: &str) -> String {
    if !text.contains('\x1b') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI parameters (`0x30..=0x3F`), intermediates (`0x20..=0x2F`), final byte
                    // (`0x40..=0x7E`).
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Guest load average from `/proc/loadavg`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuestLoad {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
}

/// Parses Linux `/proc/loadavg` (`0.42 0.35 0.28 1/95 412`). Rejects non-finite or negative values.
pub fn parse_loadavg(text: &str) -> Option<GuestLoad> {
    let mut parts = text.split_ascii_whitespace();
    let parse_f64 = |s: &str| {
        let value: f64 = s.parse().ok()?;
        (value.is_finite() && value >= 0.0).then_some(value)
    };
    let one = parse_f64(parts.next()?)?;
    let five = parse_f64(parts.next()?)?;
    let fifteen = parse_f64(parts.next()?)?;
    Some(GuestLoad { one, five, fifteen })
}

/// Parses the first field of Linux `/proc/uptime` (seconds since boot).
pub fn parse_uptime_secs(text: &str) -> Option<f64> {
    let first = text.split_ascii_whitespace().next()?;
    let value: f64 = first.parse().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// Observed state and main process id of one systemd service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitStatus {
    /// Output of `systemctl is-active` (e.g. `active`, `activating`, `failed`, `unknown`).
    pub active: String,
    /// `MainPID` from `systemctl show -p MainPID`, when positive.
    pub main_pid: Option<u32>,
}

/// Parses `systemctl --no-pager --failed` (with or without `--no-legend`) into unit names.
///
/// Works with systemd 204 (used by the firmware, including ANSI colour codes on a TTY) as well as
/// newer releases that print a leading status bullet (`●` or `*`).
pub fn parse_failed_units(text: &str) -> Vec<String> {
    let mut units = Vec::new();
    for raw_line in text.lines() {
        let clean = strip_ansi(raw_line);
        let line = clean.trim();
        if line.is_empty()
            || line.starts_with("UNIT ")
            || line.starts_with("LOAD ")
            || line.starts_with("To show ")
            || line.contains("loaded units listed")
        {
            continue;
        }
        let stripped = line.trim_start_matches(['*', '●']).trim_start();
        let Some(unit) = stripped.split_ascii_whitespace().next() else {
            continue;
        };
        if !looks_like_unit_name(unit) {
            continue;
        }
        if !units.iter().any(|existing| existing == unit) {
            if units.len() >= MAX_TRACKED_UNITS {
                break;
            }
            units.push(unit.to_owned());
        }
    }
    units.sort();
    units
}

/// Parses `systemctl --no-pager --full list-units --all` output and extracts any active or failed
/// `recovery@<target>` units, returning the target unit names.
///
/// Only accepts lines whose `ACTIVE` column is an active or failed systemd state (`active`,
/// `activating`, `reloading`, `deactivating`, `failed`), ignoring both `inactive` (`OnFailure=`)
/// templates and truncated/malformed lines.
pub fn parse_recovery_units(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for raw_line in text.lines() {
        let clean = strip_ansi(raw_line);
        let line = clean.trim().trim_start_matches(['*', '●']).trim_start();
        let mut cols = line.split_ascii_whitespace();
        let Some(unit) = cols.next() else {
            continue;
        };
        let _load = cols.next();
        if !matches!(
            cols.next(),
            Some("active" | "activating" | "reloading" | "deactivating" | "failed")
        ) {
            continue;
        }
        if let Some(target) = recovery_target_from_unit(unit)
            && !targets.iter().any(|existing| existing == &target)
        {
            if targets.len() >= MAX_TRACKED_UNITS {
                break;
            }
            targets.push(target);
        }
    }
    targets.sort();
    targets
}

/// Parses `<unit>=<state>[:<main_pid>]` lines produced by the guest HMI status probe.
pub fn parse_unit_states(text: &str) -> BTreeMap<String, UnitStatus> {
    let mut states = BTreeMap::new();
    for raw_line in text.lines() {
        let clean = strip_ansi(raw_line);
        let line = clean.trim();
        let Some((unit, rest)) = line.split_once('=') else {
            continue;
        };
        let unit = unit.trim();
        let (state, pid_str) = match rest.split_once(':') {
            Some((state, pid)) => (state.trim(), Some(pid.trim())),
            None => (rest.trim(), None),
        };
        let main_pid = pid_str.and_then(|p| p.parse::<u32>().ok()).filter(|&pid| pid > 0);
        if looks_like_unit_name(unit)
            && !state.is_empty()
            && state.len() <= 64
            && state.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && states.len() < MAX_TRACKED_UNITS
        {
            states.insert(unit.to_owned(), UnitStatus { active: state.to_owned(), main_pid });
        }
    }
    states
}

/// Extracts the target unit name from `recovery@<target>.service`.
fn recovery_target_from_unit(unit: &str) -> Option<String> {
    if unit.len() > MAX_UNIT_NAME_LEN {
        return None;
    }
    let rest = unit.strip_prefix("recovery@")?;
    let target = rest.strip_suffix(".service").unwrap_or(rest);
    if target.is_empty() || !is_safe_unit_chars(target) { None } else { Some(target.to_owned()) }
}

/// Whether `token` resembles a safe, length-bounded systemd unit name (`<name>.<type>`).
fn looks_like_unit_name(token: &str) -> bool {
    if token.len() > MAX_UNIT_NAME_LEN {
        return false;
    }
    let Some((stem, kind)) = token.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && is_safe_unit_chars(stem)
        && matches!(
            kind,
            "service"
                | "socket"
                | "target"
                | "mount"
                | "automount"
                | "device"
                | "timer"
                | "path"
                | "swap"
                | "slice"
                | "scope"
        )
}

fn is_safe_unit_chars(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'`' | b'|' | b'\\' | b'"' | b'\''))
}

/// Delimiters used by the single-round-trip guest diagnostic probe command.
pub const SECTION_LOADAVG: &str = "===NAC_LOADAVG===";
pub const SECTION_UPTIME: &str = "===NAC_UPTIME===";
pub const SECTION_FAILED: &str = "===NAC_FAILED===";
pub const SECTION_RECOVERY_UNITS: &str = "===NAC_RECOVERY_UNITS===";
pub const SECTION_HMI: &str = "===NAC_HMI===";

/// Builds the POSIX shell command executed inside the guest on each diagnostic probe.
///
/// Compatible with systemd 204 (which predates positional pattern filters on
/// `systemctl list-units`, so `recovery@` filtering is piped through `grep`, and supports
/// `systemctl show -p MainPID`).
pub fn guest_probe_command(include_hmi: bool) -> String {
    let mut parts = vec![
        "SYSTEMD_COLORS=0; export SYSTEMD_COLORS;".to_owned(),
        format!("echo '{SECTION_LOADAVG}'; cat /proc/loadavg 2>/dev/null;"),
        format!("echo '{SECTION_UPTIME}'; cat /proc/uptime 2>/dev/null;"),
        format!(
            "echo '{SECTION_FAILED}'; systemctl --no-pager --no-legend --full --failed 2>/dev/null;"
        ),
        format!(
            "echo '{SECTION_RECOVERY_UNITS}'; \
             systemctl --no-pager --no-legend --full list-units --all 2>/dev/null \
             | grep -F 'recovery@' 2>/dev/null;"
        ),
    ];
    if include_hmi {
        let hmi_units = OBSERVED_HMI_UNITS.join(" ");
        parts.push(format!(
            "echo '{SECTION_HMI}'; \
             for u in {hmi_units}; do \
               s=$(systemctl is-active \"$u\" 2>/dev/null); \
               p=$(systemctl show -p MainPID \"$u\" 2>/dev/null | sed 's/^MainPID=//'); \
               echo \"$u=${{s:-unknown}}:${{p:-0}}\"; \
             done"
        ));
    }
    parts.join(" ")
}

/// Parsed output of a single [`guest_probe_command`] execution.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedProbe {
    pub load: Option<GuestLoad>,
    pub uptime_secs: Option<f64>,
    pub failed_units: Vec<String>,
    /// Active or failed `recovery@<target>` handler instances reported by `systemctl list-units`.
    pub active_recovery_handlers: BTreeSet<String>,
    pub hmi_units: BTreeMap<String, UnitStatus>,
}

/// Parses the combined multi-section output of [`guest_probe_command`].
pub fn parse_guest_probe(output: &str) -> ParsedProbe {
    let mut sections: BTreeMap<&str, String> = BTreeMap::new();
    let mut current: Option<&str> = None;
    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        match line {
            SECTION_LOADAVG
            | SECTION_UPTIME
            | SECTION_FAILED
            | SECTION_RECOVERY_UNITS
            | SECTION_HMI => {
                current = Some(line);
                sections.entry(line).or_default();
            }
            _ => {
                if let Some(key) = current {
                    const MAX_SECTION_BYTES: usize = 256 * 1024;
                    let buf = sections.entry(key).or_default();
                    if buf.len().saturating_add(line.len()).saturating_add(1) <= MAX_SECTION_BYTES {
                        buf.push_str(line);
                        buf.push('\n');
                    }
                }
            }
        }
    }
    let mut active_recovery_handlers = BTreeSet::new();
    if let Some(units_section) = sections.get(SECTION_RECOVERY_UNITS) {
        for target in parse_recovery_units(units_section) {
            if active_recovery_handlers.len() < MAX_TRACKED_UNITS {
                active_recovery_handlers.insert(target);
            }
        }
    }
    ParsedProbe {
        load: sections.get(SECTION_LOADAVG).and_then(|s| parse_loadavg(s)),
        uptime_secs: sections.get(SECTION_UPTIME).and_then(|s| parse_uptime_secs(s)),
        failed_units: sections
            .get(SECTION_FAILED)
            .map(|s| parse_failed_units(s))
            .unwrap_or_default(),
        active_recovery_handlers,
        hmi_units: sections.get(SECTION_HMI).map(|s| parse_unit_states(s)).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_failed_units_across_systemd_and_ansi_coloured_formats() {
        let oversized = format!("{}.service loaded failed failed Huge\n", "x".repeat(300));
        let output = format!(
            "UNIT                       LOAD   ACTIVE SUB    DESCRIPTION\n\
             \x1b[1;31mexample-ansi.service\x1b[0m loaded failed failed Coloured unit\n\
             * example-one.service      loaded failed failed First synthetic service\n\
             ● example-two.service      loaded failed failed Second synthetic service\n\
               example-three.mount      loaded failed failed Synthetic mount\n\
               example-one.service      loaded failed failed Duplicate entry\n\
               `bad`.service            loaded failed failed Unsafe characters\n\
             {oversized}\n\
             LOAD   = Reflects whether the unit definition was properly loaded.\n\
             4 loaded units listed.\n"
        );
        assert_eq!(
            parse_failed_units(&output),
            vec![
                "example-ansi.service",
                "example-one.service",
                "example-three.mount",
                "example-two.service",
            ]
        );
    }

    #[test]
    fn strips_ansi_escape_sequences_cleanly() {
        assert_eq!(strip_ansi("\x1b[1;31mhello\x1b[0m world"), "hello world");
        assert_eq!(strip_ansi("plain text"), "plain text");
        assert_eq!(strip_ansi("\x1b[32munterminated"), "unterminated");
    }

    #[test]
    fn parses_active_recovery_handlers_and_ignores_inactive_or_malformed_lines() {
        let units = "\
            \x1b[1;31mrecovery@audio-demo.service\x1b[0m loaded active running Recovery handler\n\
            recovery@idle-demo.service  loaded inactive dead  Never triggered\n\
            recovery@truncated-one.service\n\
            recovery@truncated-two.service loaded\n\
            recovery@garbage.service loaded bogus running Garbage state\n\
            recovery@nav-demo.service   loaded failed failed  Recovery handler\n";
        assert_eq!(parse_recovery_units(units), vec!["audio-demo", "nav-demo"]);
    }

    #[test]
    fn parses_guest_probe_with_main_pids_and_rejects_malformed_input() {
        let probe_output = format!(
            "{SECTION_LOADAVG}\n1.25 0.90 0.45 2/110 512\n\
             {SECTION_UPTIME}\n184.50 612.10\n\
             {SECTION_FAILED}\nsynthetic-fail.service loaded failed failed Broken\n\
             {SECTION_RECOVERY_UNITS}\n\
             recovery@synthetic-loop.service loaded active running Loop\n\
             recovery@idle-unit.service loaded inactive dead Idle\n\
             recovery@unit-only.service loaded failed failed Listed only\n\
             {SECTION_HMI}\n\
             wayland.service=active:412\n\
             ovip-sys-hmi-uifwkmasterprocess.service=active:518\n\
             ovip-sys-hmi-uifwksurfacemanager.service=activating:0\n\
             not-a-unit=active:99\n"
        );
        let parsed = parse_guest_probe(&probe_output);
        assert_eq!(parsed.load, Some(GuestLoad { one: 1.25, five: 0.90, fifteen: 0.45 }));
        assert_eq!(parsed.uptime_secs, Some(184.5));
        assert_eq!(parsed.failed_units, vec!["synthetic-fail.service"]);
        assert!(parsed.active_recovery_handlers.contains("synthetic-loop"));
        assert!(parsed.active_recovery_handlers.contains("unit-only"));
        assert!(!parsed.active_recovery_handlers.contains("idle-unit"));
        assert_eq!(
            parsed.hmi_units.get("wayland.service"),
            Some(&UnitStatus { active: "active".into(), main_pid: Some(412) })
        );
        assert_eq!(
            parsed.hmi_units.get("ovip-sys-hmi-uifwksurfacemanager.service"),
            Some(&UnitStatus { active: "activating".into(), main_pid: None })
        );
        assert!(!parsed.hmi_units.contains_key("not-a-unit"));

        assert_eq!(parse_loadavg("NaN 1.0 1.0"), None);
        assert_eq!(parse_loadavg("-0.5 1.0 1.0"), None);
        assert_eq!(parse_loadavg("inf 0.0 0.0"), None);
        assert_eq!(parse_uptime_secs("NaN"), None);
        assert_eq!(parse_uptime_secs("-1.0"), None);
        assert_eq!(parse_guest_probe("\0\x1b[31mgarbage without sections"), ParsedProbe::default());
    }
}
