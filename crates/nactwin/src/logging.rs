//! Persistent application logs: tees the `log` crate's output to both stderr (for terminal runs)
//! and one per-run file in `nactwin-data/logs/`.
//!
//! Each run gets a file named by its UTC start time (`nactwin-YYYY-MM-DD_HH-MM-SSZ.log`). Only
//! the last [`MAX_RUNS`] runs are kept, and each file is capped at [`MAX_FILE_BYTES`]. Writes go
//! directly to an unbuffered [`File`] under `env_logger`'s own serialisation lock, so the last
//! lines before an abort, panic, or kill still reach disk.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use nac_gnss::fix::UtcTime;

/// Subdirectory of the data folder that holds per-run app logs.
pub const DIR: &str = "logs";

/// Maximum number of per-run log files kept in [`DIR`].
pub const MAX_RUNS: usize = 10;

/// Maximum size of a single run's log file in bytes (4 MiB).
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum collision suffixes tried when multiple runs start within the same second.
const MAX_SAME_SECOND: u32 = 99;

/// Prefix and suffix identifying log files created by this module.
const FILE_PREFIX: &str = "nactwin-";
const FILE_SUFFIX: &str = ".log";

/// Notice written once at the end of a log file when it reaches its size cap.
const TRUNCATED_NOTICE: &[u8] =
    b"\n--- log file size limit reached; further entries go to stderr only ---\n";

/// Initializes the global `log` logger to write to stderr and, when `logs_dir` is writable,
/// also to a new per-run log file in `logs_dir`, returning that file's path.
///
/// Respects `RUST_LOG` (defaulting to `info`) with UTC timestamps, levels, and module paths.
/// Installs a panic hook that logs panics to the active log file before chaining to the
/// previous hook. Failures to open the log file never prevent startup: stderr logging is still
/// initialized and the reason is returned in `Err`.
pub fn init(logs_dir: &Path) -> Result<PathBuf, String> {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    match create_run_log(logs_dir, SystemTime::now()) {
        Ok((path, name, file)) => {
            let tee = Tee { file: CappedWriter::new(file, MAX_FILE_BYTES) };
            builder.target(env_logger::Target::Pipe(Box::new(tee)));
            if let Err(err) = builder.try_init() {
                // Drop `builder` first so its open `File` handle is closed before deleting on
                // Windows.
                drop(builder);
                let _ = fs::remove_file(&path);
                return Err(format!("initializing logger: {err}"));
            }
            prune_old_logs(logs_dir, MAX_RUNS, Some(&name));
            install_panic_hook();
            Ok(path)
        }
        Err(err) => {
            let _ = builder.try_init();
            let message = format!("could not open app log in {}: {err}", logs_dir.display());
            log::warn!("{message}");
            Err(message)
        }
    }
}

/// Logs panics through the `log` crate before running the previous panic hook, so panics in a
/// double-clicked GUI build leave a trace in the run's log file.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("{info}");
        previous(info);
    }));
}

/// Creates a new per-run log file in `logs_dir` without pruning older logs yet.
fn create_run_log(logs_dir: &Path, started: SystemTime) -> io::Result<(PathBuf, String, File)> {
    fs::create_dir_all(logs_dir)?;
    for suffix in 1..=MAX_SAME_SECOND {
        let name = run_log_name(started, suffix);
        let path = logs_dir.join(&name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, name, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "too many log files in the same second"))
}

/// Formats a per-run log filename for `started` (UTC) and 1-based collision `suffix`.
fn run_log_name(started: SystemTime, suffix: u32) -> String {
    let utc = UtcTime::from_system(started);
    let second = utc.millisecond / 1000;
    let tail = if suffix <= 1 { String::new() } else { format!("-{suffix:02}") };
    format!(
        "{FILE_PREFIX}{:04}-{:02}-{:02}_{:02}-{:02}-{second:02}Z{tail}{FILE_SUFFIX}",
        utc.year, utc.month, utc.day, utc.hour, utc.minute
    )
}

/// Whether `name` is a per-run log filename produced by [`run_log_name`].
fn is_run_log_name(name: &str) -> bool {
    let Some(stem) = name.strip_prefix(FILE_PREFIX).and_then(|s| s.strip_suffix(FILE_SUFFIX))
    else {
        return false;
    };
    let bytes = stem.as_bytes();
    // Base shape: YYYY-MM-DD_HH-MM-SSZ (20 bytes), optionally followed by -NN (23 bytes).
    if bytes.len() != 20 && bytes.len() != 23 {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    let base_ok = digits(0..4)
        && bytes[4] == b'-'
        && digits(5..7)
        && bytes[7] == b'-'
        && digits(8..10)
        && bytes[10] == b'_'
        && digits(11..13)
        && bytes[13] == b'-'
        && digits(14..16)
        && bytes[16] == b'-'
        && digits(17..19)
        && bytes[19] == b'Z';
    if !base_ok {
        return false;
    }
    if bytes.len() == 23 { bytes[20] == b'-' && digits(21..23) } else { true }
}

/// Selects the oldest run log filenames in `names` to delete so at most `keep` remain,
/// never deleting `protect` and ignoring filenames that do not match [`is_run_log_name`].
fn logs_to_prune(names: &[String], keep: usize, protect: Option<&str>) -> Vec<String> {
    let mut runs: Vec<&str> =
        names.iter().map(String::as_str).filter(|name| is_run_log_name(name)).collect();
    // Compare stems (without `.log`) so `...Z` sorts before `...Z-02` (`'-'` < `'.'` in ASCII).
    runs.sort_by_key(|name| name.strip_suffix(FILE_SUFFIX).unwrap_or(name));
    let excess = runs.len().saturating_sub(keep);
    if excess == 0 {
        return Vec::new();
    }
    runs.into_iter().filter(|name| Some(*name) != protect).take(excess).map(str::to_owned).collect()
}

/// Deletes the oldest per-run log files in `logs_dir` beyond `keep`.
///
/// With two instances and more than `keep` runs, pruning may delete the other instance's open
/// log; that is accepted.
fn prune_old_logs(logs_dir: &Path, keep: usize, protect: Option<&str>) {
    let Ok(entries) = fs::read_dir(logs_dir) else { return };
    let names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    for name in logs_to_prune(&names, keep, protect) {
        let _ = fs::remove_file(logs_dir.join(name));
    }
}

/// Writer that caps total output to a fixed byte budget and appends a single truncation notice
/// when the budget is exhausted. Stops writing after an underlying I/O error so a full or
/// disconnected disk isn't hammered on every subsequent log entry.
struct CappedWriter<W> {
    inner: W,
    limit: u64,
    written: u64,
    stopped: bool,
}

impl<W: Write> CappedWriter<W> {
    /// Creates a writer that writes at most `limit` bytes to `inner`.
    fn new(inner: W, limit: u64) -> Self {
        Self { inner, limit, written: 0, stopped: false }
    }

    /// Writes `bytes` if they fit within the remaining budget before the truncation notice;
    /// otherwise emits the notice once and stops writing.
    fn write_entry(&mut self, bytes: &[u8]) {
        if self.stopped || bytes.is_empty() {
            return;
        }
        let body_limit = self.limit.saturating_sub(TRUNCATED_NOTICE.len() as u64);
        if self.written.saturating_add(bytes.len() as u64) <= body_limit {
            if self.inner.write_all(bytes).is_ok() {
                self.written += bytes.len() as u64;
            } else {
                self.stopped = true;
            }
            return;
        }
        self.stopped = true;
        let remaining =
            self.limit.saturating_sub(self.written).min(TRUNCATED_NOTICE.len() as u64) as usize;
        let notice = &TRUNCATED_NOTICE[..remaining];
        if !notice.is_empty() && self.inner.write_all(notice).is_ok() {
            self.written += notice.len() as u64;
        }
        let _ = self.inner.flush();
    }

    /// Flushes the underlying writer unless it has already stopped.
    fn flush(&mut self) {
        if self.stopped {
            return;
        }
        if self.inner.flush().is_err() {
            self.stopped = true;
        }
    }
}

/// Tees formatted `env_logger` lines synchronously to stderr and the capped log file.
struct Tee<W> {
    file: CappedWriter<W>,
}

impl<W: Write> Write for Tee<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Without a console (GUI-subsystem exe launched from Explorer), stderr has no handle;
        // ignore write errors so file logging still succeeds.
        let _ = io::stderr().write_all(buf);
        self.file.write_entry(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        self.file.flush();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("nactwin-logging-{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn utc_timestamps_format_known_dates_including_leap_days() {
        assert_eq!(run_log_name(UNIX_EPOCH, 1), "nactwin-1970-01-01_00-00-00Z.log");
        assert_eq!(run_log_name(UNIX_EPOCH, 2), "nactwin-1970-01-01_00-00-00Z-02.log");
        // 2000-02-29T12:34:56Z = 951827696
        let leap_2000 = UNIX_EPOCH + Duration::from_secs(951_827_696);
        assert_eq!(run_log_name(leap_2000, 1), "nactwin-2000-02-29_12-34-56Z.log");
        // 2024-02-29T23:59:59Z = 1709251199
        let leap_2024 = UNIX_EPOCH + Duration::from_secs(1_709_251_199);
        assert_eq!(run_log_name(leap_2024, 1), "nactwin-2024-02-29_23-59-59Z.log");
        // 2026-04-16T08:05:09Z = 1776326709
        let sample = UNIX_EPOCH + Duration::from_secs(1_776_326_709);
        assert_eq!(run_log_name(sample, 1), "nactwin-2026-04-16_08-05-09Z.log");
    }

    #[test]
    fn run_log_filename_recognition_ignores_unrelated_files() {
        assert!(is_run_log_name("nactwin-2026-04-16_08-05-09Z.log"));
        assert!(is_run_log_name("nactwin-2026-04-16_08-05-09Z-02.log"));
        assert!(!is_run_log_name("nactwin-2026-04-16_08-05-09Z-2.log"));
        assert!(!is_run_log_name("nactwin-2026-04-16_08-05-09.log"));
        assert!(!is_run_log_name("notes.txt"));
        assert!(!is_run_log_name("saved-bug.log"));
        assert!(!is_run_log_name("nactwin-latest.log"));
    }

    #[test]
    fn retention_prunes_oldest_runs_and_handles_same_second_collisions() {
        let names: Vec<String> = vec![
            "notes.txt".into(),
            "nactwin-2026-04-16_10-00-00Z-02.log".into(),
            "nactwin-2026-04-16_10-00-00Z.log".into(),
            "nactwin-2026-04-16_10-00-01Z.log".into(),
            "nactwin-2026-04-16_10-00-02Z.log".into(),
        ];
        // Base timestamp is older than its `-02` collision suffix.
        let prune = logs_to_prune(&names, 2, Some("nactwin-2026-04-16_10-00-02Z.log"));
        assert_eq!(
            prune,
            vec![
                "nactwin-2026-04-16_10-00-00Z.log".to_owned(),
                "nactwin-2026-04-16_10-00-00Z-02.log".to_owned(),
            ]
        );
        // Protecting an older file (e.g. after a backwards clock jump) still never deletes it.
        let prune_protected = logs_to_prune(&names, 2, Some("nactwin-2026-04-16_10-00-00Z.log"));
        assert_eq!(
            prune_protected,
            vec![
                "nactwin-2026-04-16_10-00-00Z-02.log".to_owned(),
                "nactwin-2026-04-16_10-00-01Z.log".to_owned(),
            ]
        );
    }

    #[test]
    fn opening_run_logs_creates_distinct_files_and_prunes_excess_runs() {
        let dir = temp_dir("open-and-prune");
        fs::write(dir.join("keep-me.txt"), "user note").unwrap();
        let base = UNIX_EPOCH + Duration::from_secs(1_776_326_700);
        let open = |started| {
            let (path, name, file) = create_run_log(&dir, started).unwrap();
            prune_old_logs(&dir, 3, Some(&name));
            (path, file)
        };
        // Two runs in the exact same second get distinct names.
        let (p1, f1) = open(base);
        let (p2, f2) = open(base);
        assert_ne!(p1, p2);
        assert!(p1.file_name().unwrap().to_str().unwrap().ends_with("Z.log"));
        assert!(p2.file_name().unwrap().to_str().unwrap().ends_with("Z-02.log"));
        drop((f1, f2));

        // Opening two more runs prunes the oldest two so only 3 run logs remain.
        let (p3, f3) = open(base + Duration::from_secs(1));
        let (p4, f4) = open(base + Duration::from_secs(2));
        drop((f3, f4));
        assert!(!p1.exists(), "oldest run was pruned");
        assert!(p2.exists() && p3.exists() && p4.exists(), "latest 3 runs kept");
        assert!(dir.join("keep-me.txt").exists(), "unrelated files untouched");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opening_run_logs_returns_error_when_logs_path_is_a_regular_file() {
        let dir = temp_dir("unwritable-path");
        let not_a_dir = dir.join("logs");
        fs::write(&not_a_dir, "blocking file").unwrap();
        assert!(create_run_log(&not_a_dir, UNIX_EPOCH).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn capped_writer_enforces_byte_limit_and_writes_truncation_notice_once() {
        let limit = 200;
        let mut writer = CappedWriter::new(Vec::new(), limit);
        writer.write_entry(b"line one\n");
        writer.write_entry(b"line two\n");
        assert!(!writer.stopped);
        for _ in 0..20 {
            writer.write_entry(b"repeated entry that will exceed the budget\n");
        }
        assert!(writer.stopped);
        let output = writer.inner;
        assert!(output.len() as u64 <= limit, "len {} exceeded limit {limit}", output.len());
        let text = String::from_utf8(output).unwrap();
        assert!(text.starts_with("line one\nline two\n"));
        assert_eq!(text.matches("log file size limit reached").count(), 1);
    }

    #[test]
    fn capped_writer_never_exceeds_a_tiny_limit() {
        let mut writer = CappedWriter::new(Vec::new(), 16);
        writer.write_entry(b"01234567890123456789");
        assert!(writer.stopped);
        assert!(writer.written <= 16);
        assert!(writer.inner.len() <= 16);
    }

    #[test]
    fn capped_writer_stops_retrying_writes_and_flushes_after_an_io_error() {
        struct FailingWriter {
            writes: usize,
            flushes: usize,
        }
        impl Write for FailingWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"))
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"))
            }
        }
        let mut tee =
            Tee { file: CappedWriter::new(FailingWriter { writes: 0, flushes: 0 }, 4096) };
        tee.write_all(b"first\n").unwrap();
        tee.flush().unwrap();
        tee.write_all(b"second\n").unwrap();
        tee.flush().unwrap();
        assert!(tee.file.stopped);
        assert_eq!(tee.file.inner.writes, 1, "stopped after the first failing write");
        assert_eq!(tee.file.inner.flushes, 0, "skipped flush once stopped");
    }
}
