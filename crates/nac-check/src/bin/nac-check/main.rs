//! CLI entry point for `nac-check`: runs an automated headless end-to-end lifecycle check of
//! the emulated Continental NAC head unit and writes a Markdown report with logs and screenshots.

mod signal;

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;

use nac_check::CheckConfig;
use nac_check::duration::{parse_checkpoints, parse_duration};
use nac_check::runner::run_check;
use nac_emu::cli::{MachineFlags, SHARED_FLAGS_HELP};

fn usage() -> String {
    format!(
        "\
usage: nac-check --kernel <kernel> --init <nac-init> --qemu-arm <qemu-arm>
         --rootfs <rootfs.fsn> --tsw <tsw.fsn> --update-system <seed.tar>
         --medium <medium.img> --resources <rct.tar.gz> --output <dir> [options]

Boots a brand-new emulated unit from a fresh temporary machine directory through factory initial
loading, firmware update and production start, recording per-start outcomes, VUC watchdog events,
failed units, active recovery handlers, guest/host load and dual-screen screenshots into
<dir>/report.md.

Lifecycle check options:
  --output <dir>             report directory (report.md, logs/, screenshots/)
  --work-dir <dir>           parent folder for the temporary machine directory (deleted on exit;
                             default: inside --output)
  --keep-machine <dir>       keep the prepared machine in <dir> (with run/.lock) instead of
                             deleting it on exit
  --budget <duration>        total time budget, e.g. 45m, 1h, 1800s (default 45m)
  --hold <duration>          how long the HMI must stay up to pass (default 15m)
  --checkpoints <list>       comma-separated screenshot offsets in production starts
                             (default 1m,3m,10m; empty disables scheduled screenshots)

Machine options (shared with nac-boot):
{SHARED_FLAGS_HELP}"
    )
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_secs()
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| matches!(arg.as_str(), "-h" | "--help")) {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }

    let config = match parse_args(args) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("nac-check: {err}");
            return ExitCode::from(2);
        }
    };

    let stop = signal::install_handler();
    match run_check(&config, stop) {
        Ok(outcome) => {
            println!(
                "nac-check: {} — report written to {}",
                outcome.report.verdict.label(),
                outcome.report_path.display()
            );
            if outcome.report.verdict.is_pass() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Err(err) => {
            eprintln!("nac-check: {err}");
            let mut source = err.source();
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

fn parse_args(args: Vec<String>) -> Result<CheckConfig, Box<dyn Error>> {
    let mut iter = args.into_iter();
    let mut machine_flags = MachineFlags::default();
    let mut output_dir = None;
    let mut work_dir = None;
    let mut keep_machine = None;
    let (mut budget, mut hold, mut checkpoints) = (None, None, None);

    while let Some(flag) = iter.next() {
        if MachineFlags::is_instance_flag(&flag) {
            return Err(format!(
                "{flag} is managed by nac-check and cannot be overridden\n{}",
                usage()
            )
            .into());
        }
        if machine_flags
            .take_shared(&flag, &mut iter)
            .map_err(|err| format!("{err}\n{}", usage()))?
        {
            continue;
        }
        let mut next = || iter.next().ok_or_else(|| format!("{flag} needs a value\n{}", usage()));
        match flag.as_str() {
            "--output" => output_dir = Some(PathBuf::from(next()?)),
            "--work-dir" => work_dir = Some(PathBuf::from(next()?)),
            "--keep-machine" => keep_machine = Some(PathBuf::from(next()?)),
            "--budget" => {
                budget = Some(parse_duration(&next()?).map_err(|e| format!("--budget: {e}"))?);
            }
            "--hold" => {
                hold = Some(parse_duration(&next()?).map_err(|e| format!("--hold: {e}"))?);
            }
            "--checkpoints" => {
                checkpoints =
                    Some(parse_checkpoints(&next()?).map_err(|e| format!("--checkpoints: {e}"))?);
            }
            _ => return Err(format!("unexpected argument {flag:?}\n{}", usage()).into()),
        }
    }

    let Some(output_dir) = output_dir else {
        return Err(format!("--output is required\n{}", usage()).into());
    };
    let (machine, backend) =
        machine_flags.into_config_unplaced().map_err(|err| format!("{err}\n{}", usage()))?;
    let mut config = CheckConfig::new(machine, backend, output_dir);
    config.work_dir = work_dir;
    config.keep_machine = keep_machine;
    if let Some(b) = budget {
        config.budget = b;
    }
    if let Some(h) = hold {
        config.hold = h;
    }
    if let Some(cp) = checkpoints {
        config.checkpoints = cp;
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nac_emu::{Gpu, Watchdog};

    use super::*;

    fn required_args() -> Vec<String> {
        [
            "--kernel",
            "bzImage",
            "--init",
            "nac-init",
            "--qemu-arm",
            "qemu-arm",
            "--rootfs",
            "rootfs.fsn",
            "--tsw",
            "tsw.fsn",
            "--update-system",
            "update-system.tar",
            "--medium",
            "medium.img",
            "--resources",
            "rct.tar.gz",
            "--output",
            "out",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn parses_required_and_optional_flags_with_faithful_defaults() {
        let config = parse_args(required_args()).unwrap();
        assert_eq!(config.machine.vuc.watchdog, Watchdog::Reset);
        assert!(config.machine.atb);
        assert_eq!(config.machine.gpu, Gpu::Auto);
        assert_eq!(config.budget, nac_check::DEFAULT_BUDGET);
        assert_eq!(config.hold, nac_check::DEFAULT_HOLD);
        assert_eq!(config.checkpoints, nac_check::DEFAULT_CHECKPOINTS);

        let mut args = required_args();
        args.extend(
            [
                "--watchdog",
                "log",
                "--atb",
                "absent",
                "--gpu",
                "software",
                "--budget",
                "20m",
                "--hold",
                "5m",
                "--checkpoints",
                "2m,4m",
                "--cpus",
                "6",
                "--memory",
                "1024",
            ]
            .map(str::to_owned),
        );
        let config = parse_args(args).unwrap();
        assert_eq!(config.machine.vuc.watchdog, Watchdog::Log);
        assert!(!config.machine.atb);
        assert_eq!(config.machine.gpu, Gpu::Software);
        assert_eq!(config.budget, Duration::from_secs(20 * 60));
        assert_eq!(config.hold, Duration::from_secs(5 * 60));
        assert_eq!(config.checkpoints, [Duration::from_secs(120), Duration::from_secs(240)]);
        assert_eq!(config.machine.cpus, 6);
        assert_eq!(config.machine.memory_mib, 1024);
    }

    #[test]
    fn rejects_missing_disallowed_and_unknown_cli_flags() {
        assert!(parse_args(Vec::new()).is_err());

        let mut bad_wd = required_args();
        bad_wd.extend(["--watchdog".into(), "ignore".into()]);
        assert!(parse_args(bad_wd).is_err());

        let mut bad_atb = required_args();
        bad_atb.extend(["--atb".into(), "maybe".into()]);
        assert!(parse_args(bad_atb).is_err());

        let mut disallowed = required_args();
        disallowed.extend(["--boot-mode".into(), "normal".into()]);
        let err = parse_args(disallowed).unwrap_err().to_string();
        assert!(err.contains("managed by nac-check"), "{err}");

        let mut trailing_unknown = required_args();
        trailing_unknown.push("--bogus".into());
        let err = parse_args(trailing_unknown).unwrap_err().to_string();
        assert!(err.contains("unexpected argument \"--bogus\""), "{err}");
    }
}
