//! OpenSSH transport for PC tools talking to a NAC head unit.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// The unit's address on its own Wi-Fi hotspot, from its firmware.
pub const HOTSPOT: &str = "172.31.254.1";

/// Default SSH port on a real NAC unit.
pub const DEFAULT_PORT: u16 = 22;

/// How long `ssh` gets to end by itself and flush stderr before being killed.
const END_LIMIT: Duration = Duration::from_secs(2);

/// How long to wait for stderr EOF after the child exits or is killed before returning whatever
/// bytes have already been collected.
const STDERR_GRACE: Duration = Duration::from_secs(1);

/// Maximum stderr bytes retained from a single `ssh` invocation.
const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Maximum bytes read for a single stdout line in [`run_streaming`].
const MAX_LINE_BYTES: usize = 16 * 1024;

/// Bounded stdout line queue capacity between the reader thread and caller.
const LINE_QUEUE_BOUND: usize = 64;

/// Validates `host` as an SSH destination.
///
/// Rejects empty strings, leading dashes (which `ssh` could parse as options), and characters
/// outside ASCII hostnames, IPv4/IPv6 literals, and zone identifiers.
pub fn check_host(host: &str) -> Result<(), String> {
    let is_good = !host.is_empty()
        && !host.starts_with('-')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-_:%".contains(c));
    if is_good { Ok(()) } else { Err(format!("\"{host}\" isn't an address")) }
}

/// Network address of a NAC unit's SSH server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

impl Address {
    /// Validates `host` and builds an [`Address`].
    pub fn new(host: String, port: u16) -> Result<Self, String> {
        check_host(&host)?;
        Ok(Self { host, port })
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}, port {}", self.host, self.port)
    }
}

/// `ssh` arguments that run `command` on the unit.
///
/// The unit's root has no password. Keys aren't offered: it refuses a login after a few wrong ones.
/// `ssh` never asks anything, since it would block non-interactive or TUI callers. It shares no
/// connection: a control master process keeps stderr open.
fn arguments(address: &Address, command: &str) -> Vec<String> {
    let port = address.port.to_string();
    let mut args = vec!["-T", "-p", &port, "-l", "root"];
    for option in [
        "PubkeyAuthentication=no",
        "BatchMode=yes",
        "ControlMaster=no",
        "ControlPath=none",
        "StrictHostKeyChecking=accept-new",
        "ConnectTimeout=10",
        "ServerAliveInterval=5",
        "ServerAliveCountMax=6",
        "LogLevel=ERROR",
    ] {
        args.extend(["-o", option]);
    }
    args.extend(["--", address.host.as_str(), command]);
    args.into_iter().map(str::to_owned).collect()
}

struct StderrCollector {
    state: Mutex<(Vec<u8>, bool)>,
    done: Condvar,
}

impl StderrCollector {
    fn spawn(mut stderr: impl Read + Send + 'static) -> Arc<Self> {
        let collector =
            Arc::new(Self { state: Mutex::new((Vec::new(), false)), done: Condvar::new() });
        let shared = Arc::clone(&collector);
        thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                let capped = match stderr.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut guard = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                        let room = MAX_STDERR_BYTES.saturating_sub(guard.0.len());
                        if room > 0 {
                            guard.0.extend_from_slice(&chunk[..n.min(room)]);
                        }
                        guard.0.len() >= MAX_STDERR_BYTES
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                if capped {
                    let _ = io::copy(&mut stderr, &mut io::sink());
                    break;
                }
            }
            let mut guard = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.1 = true;
            shared.done.notify_all();
        });
        collector
    }

    fn collect(&self, grace: Duration) -> String {
        let deadline = Instant::now() + grace;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !guard.1 {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (g, wait) =
                self.done.wait_timeout(guard, remaining).unwrap_or_else(|e| e.into_inner());
            guard = g;
            if wait.timed_out() {
                break;
            }
        }
        String::from_utf8_lossy(&guard.0).trim().to_owned()
    }
}

/// A running OpenSSH client process, with its stderr drained on a background thread.
pub struct Ssh {
    child: Child,
    stderr: Arc<StderrCollector>,
}

impl Ssh {
    /// Starts `ssh` to run `command` on `address`, returning the process handle with its stdin and
    /// stdout pipes.
    pub fn start(address: &Address, command: &str) -> io::Result<(Self, ChildStdin, ChildStdout)> {
        let mut ssh = Command::new("ssh");
        #[cfg(windows)]
        {
            // In a console of its own, unseen, it can't change the settings of the caller's
            // console (for example, raw mode in a text interface).
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::os::windows::process::CommandExt::creation_flags(&mut ssh, CREATE_NO_WINDOW);
        }
        let child = ssh
            .args(arguments(address, command))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Self::from_child(child))
    }

    fn from_child(mut child: Child) -> (Self, ChildStdin, ChildStdout) {
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let collector = StderrCollector::spawn(stderr);
        (Self { child, stderr: collector }, stdin, stdout)
    }

    /// Waits for `ssh` to exit without a timeout.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    /// Ends `ssh`, forcing it if it doesn't exit within [`END_LIMIT`]; returns whether it
    /// succeeded and whatever it wrote to stderr.
    pub fn end(&mut self) -> (bool, String) {
        let (status, messages) = self.end_by(Instant::now() + END_LIMIT);
        (status.is_some_and(|s| s.success()), messages)
    }

    fn end_by(&mut self, deadline: Instant) -> (Option<ExitStatus>, String) {
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break None;
                }
            }
        };
        let messages = self.stderr.collect(STDERR_GRACE);
        (status, messages)
    }
}

/// Outcome of a bounded [`run_streaming`] SSH command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// The remote command and `ssh` exited before the timeout.
    Finished {
        /// Whether `ssh` exited with status 0.
        success: bool,
        /// Trimmed stderr from `ssh` and the remote command.
        stderr: String,
    },
    /// The wall-clock deadline expired and `ssh` was killed.
    TimedOut {
        /// Trimmed stderr collected up to [`STDERR_GRACE`] after killing `ssh`.
        stderr: String,
    },
}

/// Runs `command` over SSH with a hard wall-clock `timeout`, streaming each stdout line to
/// `on_line` as it arrives.
///
/// Any bytes in `input` are written to the remote command's stdin before closing it; pass an empty
/// `Vec` to close stdin immediately.
///
/// A timeout or a broken connection ends only the local `ssh` process—the remote script may keep
/// running on the unit. An interrupted upload also looks like a normal end of input on the unit,
/// so the remote script must verify the received byte length before acting on it.
pub fn run_streaming<F>(
    address: &Address,
    command: &str,
    input: Vec<u8>,
    timeout: Duration,
    on_line: F,
) -> io::Result<RunOutcome>
where
    F: FnMut(&str),
{
    let (ssh, stdin, stdout) = Ssh::start(address, command)?;
    Ok(run_child(ssh, stdin, stdout, input, timeout, on_line))
}

fn run_child<F>(
    mut ssh: Ssh,
    stdin: ChildStdin,
    stdout: ChildStdout,
    input: Vec<u8>,
    timeout: Duration,
    mut on_line: F,
) -> RunOutcome
where
    F: FnMut(&str),
{
    if input.is_empty() {
        drop(stdin);
    } else {
        thread::spawn(move || {
            let mut pipe = stdin;
            let _ = pipe.write_all(&input);
            let _ = pipe.flush();
            drop(pipe);
        });
    }

    let (tx, rx) = mpsc::sync_channel::<String>(LINE_QUEUE_BOUND);
    thread::spawn(move || {
        let mut buf = BufReader::new(stdout);
        loop {
            let mut line = Vec::new();
            match (&mut buf).take(MAX_LINE_BYTES as u64).read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if line.last() != Some(&b'\n') {
                        // Discard the rest of an over-long line up to the next newline or EOF.
                        let _ = buf.skip_until(b'\n');
                    }
                    let text =
                        String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_owned();
                    if tx.send(text).is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });

    let deadline = Instant::now() + timeout;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(remaining) {
            Ok(line) => on_line(&line),
            Err(mpsc::RecvTimeoutError::Disconnected) | Err(mpsc::RecvTimeoutError::Timeout) => {
                break;
            }
        }
    }

    // Drop the receiver before ending `ssh` so a blocked `sync_channel::send` unblocks at once.
    // Reader and writer threads are intentionally not joined: a grandchild such as an SSH
    // `ProxyCommand` or `ProxyJump` helper may keep the inherited pipes open after `ssh` dies,
    // and joining would defeat the wall-clock limit.
    drop(rx);

    match ssh.end_by(deadline) {
        (Some(status), stderr) => RunOutcome::Finished { success: status.success(), stderr },
        (None, stderr) => RunOutcome::TimedOut { stderr },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELPER_ENV: &str = "NAC_SSH_TEST_HELPER";
    const STOP_FILE_ENV: &str = "NAC_SSH_STOP_FILE";

    fn spawn_helper(
        mode: &str,
        stop_file: Option<&std::path::Path>,
    ) -> (Ssh, ChildStdin, ChildStdout) {
        let exe = std::env::current_exe().expect("test executable");
        let mut cmd = Command::new(exe);
        cmd.args(["--exact", "tests::helper_child", "--nocapture"])
            .env(HELPER_ENV, mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = stop_file {
            cmd.env(STOP_FILE_ENV, path);
        }
        let child = cmd.spawn().expect("spawn helper");
        Ssh::from_child(child)
    }

    #[test]
    fn helper_child() {
        let Ok(mode) = std::env::var(HELPER_ENV) else {
            return;
        };
        match mode.as_str() {
            "hang_grandchild" => {
                // Spawn a grandchild inheriting stdout and stderr so pipes stay open after this
                // process is killed (simulating an SSH ProxyCommand / ProxyJump helper).
                let exe = std::env::current_exe().expect("test executable");
                let mut cmd = Command::new(exe);
                cmd.args(["--exact", "tests::helper_child", "--nocapture"])
                    .env(HELPER_ENV, "hold_pipes")
                    .stdin(Stdio::null())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit());
                if let Ok(path) = std::env::var(STOP_FILE_ENV) {
                    cmd.env(STOP_FILE_ENV, path);
                }
                let mut grandchild = cmd.spawn().expect("spawn grandchild");
                println!("READY");
                let _ = io::stdout().flush();
                let _ = grandchild.wait();
            }
            "hold_pipes" => {
                let stop_file = std::env::var(STOP_FILE_ENV).ok();
                let deadline = Instant::now() + Duration::from_secs(30);
                while Instant::now() < deadline {
                    if let Some(path) = &stop_file
                        && std::path::Path::new(path).exists()
                    {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                std::process::exit(0);
            }
            "ignore_stdin_flood_stdout" => {
                let payload = "x".repeat(2048);
                for i in 0..200 {
                    println!("LINE {i} {payload}");
                }
                let _ = io::stdout().flush();
                std::process::exit(0);
            }
            "exit_during_upload" => {
                eprintln!("refused");
                std::process::exit(1);
            }
            _ => {}
        }
    }

    #[test]
    fn ssh_offers_no_keys_and_asks_nothing() {
        let address = Address::new("127.0.0.1".to_owned(), 2222).unwrap();
        let args = arguments(&address, "true").join(" ");
        assert!(args.starts_with("-T -p 2222 -l root -o PubkeyAuthentication=no "));
        assert!(args.contains("-o BatchMode=yes"));
        assert!(args.contains("-o ControlMaster=no -o ControlPath=none"));
        assert!(args.ends_with(" -- 127.0.0.1 true"));
    }

    #[test]
    fn address_rejects_leading_dash_empty_and_spaces() {
        assert!(Address::new("172.31.254.1".to_owned(), 22).is_ok());
        assert!(Address::new("fe80::1%eth0".to_owned(), 22).is_ok());
        assert!(Address::new(String::new(), 22).is_err());
        assert!(Address::new("-oProxyCommand=evil".to_owned(), 22).is_err());
        assert!(Address::new("127.0.0.1 bad".to_owned(), 22).is_err());
    }

    #[test]
    fn stderr_collector_caps_bytes() {
        let input = vec![b'x'; MAX_STDERR_BYTES + 200];
        let collector = StderrCollector::spawn(io::Cursor::new(input));
        let text = collector.collect(Duration::from_secs(1));
        assert_eq!(text.len(), MAX_STDERR_BYTES);
    }

    #[test]
    fn timeout_is_hard_even_when_grandchild_holds_pipes_open() {
        let stop_file = std::env::temp_dir().join(format!("nac-ssh-stop-{}", std::process::id()));
        let _ = std::fs::remove_file(&stop_file);

        let (ssh, stdin, stdout) = spawn_helper("hang_grandchild", Some(&stop_file));
        let started = Instant::now();
        let mut lines = Vec::new();
        let outcome = run_child(ssh, stdin, stdout, Vec::new(), Duration::from_secs(3), |l| {
            lines.push(l.to_owned());
        });
        let elapsed = started.elapsed();

        // Let the grandchild exit right away so it does not keep the test binary locked on Windows.
        let _ = std::fs::write(&stop_file, b"stop");
        thread::sleep(Duration::from_millis(200));
        let _ = std::fs::remove_file(&stop_file);

        assert!(lines.iter().any(|l| l.contains("READY")), "lines={lines:?}");
        assert!(matches!(outcome, RunOutcome::TimedOut { .. }), "got {outcome:?}");
        assert!(
            elapsed < Duration::from_secs(15),
            "timeout waited for grandchild holding pipes: {elapsed:?}"
        );
    }

    #[test]
    fn child_ignoring_large_stdin_while_flooding_stdout_does_not_deadlock() {
        let (ssh, stdin, stdout) = spawn_helper("ignore_stdin_flood_stdout", None);
        let large_input = vec![b'A'; 512 * 1024];
        let mut count = 0usize;
        let outcome = run_child(ssh, stdin, stdout, large_input, Duration::from_secs(10), |line| {
            if line.contains("LINE ") {
                count += 1;
            }
        });
        assert!(matches!(outcome, RunOutcome::Finished { success: true, .. }), "got {outcome:?}");
        assert_eq!(count, 200);
    }

    #[test]
    fn child_exiting_during_upload_finishes_cleanly() {
        let (ssh, stdin, stdout) = spawn_helper("exit_during_upload", None);
        let large_input = vec![b'B'; 512 * 1024];
        let outcome = run_child(ssh, stdin, stdout, large_input, Duration::from_secs(10), |_| {});
        match outcome {
            RunOutcome::Finished { success: false, stderr } => {
                assert!(stderr.contains("refused"), "stderr={stderr:?}");
            }
            other => panic!("expected clean failure, got {other:?}"),
        }
    }
}
