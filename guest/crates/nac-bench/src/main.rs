//! `nac-bench` CLI entry point.
//!
//! Checks `--noop` before any parsing or allocation so `sys_fork_exec` measures minimal process
//! startup overhead.

use std::process::ExitCode;

use nac_bench::COREMARK_ATTRIBUTION;
use nac_bench::cli::{Action, parse_args, usage};

fn main() -> ExitCode {
    // Fast path for `sys_fork_exec` self-exec child: exit before allocating or printing anything.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--noop") {
        return ExitCode::SUCCESS;
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(args) {
        Ok(Action::Help) => {
            println!("{}", usage());
            ExitCode::SUCCESS
        }
        Ok(Action::Version) => {
            println!("nac-bench {} ({COREMARK_ATTRIBUTION})", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Action::Run(opts)) => run_suite(&opts),
        Err(err) => {
            eprintln!("nac-bench: {err}\n{}", usage());
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn run_suite(opts: &nac_bench::cli::Options) -> ExitCode {
    use std::io::{self, Write};

    use nac_bench::BenchOutcome;
    use nac_bench::bench::{collect_header, run_test};
    use nac_bench::format::{format_header, format_row};

    let header = collect_header();
    println!("{}", format_header(&header));
    let _ = io::stdout().flush();

    let mut had_failure = false;
    for &id in &opts.tests {
        let row = run_test(id, opts);
        if matches!(row.outcome, BenchOutcome::Failed { .. }) {
            had_failure = true;
        }
        println!("{}", format_row(&row));
        let _ = io::stdout().flush();
    }
    if had_failure { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

#[cfg(not(target_os = "linux"))]
fn run_suite(_opts: &nac_bench::cli::Options) -> ExitCode {
    eprintln!("nac-bench: benchmarks require Linux (build for armv7-unknown-linux-musleabi)");
    ExitCode::FAILURE
}
