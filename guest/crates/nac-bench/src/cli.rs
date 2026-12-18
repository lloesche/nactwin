//! Command-line parsing and test selection for `nac-bench`.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// Default target wall-clock duration for each self-calibrating non-CoreMark test.
pub const DEFAULT_DURATION_SECS: f64 = 1.0;

/// Minimum allowed `--duration` (seconds).
pub const MIN_DURATION_SECS: f64 = 0.05;

/// Maximum allowed `--duration` (seconds) to avoid accidental multi-hour stalls.
pub const MAX_DURATION_SECS: f64 = 60.0;

/// Ordered list of every benchmark in the suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TestId {
    Coremark1t,
    Coremark4t,
    MemBwRead,
    MemBwCopy,
    MemLatL1,
    MemLatDram,
    SysGetpid,
    SysCtxSwitch,
    SysForkExec,
    SysMmapFault,
    SysTmpfsWrite,
    SysTmpfsRead,
}

impl TestId {
    /// All tests in default execution order.
    pub const ALL: [TestId; 12] = [
        TestId::Coremark1t,
        TestId::Coremark4t,
        TestId::MemBwRead,
        TestId::MemBwCopy,
        TestId::MemLatL1,
        TestId::MemLatDram,
        TestId::SysGetpid,
        TestId::SysCtxSwitch,
        TestId::SysForkExec,
        TestId::SysMmapFault,
        TestId::SysTmpfsWrite,
        TestId::SysTmpfsRead,
    ];

    /// Stable machine-readable name printed in column 1 and accepted by `--only` / `--skip`.
    pub const fn name(self) -> &'static str {
        match self {
            TestId::Coremark1t => "coremark_1t",
            TestId::Coremark4t => "coremark_4t",
            TestId::MemBwRead => "mem_bw_read",
            TestId::MemBwCopy => "mem_bw_copy",
            TestId::MemLatL1 => "mem_lat_l1",
            TestId::MemLatDram => "mem_lat_dram",
            TestId::SysGetpid => "sys_getpid",
            TestId::SysCtxSwitch => "sys_ctx_switch",
            TestId::SysForkExec => "sys_fork_exec",
            TestId::SysMmapFault => "sys_mmap_fault",
            TestId::SysTmpfsWrite => "sys_tmpfs_write",
            TestId::SysTmpfsRead => "sys_tmpfs_read",
        }
    }

    /// Parses an individual test name or a prefix group (`coremark`, `mem`, `sys`) derived from
    /// [`Self::ALL`].
    pub fn parse_selector(token: &str) -> Result<Vec<TestId>, String> {
        if let Some(&id) = Self::ALL.iter().find(|id| id.name() == token) {
            return Ok(vec![id]);
        }
        let prefix = format!("{token}_");
        let group: Vec<TestId> =
            Self::ALL.iter().copied().filter(|id| id.name().starts_with(&prefix)).collect();
        if !group.is_empty() {
            return Ok(group);
        }
        Err(format!("unknown test selector {token:?}"))
    }
}

impl fmt::Display for TestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Top-level action parsed from command-line arguments (`--noop` exits before parsing in `main`).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Print CLI help and exit 0.
    Help,
    /// Print version and CoreMark attribution and exit 0.
    Version,
    /// Execute the selected benchmarks.
    Run(Options),
}

/// Validated runtime options for a benchmark run.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// Ordered, deduplicated tests to execute.
    pub tests: Vec<TestId>,
    /// Target wall-clock duration for each self-calibrating non-CoreMark test.
    pub duration: Duration,
    /// Directory for tmpfs file I/O benchmarks (default `/tmp`).
    pub tmp_dir: PathBuf,
    /// Allow `--tmp-dir` on a non-tmpfs filesystem (disabled by default to protect real NAND).
    pub allow_non_tmpfs: bool,
    /// Optional whitespace-split wrapper command prepended before `<self> --noop` in
    /// `sys_fork_exec` (for example `"/usr/sbin/qemu-arm -cpu cortex-a15"`).
    pub exec_wrapper: Vec<String>,
    /// Print raw EEMBC CoreMark validation logs to stderr.
    pub verbose: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            tests: TestId::ALL.to_vec(),
            duration: Duration::from_secs_f64(DEFAULT_DURATION_SECS),
            tmp_dir: PathBuf::from("/tmp"),
            allow_non_tmpfs: false,
            exec_wrapper: Vec::new(),
            verbose: false,
        }
    }
}

/// Usage text for `--help`.
pub fn usage() -> String {
    let names: Vec<&str> = TestId::ALL.iter().map(|id| id.name()).collect();
    format!(
        "\
usage: nac-bench [options]

Self-contained ARMv7 benchmark (CoreMark, memory, Linux system calls).
Prints one structured line per test.

Options:
  --only <list>               comma-separated tests or groups (coremark, mem, sys)
  --skip <list>               comma-separated tests or groups to omit
  --duration <secs>           target duration per non-CoreMark test (default {DEFAULT_DURATION_SECS},
                              range {MIN_DURATION_SECS}..={MAX_DURATION_SECS})
  --tmp-dir <dir>             directory for tmpfs write/read tests (default /tmp; must be tmpfs)
  --allow-non-tmpfs           permit --tmp-dir outside tmpfs (never use on NAND flash)
  --exec-wrapper <cmd>        run `sys_fork_exec` child as `<cmd> <self> --noop` (space-split)
  --verbose                   print raw EEMBC CoreMark logs to stderr
  --noop                      exit 0 immediately (internal target for sys_fork_exec)
  --version                   print version and CoreMark attribution
  -h, --help                  print this help

Tests: {}
Groups: coremark, mem, sys",
        names.join(", ")
    )
}

/// Parses command-line arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<Action, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter().map(|s| s.as_ref().to_owned());
    let mut only: Option<Vec<TestId>> = None;
    let mut skip: Vec<TestId> = Vec::new();
    let mut opts = Options::default();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Action::Help),
            "--version" => return Ok(Action::Version),
            "--verbose" => opts.verbose = true,
            "--allow-non-tmpfs" => opts.allow_non_tmpfs = true,
            "--only" => {
                let raw = next_value(&arg, &mut iter)?;
                let mut picked = only.unwrap_or_default();
                parse_selector_list(&raw, &mut picked)?;
                only = Some(picked);
            }
            "--skip" => {
                let raw = next_value(&arg, &mut iter)?;
                parse_selector_list(&raw, &mut skip)?;
            }
            "--duration" => {
                let raw = next_value(&arg, &mut iter)?;
                let secs: f64 =
                    raw.parse().map_err(|_| format!("--duration {raw:?}: not a number"))?;
                if !secs.is_finite() || !(MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&secs) {
                    return Err(format!(
                        "--duration {raw:?}: must be between {MIN_DURATION_SECS} and \
                         {MAX_DURATION_SECS} seconds"
                    ));
                }
                opts.duration = Duration::from_secs_f64(secs);
            }
            "--tmp-dir" => {
                let raw = next_value(&arg, &mut iter)?;
                if raw.is_empty() {
                    return Err("--tmp-dir must not be empty".into());
                }
                opts.tmp_dir = PathBuf::from(raw);
            }
            "--exec-wrapper" => {
                let raw = next_value(&arg, &mut iter)?;
                let parts: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
                if parts.is_empty() {
                    return Err("--exec-wrapper must not be empty".into());
                }
                opts.exec_wrapper = parts;
            }
            _ => return Err(format!("unexpected argument {arg:?}")),
        }
    }

    let base = only.unwrap_or_else(|| TestId::ALL.to_vec());
    opts.tests = base.into_iter().filter(|id| !skip.contains(id)).collect();
    if opts.tests.is_empty() {
        return Err("no tests selected after applying --only/--skip".into());
    }
    Ok(Action::Run(opts))
}

fn next_value(flag: &str, iter: &mut impl Iterator<Item = String>) -> Result<String, String> {
    iter.next().ok_or_else(|| format!("{flag} requires a value"))
}

fn parse_selector_list(raw: &str, out: &mut Vec<TestId>) -> Result<(), String> {
    if raw.is_empty() {
        return Err("empty test list".into());
    }
    for token in raw.split(',') {
        let token = token.trim();
        if token.is_empty() {
            return Err(format!("empty entry in test list {raw:?}"));
        }
        for id in TestId::parse_selector(token)? {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_select_every_test_in_defined_order() {
        let Action::Run(opts) = parse_args::<[&str; 0], _>([]).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(opts.tests, TestId::ALL);
        assert_eq!(opts.duration, Duration::from_secs(1));
        assert_eq!(opts.tmp_dir, PathBuf::from("/tmp"));
        assert!(!opts.allow_non_tmpfs);
        assert!(opts.exec_wrapper.is_empty());
    }

    #[test]
    fn only_and_skip_filter_groups_derived_from_all_and_individual_tests() {
        let Action::Run(opts) = parse_args([
            "--only",
            "mem,sys_getpid",
            "--only",
            "sys_getpid,coremark_1t",
            "--skip",
            "mem_bw_read",
            "--tmp-dir",
            "/var/tmp",
            "--allow-non-tmpfs",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(
            opts.tests,
            vec![
                TestId::MemBwCopy,
                TestId::MemLatL1,
                TestId::MemLatDram,
                TestId::SysGetpid,
                TestId::Coremark1t,
            ]
        );
        assert_eq!(opts.tmp_dir, PathBuf::from("/var/tmp"));
        assert!(opts.allow_non_tmpfs);

        assert!(parse_args(["--duration", "0.05"]).is_ok());
        assert!(parse_args(["--duration", "60.0"]).is_ok());
    }

    #[test]
    fn parses_exec_wrapper_command_line() {
        let Action::Run(opts) = parse_args([
            "--exec-wrapper",
            "/usr/sbin/qemu-arm -cpu cortex-a15",
            "--duration",
            "0.25",
            "--verbose",
        ])
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(opts.exec_wrapper, vec!["/usr/sbin/qemu-arm", "-cpu", "cortex-a15"]);
        assert_eq!(opts.duration, Duration::from_millis(250));
        assert!(opts.verbose);
    }

    #[test]
    fn help_and_version_short_circuit_cleanly() {
        assert_eq!(parse_args(["--help"]).unwrap(), Action::Help);
        assert_eq!(parse_args(["--version"]).unwrap(), Action::Version);
    }

    #[test]
    fn rejects_malformed_durations_unknown_tests_and_missing_values() {
        for bad in [
            vec!["--duration", "NaN"],
            vec!["--duration", "inf"],
            vec!["--duration", "-1"],
            vec!["--duration", "0"],
            vec!["--duration", "0.049"],
            vec!["--duration", "60.001"],
            vec!["--duration", "120"],
            vec!["--duration"],
            vec!["--only", "nonexistent"],
            vec!["--only", ""],
            vec!["--only", "mem,"],
            vec!["--only", "coremark", "--skip", "coremark"],
            vec!["--exec-wrapper", ""],
            vec!["--exec-wrapper", "   "],
            vec!["--tmp-dir", ""],
            vec!["--unknown-flag"],
        ] {
            assert!(parse_args(bad.clone()).is_err(), "expected error for {bad:?}");
        }
    }
}
