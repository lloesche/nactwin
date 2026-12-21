//! Markdown report renderer for a completed lifecycle check.
//!
//! Produces a self-contained `report.md` with the overall verdict, host load context, a timeline
//! table covering every start (factory, update, production), and per-start details with linked
//! screenshots and raw logs.

use std::fmt::Write as _;

use nac_emu::QEMU_PROGRAM;

use crate::duration::format_duration;
use crate::hold::ScreenMetrics;
use crate::verdict::{HostLoad, LifecycleReport, StartRecord, Verdict};

/// Renders `report` as GitHub-flavoured Markdown.
pub fn render_markdown(report: &LifecycleReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# NAC Lifecycle Check Report\n");
    let _ = writeln!(out, "**Verdict:** **{}**\n", report.verdict.label());

    match &report.verdict {
        Verdict::Pass { warnings } => {
            if !warnings.is_empty() {
                let _ = writeln!(out, "Warnings:");
                for warning in warnings {
                    let _ = writeln!(out, "- {}", sanitize_text(warning));
                }
                out.push('\n');
            }
        }
        Verdict::Fail { reason } => {
            let _ = writeln!(out, "Reason: {}\n", sanitize_text(reason));
        }
        Verdict::Interrupted => {
            let _ = writeln!(out, "The check was interrupted before finishing.\n");
        }
    }

    let checkpoints = if report.checkpoints.is_empty() {
        "none".to_owned()
    } else {
        report.checkpoints.iter().map(|d| format_duration(*d)).collect::<Vec<_>>().join(", ")
    };

    let _ = writeln!(out, "## Run summary\n");
    let _ = writeln!(out, "| Field | Value |");
    let _ = writeln!(out, "|---|---|");
    let _ = writeln!(out, "| Total duration | {} |", format_duration(report.elapsed));
    let _ = writeln!(out, "| Time budget | {} |", format_duration(report.budget));
    let _ = writeln!(out, "| HMI hold target | {} |", format_duration(report.hold_target));
    let _ = writeln!(out, "| Watchdog mode | `{}` |", report.watchdog);
    let _ = writeln!(out, "| Production checkpoints | {checkpoints} |");
    let _ = writeln!(out, "| Starts recorded | {} |", report.starts.len());
    let _ = writeln!(out, "| Host load (start) | {} |", format_host_load(report.host_load_start));
    let _ = writeln!(out, "| Host load (end) | {} |", format_host_load(report.host_load_end));
    let peak_cpu =
        report.peak_host_cpu_percent.map_or_else(|| "n/a".into(), |pct| format!("{pct:.1}%"));
    let _ = writeln!(
        out,
        "| Host peak | {} `{QEMU_PROGRAM}` process(es), CPU {peak_cpu} |",
        report.peak_qemu_processes
    );
    out.push('\n');

    let _ = writeln!(out, "## Timeline\n");
    if report.starts.is_empty() {
        let _ = writeln!(out, "No starts were recorded.\n");
    } else {
        let _ = writeln!(
            out,
            "| # | Kind | Duration | Ending | Failed units | Active recovery handlers \
             | Guest load (1m/5m/15m) | Host peak load | Serial log |"
        );
        let _ = writeln!(out, "|---|---|---|---|---|---|---|---|---|");
        for start in &report.starts {
            let failed = start.failed_units.len();
            let recovery_total = start.active_recovery_handlers.len();
            let guest_load = start.last_guest_load.map_or_else(
                || "—".into(),
                |load| format!("{:.2} / {:.2} / {:.2}", load.one, load.five, load.fifteen),
            );
            let host_load = start.host_load.map_or_else(|| "—".into(), format_host_load);
            let log_cell = start
                .serial_log_rel
                .as_deref()
                .map_or_else(|| "—".into(), |rel| format!("[log]({rel})"));
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                start.index,
                start.kind.label(),
                format_duration(start.duration),
                escape_cell(&start.ending.summary()),
                failed,
                recovery_total,
                guest_load,
                escape_cell(&host_load),
                log_cell,
            );
        }
        out.push('\n');
    }

    for start in &report.starts {
        render_start_details(&mut out, start);
    }

    out
}

fn render_start_details(out: &mut String, start: &StartRecord) {
    let _ = writeln!(
        out,
        "## Start {}: {} ({})\n",
        start.index,
        start.kind.label(),
        format_duration(start.duration)
    );
    let _ = writeln!(out, "- **Ending:** {}", sanitize_text(&start.ending.summary()));
    if start.vuc_watchdog_resets > 0 {
        let _ = writeln!(out, "- **VUC watchdog resets:** {}", start.vuc_watchdog_resets);
    }
    if start.vuc_watchdog_logged > 0 {
        let _ = writeln!(
            out,
            "- **VUC watchdog log events (`--watchdog log`):** {}",
            start.vuc_watchdog_logged
        );
    }
    if !start.vuc_modes_reached.is_empty() {
        let _ = writeln!(out, "- **VUC modes reached:** {}", start.vuc_modes_reached.join(", "));
    }
    if !start.max_hmi_hold.is_zero() {
        let _ = writeln!(out, "- **Longest HMI hold:** {}", format_duration(start.max_hmi_hold));
    }
    if let Some(peak) = start.peak_guest_load {
        let _ = writeln!(
            out,
            "- **Peak guest load:** {:.2} / {:.2} / {:.2}",
            peak.one, peak.five, peak.fifteen
        );
    }
    if let Some(host) = start.host_load {
        let _ = writeln!(out, "- **Host peak load:** {}", format_host_load(host));
    }
    if let Some(serial_log) = &start.serial_log_rel {
        let _ = writeln!(out, "- **Serial log:** [{serial_log}]({serial_log})");
    }
    if let Some(qemu_log) = &start.qemu_log_rel {
        let _ = writeln!(out, "- **QEMU log:** [{qemu_log}]({qemu_log})");
    }

    if start.failed_units.is_empty() {
        let _ = writeln!(out, "- **Failed units:** none");
    } else {
        let joined = start
            .failed_units
            .iter()
            .map(|unit| format!("`{}`", sanitize_code(unit)))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(out, "- **Failed units ({}):** {joined}", start.failed_units.len());
    }

    if start.active_recovery_handlers.is_empty() {
        let _ = writeln!(out, "- **Active recovery handlers:** none");
    } else {
        let joined = start
            .active_recovery_handlers
            .iter()
            .map(|unit| format!("`{}`", sanitize_code(unit)))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "- **Active recovery handlers ({}):** {joined}",
            start.active_recovery_handlers.len()
        );
    }
    out.push('\n');

    if let Some(last) = &start.last_hmi_sample
        && !last.units.is_empty()
    {
        let _ = writeln!(out, "### HMI units (last sample at {})\n", format_duration(last.elapsed));
        let _ = writeln!(out, "| Unit | State | MainPID |");
        let _ = writeln!(out, "|---|---|---|");
        for (unit, status) in &last.units {
            let pid = status.main_pid.map_or_else(|| "—".into(), |p| p.to_string());
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} |",
                sanitize_code(unit),
                sanitize_code(&status.active),
                pid
            );
        }
        out.push('\n');
    }

    if !start.screenshots.is_empty() {
        let _ = writeln!(out, "### Screenshots\n");
        let _ =
            writeln!(out, "| Checkpoint | Elapsed | Touchscreen (800×480) | Cluster (800×480) |");
        let _ = writeln!(out, "|---|---|---|---|");
        for shot in &start.screenshots {
            if let Some(err) = &shot.error {
                let _ = writeln!(
                    out,
                    "| {} | {} | error: {} | — |",
                    escape_cell(&shot.label),
                    format_duration(shot.elapsed),
                    escape_cell(err)
                );
                continue;
            }
            let touch_cell = format_screen_cell(shot.touchscreen_path.as_deref(), shot.touchscreen);
            let cluster_cell = format_screen_cell(shot.cluster_path.as_deref(), shot.cluster);
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} |",
                escape_cell(&shot.label),
                format_duration(shot.elapsed),
                touch_cell,
                cluster_cell
            );
        }
        out.push('\n');
    }
}

fn format_screen_cell(path: Option<&str>, metrics: Option<ScreenMetrics>) -> String {
    match (path, metrics) {
        (Some(path), Some(metrics)) => {
            let status = if metrics.is_painted() {
                format!("painted ({:.1}% non-black)", metrics.lit_percent())
            } else {
                "dark".into()
            };
            format!("[{status}]({path})")
        }
        (Some(path), None) => format!("[image]({path})"),
        (None, _) => "—".into(),
    }
}

fn format_host_load(load: HostLoad) -> String {
    let cpu = load.cpu_percent.map_or_else(|| "n/a".into(), |pct| format!("{pct:.1}%"));
    format!(
        "{} {QEMU_PROGRAM}, CPU {cpu} ({} logical CPUs)",
        load.qemu_processes, load.logical_cpus
    )
}

/// Strips ASCII control characters (turning line breaks into spaces) so untrusted text cannot
/// corrupt Markdown structure.
fn sanitize_text(text: &str) -> String {
    text.chars()
        .filter_map(|ch| match ch {
            '\r' | '\n' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// Sanitizes text embedded inside single-backtick Markdown inline code spans.
fn sanitize_code(text: &str) -> String {
    sanitize_text(text).replace('`', "'")
}

fn escape_cell(text: &str) -> String {
    sanitize_text(text).replace('|', "\\|")
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use nac_emu::Watchdog;

    use super::*;
    use crate::parse::{GuestLoad, ParsedProbe, UnitStatus};
    use crate::verdict::{ScreenshotCapture, StartEnding, StartKind};

    #[test]
    fn renders_timeline_verdict_and_screenshot_links() {
        let host = HostLoad { qemu_processes: 1, logical_cpus: 16, cpu_percent: Some(28.5) };
        let mut prod = StartRecord::new(3, StartKind::Production);
        prod.serial_log_rel = Some("logs/start-03-production-serial.log".into());
        prod.duration = Duration::from_secs(920);
        prod.ending = StartEnding::HoldReached;
        prod.vuc_modes_reached = vec!["user-on".into()];
        prod.host_load = Some(host);
        prod.max_hmi_hold = Duration::from_secs(900);
        prod.screenshots.push(ScreenshotCapture {
            label: "1m".into(),
            elapsed: Duration::from_secs(60),
            touchscreen_path: Some("screenshots/start-03-1m-touchscreen.png".into()),
            touchscreen: Some(ScreenMetrics {
                width: 800,
                height: 480,
                non_black_pixels: 192_000,
                total_pixels: 384_000,
            }),
            cluster_path: Some("screenshots/start-03-1m-cluster.png".into()),
            cluster: Some(ScreenMetrics {
                width: 800,
                height: 480,
                non_black_pixels: 0,
                total_pixels: 384_000,
            }),
            error: None,
        });
        let probe = ParsedProbe {
            load: Some(GuestLoad { one: 1.5, five: 1.2, fifteen: 0.8 }),
            uptime_secs: Some(65.0),
            failed_units: vec!["demo.service".into()],
            active_recovery_handlers: BTreeSet::from(["demo:3".into()]),
            hmi_units: BTreeMap::from([(
                "wayland.service".into(),
                UnitStatus { active: "active".into(), main_pid: Some(412) },
            )]),
        };
        prod.record_probe(Duration::from_secs(65), probe);

        let report = LifecycleReport {
            watchdog: Watchdog::Reset,
            budget: Duration::from_secs(2700),
            hold_target: Duration::from_secs(900),
            checkpoints: vec![Duration::from_secs(60)],
            elapsed: Duration::from_secs(1000),
            host_load_start: host,
            host_load_end: host,
            peak_qemu_processes: 1,
            peak_host_cpu_percent: Some(42.0),
            starts: vec![prod],
            verdict: Verdict::Pass { warnings: Vec::new() },
        };
        let md = render_markdown(&report);
        assert!(md.contains("**Verdict:** **PASS**"));
        assert!(md.contains("| Active recovery handlers |"));
        assert!(md.contains(
            "| 3 | production | 15m20s | HMI hold reached | 1 | 1 | 1.50 / 1.20 / 0.80 |"
        ));
        assert!(
            md.contains("[painted (50.0% non-black)](screenshots/start-03-1m-touchscreen.png)")
        );
        assert!(md.contains("[dark](screenshots/start-03-1m-cluster.png)"));
        assert!(md.contains("| `wayland.service` | `active` | 412 |"));
        assert!(md.contains("`demo.service`"));
        assert!(md.contains("- **Active recovery handlers (1):** `demo:3`"));
    }

    #[test]
    fn sanitizes_backticks_pipes_and_control_characters_in_report() {
        assert_eq!(sanitize_code("a`b\x07\nc"), "a'b c");
        assert_eq!(escape_cell("x|y\r\nz"), "x\\|y  z");
    }
}
