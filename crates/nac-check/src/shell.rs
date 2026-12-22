//! Bounded client for the guest's root shell on the virtio tool channel (`hvc0`), using the same
//! marker protocol as `emu/nacsh.py`.
//!
//! Every network read and write is bounded by an overall deadline, a hard output cap, and an
//! external stop flag so a wedged guest or Ctrl-C can never hang the check.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Maximum bytes accepted while preparing or running a single guest shell command.
const MAX_SHELL_BYTES: usize = 512 * 1024;
/// Poll granularity while waiting for guest shell output so cancellation is prompt.
const READ_SLICE: Duration = Duration::from_millis(200);
/// Upper bound on any single write timeout.
const MAX_WRITE_SLICE: Duration = Duration::from_secs(3);
/// Interval between readiness pings while waiting for `hvc0` to answer.
const PREPARE_RESEND: Duration = Duration::from_secs(1);

/// Monotonic counter so markers never collide even across rapid probes.
static MARKER_SEQ: AtomicU64 = AtomicU64::new(1);

/// Result of running a command in the guest root shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    pub stdout: String,
    pub exit_code: i32,
}

/// Errors returned by [`run_command`].
#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    #[error("guest shell I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("guest shell timed out")]
    Timeout,
    #[error("guest shell closed the connection")]
    Closed,
    #[error("guest shell output exceeded {MAX_SHELL_BYTES} bytes")]
    OutputTooLarge,
    #[error("cancelled while talking to guest shell")]
    Cancelled,
}

/// Connects to the guest root shell at `addr`, prepares a clean non-echoing prompt, runs
/// `command`, and returns its output and exit code within `timeout`.
pub fn run_command(
    addr: SocketAddr,
    command: &str,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<ShellOutput, ShellError> {
    if stop.load(Ordering::Relaxed) {
        return Err(ShellError::Cancelled);
    }
    if timeout.is_zero() {
        return Err(ShellError::Timeout);
    }
    let deadline = Instant::now() + timeout;
    let connect_timeout = timeout.min(MAX_WRITE_SLICE);
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout).map_err(|err| {
        if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) {
            ShellError::Timeout
        } else {
            ShellError::Io(err)
        }
    })?;
    stream.set_read_timeout(Some(READ_SLICE))?;

    prepare(&mut stream, deadline, stop)?;
    execute(&mut stream, command, deadline, stop)
}

fn next_marker(kind: &str) -> String {
    let seq = MARKER_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("__nac_{kind}_{}_{seq}__", std::process::id())
}

fn write_before(stream: &mut TcpStream, data: &[u8], deadline: Instant) -> Result<(), ShellError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(ShellError::Timeout);
    }
    stream.set_write_timeout(Some(left.min(MAX_WRITE_SLICE)))?;
    match stream.write_all(data) {
        Ok(()) => Ok(()),
        Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
            Err(ShellError::Timeout)
        }
        Err(err) => Err(ShellError::Io(err)),
    }
}

fn prepare(stream: &mut TcpStream, deadline: Instant, stop: &AtomicBool) -> Result<(), ShellError> {
    // Interrupt any leftover command on hvc0.
    write_before(stream, b"\x03\n", deadline)?;
    let ready = next_marker("ready");
    // Quote the marker inside echo so an echoing terminal cannot match our own input before the
    // shell executes the command.
    let mid = ready.len() / 2;
    let ping = format!(
        "stty -echo 2>/dev/null; PS1=; PS2=; echo '{}'\"{}\"\n",
        &ready[..mid],
        &ready[mid..]
    );
    let mut buf = Vec::new();
    let mut next_send = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(ShellError::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(ShellError::Timeout);
        }
        if now >= next_send {
            write_before(stream, ping.as_bytes(), deadline)?;
            next_send = now + PREPARE_RESEND;
        }
        if read_chunk(stream, &mut buf)? > 0 && has_complete_line(&buf, &ready) {
            return Ok(());
        }
    }
}

fn execute(
    stream: &mut TcpStream,
    command: &str,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<ShellOutput, ShellError> {
    let begin = next_marker("begin");
    let end = next_marker("end");
    let b_mid = begin.len() / 2;
    let e_mid = end.len() / 2;
    let script = format!(
        "echo '{}'\"{}\"\n{command}\necho '{}'\"{}\"$?\n",
        &begin[..b_mid],
        &begin[b_mid..],
        &end[..e_mid],
        &end[e_mid..]
    );
    write_before(stream, script.as_bytes(), deadline)?;

    let mut buf = Vec::new();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(ShellError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(ShellError::Timeout);
        }
        if read_chunk(stream, &mut buf)? > 0
            && let Some(result) = extract_marked_output(&buf, &begin, &end)
        {
            return Ok(result);
        }
    }
}

fn read_chunk(stream: &mut TcpStream, buf: &mut Vec<u8>) -> Result<usize, ShellError> {
    let mut chunk = [0u8; 4096];
    match stream.read(&mut chunk) {
        Ok(0) => Err(ShellError::Closed),
        Ok(read) => {
            if buf.len() + read > MAX_SHELL_BYTES {
                return Err(ShellError::OutputTooLarge);
            }
            buf.extend_from_slice(&chunk[..read]);
            Ok(read)
        }
        Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
            Ok(0)
        }
        Err(err) => Err(ShellError::Io(err)),
    }
}

/// Returns the prefix of `buf` ending at the last complete `\n`-terminated line.
fn complete_lines_prefix(buf: &[u8]) -> &[u8] {
    match buf.iter().rposition(|&b| b == b'\n') {
        Some(pos) => &buf[..=pos],
        None => &[],
    }
}

/// Checks whether `buf` contains `marker` as a complete `\n`-terminated standalone line.
fn has_complete_line(buf: &[u8], marker: &str) -> bool {
    let complete = complete_lines_prefix(buf);
    if complete.is_empty() {
        return false;
    }
    let text = String::from_utf8_lossy(complete);
    text.lines().any(|line| line.trim_end_matches('\r') == marker)
}

/// Extracts the output between a complete `begin` line and a complete `\n`-terminated
/// `end<status>` line. Incomplete trailing bytes without `\n` are ignored so exit codes split
/// across TCP segments (e.g. `__end__1` followed by `27\n`) are never parsed prematurely.
fn extract_marked_output(buf: &[u8], begin: &str, end: &str) -> Option<ShellOutput> {
    let complete = complete_lines_prefix(buf);
    if complete.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(complete);
    let mut started = false;
    let mut collected = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !started {
            if line == begin {
                started = true;
            }
            continue;
        }
        if let Some(code_str) = line.strip_prefix(end)
            && let Ok(exit_code) = code_str.trim().parse::<i32>()
        {
            return Some(ShellOutput { stdout: collected, exit_code });
        }
        collected.push_str(line);
        collected.push('\n');
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::net::TcpListener;
    use std::thread;

    use nac_link::testing::{accept, accept_within};

    use super::*;

    /// Runs a minimal fake guest shell that answers the ready ping and executes a canned response.
    fn fake_shell(reply: &'static str, exit_code: i32) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut stream = accept(&listener);
            let mut reader = io::BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let mut begin_marker = None;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some(pos) = line.find("echo '__nac_") {
                    let marker = parse_quoted_marker(&line[pos..]);
                    if marker.starts_with("__nac_ready_") {
                        let _ = writeln!(stream, "{marker}\r");
                    } else if marker.starts_with("__nac_begin_") {
                        begin_marker = Some(marker);
                    } else if marker.starts_with("__nac_end_") {
                        if let Some(begin) = begin_marker.take() {
                            let _ = write!(stream, "{begin}\r\n{reply}{marker}{exit_code}\r\n");
                        }
                        break;
                    }
                }
            }
        });
        (addr, handle)
    }

    fn parse_quoted_marker(cmd: &str) -> String {
        let rest = cmd.strip_prefix("echo '").unwrap();
        let (left, after) = rest.split_once('\'').unwrap();
        let (right, _) = after.strip_prefix('"').unwrap().split_once('"').unwrap();
        format!("{left}{right}")
    }

    #[test]
    fn runs_command_and_extracts_stdout_and_exit_code() {
        let (addr, server) = fake_shell("line one\nline two\n", 7);
        let stop = AtomicBool::new(false);
        let output = run_command(addr, "true", Duration::from_secs(5), &stop).unwrap();
        assert_eq!(output.stdout, "line one\nline two\n");
        assert_eq!(output.exit_code, 7);
        server.join().unwrap();
    }

    #[test]
    fn respects_timeout_and_cancellation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let _stream = accept_within(&listener, Duration::from_secs(5));
            thread::sleep(Duration::from_millis(600));
        });
        let stop = AtomicBool::new(false);
        let err = run_command(addr, "true", Duration::from_millis(250), &stop).unwrap_err();
        assert!(matches!(err, ShellError::Timeout));
        server.join().unwrap();

        let cancelled = AtomicBool::new(true);
        let err = run_command(addr, "true", Duration::from_secs(1), &cancelled).unwrap_err();
        assert!(matches!(err, ShellError::Cancelled));
    }

    #[test]
    fn caps_oversized_guest_output() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut stream = accept(&listener);
            let _ = stream.set_nonblocking(true);
            let mut sink = [0u8; 256];
            let junk = vec![b'x'; 16 * 1024];
            let mut sent = 0usize;
            while sent < MAX_SHELL_BYTES + 64 * 1024 {
                let _ = stream.read(&mut sink);
                match stream.write(&junk) {
                    Ok(n) if n > 0 => sent += n,
                    Ok(_) => break,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            thread::sleep(Duration::from_millis(200));
        });
        let stop = AtomicBool::new(false);
        let err = run_command(addr, "true", Duration::from_secs(5), &stop).unwrap_err();
        assert!(matches!(err, ShellError::OutputTooLarge), "got {err:?}");
        server.join().unwrap();
    }

    #[test]
    fn waits_for_newline_before_parsing_markers_or_exit_code() {
        assert!(!has_complete_line(b"__r__", "__r__"));
        assert!(has_complete_line(b"__r__\n", "__r__"));

        // Split exit code `127`: `__e__1` without newline must NOT match as exit code 1.
        assert_eq!(extract_marked_output(b"__b__\nhello\n__e__1", "__b__", "__e__"), None);
        let full = b"noise\xff\xfe\r\n__b__\r\nhello\r\nworld\r\n__e__127\r\ntrailing";
        let out = extract_marked_output(full, "__b__", "__e__").unwrap();
        assert_eq!(out.stdout, "hello\nworld\n");
        assert_eq!(out.exit_code, 127);
    }
}
