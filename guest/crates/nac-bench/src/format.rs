//! Deterministic one-line-per-test output formatting for `nac-bench`.

use crate::{BenchOutcome, BenchRow};

/// Host/guest metadata printed on the header line before test results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunHeader {
    pub arch: String,
    pub cpus: usize,
    pub kernel: String,
    pub coremark_built: bool,
}

/// Formats the metadata header line (`BENCH v1 ...`).
pub fn format_header(header: &RunHeader) -> String {
    let cm = if header.coremark_built { "v1.02" } else { "not-built" };
    format!(
        "BENCH v1 arch={} cpus={} kernel={} coremark={cm}",
        sanitize_token(&header.arch),
        header.cpus,
        sanitize_token(&header.kernel),
    )
}

/// Formats a single benchmark row as one structured, space-aligned line.
pub fn format_row(row: &BenchRow) -> String {
    match &row.outcome {
        BenchOutcome::Measured { score, unit, time_s, count_key, count, note } => {
            format!(
                "{:<16} score={:<10} unit={:<8} time_s={:<7.2} {}={:<12} note=\"{}\"",
                row.name,
                format_score(*score),
                unit,
                time_s,
                count_key,
                count,
                escape_note(note),
            )
        }
        BenchOutcome::Skipped { reason } => {
            format!("{:<16} status=skipped   note=\"{}\"", row.name, escape_note(reason))
        }
        BenchOutcome::Failed { reason } => {
            format!("{:<16} status=error     note=\"{}\"", row.name, escape_note(reason))
        }
    }
}

fn format_score(score: f64) -> String {
    if !score.is_finite() {
        return "invalid".into();
    }
    if score >= 1000.0 {
        format!("{score:.1}")
    } else if score >= 10.0 {
        format!("{score:.2}")
    } else {
        format!("{score:.3}")
    }
}

fn sanitize_token(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| !c.is_control() && !c.is_whitespace()).collect();
    if cleaned.is_empty() { "unknown".into() } else { cleaned }
}

fn escape_note(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '"' => '\'',
            '\n' | '\r' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_header_and_measured_skipped_failed_rows_on_single_lines() {
        let header = RunHeader {
            arch: "armv7l".into(),
            cpus: 4,
            kernel: "6.6.165-nac-virt".into(),
            coremark_built: true,
        };
        assert_eq!(
            format_header(&header),
            "BENCH v1 arch=armv7l cpus=4 kernel=6.6.165-nac-virt coremark=v1.02"
        );

        let measured = BenchRow {
            name: "coremark_1t",
            outcome: BenchOutcome::Measured {
                score: 1234.56,
                unit: "iter/s",
                time_s: 11.42,
                count_key: "iters",
                count: 14_100,
                note: "1T Heap 2K".into(),
            },
        };
        let line = format_row(&measured);
        assert!(!line.contains('\n'));
        assert!(line.starts_with("coremark_1t "));
        assert!(line.contains("score=1234.6"));
        assert!(line.contains("unit=iter/s"));
        assert!(line.contains("iters=14100"));
        assert!(line.contains("note=\"1T Heap 2K\""));

        let skipped = BenchRow {
            name: "coremark_1t",
            outcome: BenchOutcome::Skipped { reason: "CoreMark not built".into() },
        };
        assert!(format_row(&skipped).contains("status=skipped"));
        assert!(!format_row(&skipped).contains("score=0"));

        let failed = BenchRow {
            name: "sys_fork_exec",
            outcome: BenchOutcome::Failed { reason: "exec \"failed\"\nnext".into() },
        };
        let failed_line = format_row(&failed);
        assert!(!failed_line.contains('\n'));
        assert!(failed_line.contains("status=error"));
        assert!(failed_line.contains("note=\"exec 'failed' next\""));
    }

    #[test]
    fn formats_score_precision_tiers_and_sanitizes_empty_header_tokens() {
        assert_eq!(format_score(1234.56), "1234.6");
        assert_eq!(format_score(42.567), "42.57");
        assert_eq!(format_score(1.7254), "1.725");
        assert_eq!(format_score(f64::NAN), "invalid");
        assert_eq!(format_score(f64::INFINITY), "invalid");

        let blank_header =
            RunHeader { arch: " \t\n".into(), cpus: 1, kernel: "".into(), coremark_built: false };
        assert_eq!(
            format_header(&blank_header),
            "BENCH v1 arch=unknown cpus=1 kernel=unknown coremark=not-built"
        );
    }
}
