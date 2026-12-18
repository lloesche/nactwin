//! Verifies in a child process with a clean environment (`RUST_LOG` unset) that `logging::init`
//! writes formatted `log` records and uncaught panics synchronously into the per-run log file,
//! and that the temp directory cleans up cleanly once the child exits.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

const CHILD_DIR_ENV: &str = "NACTWIN_PANIC_TEST_LOGS_DIR";

#[test]
fn panics_and_log_records_reach_the_run_log_file() {
    if let Some(logs_dir) = std::env::var_os(CHILD_DIR_ENV) {
        let logs_dir = PathBuf::from(logs_dir);
        let _path = nactwin::logging::init(&logs_dir).expect("initializing app log");
        log::info!("before forced panic");
        panic!("forced panic verification");
    }

    let dir = std::env::temp_dir().join(format!("nactwin-panic-log-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let logs_dir = dir.join(nactwin::logging::DIR);

    let exe = std::env::current_exe().expect("test executable path");
    let output = Command::new(exe)
        .args(["--exact", "panics_and_log_records_reach_the_run_log_file", "--nocapture"])
        .env(CHILD_DIR_ENV, &logs_dir)
        .env_remove("RUST_LOG")
        .output()
        .expect("spawning child test process");
    assert!(!output.status.success(), "child process must exit non-zero on panic");

    let mut files: Vec<PathBuf> = fs::read_dir(&logs_dir)
        .expect("reading logs_dir")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert_eq!(files.len(), 1, "expected one run log file in {}", logs_dir.display());
    let text = fs::read_to_string(files.pop().unwrap()).expect("reading run log");
    assert!(text.contains("INFO") && text.contains("before forced panic"), "{text}");
    assert!(text.contains("ERROR") && text.contains("forced panic verification"), "{text}");

    fs::remove_dir_all(&dir).expect("temp dir cleans up once child closes log handle");
}
